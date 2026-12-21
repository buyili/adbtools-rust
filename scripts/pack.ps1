#!/usr/bin/env pwsh
<#
.SYNOPSIS
  出带版本号的发布包：dist 生成 zip / MSI，再复制成 adbtools-rust-<版本>-<target> 的名字。

.DESCRIPTION
  cargo-dist 的产物名固定是「应用名-target」，里面不含版本（版本在 Release 的 tag 上），
  而且 dist 没有改名的配置项。这个脚本在 dist build 之后补一层：按 Cargo.toml 的版本
  复制出带版本号的文件、重算 sha256，并把绿色版 zip 解到 dist\adbtools-rust-<版本>\ 直接能跑。

.EXAMPLE
  pwsh -File scripts\pack.ps1
  pwsh -File scripts\pack.ps1 -SkipBuild   # 已经在 target\distrib 里放好了产物
#>
param(
    [string]$Target = "x86_64-pc-windows-msvc",
    [switch]$SkipBuild
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    # 1. 版本号：只认 Cargo.toml 顶部 [package] 里的 version
    $cargo = Get-Content "Cargo.toml" -Raw
    if ($cargo -notmatch '(?m)^version\s*=\s*"([^"]+)"') {
        throw "Cargo.toml 里没找到 version"
    }
    $version = $Matches[1]

    # 2. 构建（WiX v3 不在 PATH 时用 ~\.wix3 兜底）
    if (-not $SkipBuild) {
        if (-not (Get-Command candle.exe -ErrorAction SilentlyContinue)) {
            $wix = Join-Path $env:USERPROFILE ".wix3"
            if (Test-Path (Join-Path $wix "candle.exe")) {
                $env:PATH = "$wix;$env:PATH"
                Write-Host "使用 $wix 里的 WiX v3" -ForegroundColor DarkGray
            } else {
                throw "没找到 candle.exe：装一个 WiX v3.14，或解压到 $wix"
            }
        }
        dist build --artifacts=local
        if ($LASTEXITCODE -ne 0) { throw "dist build 失败（$LASTEXITCODE）" }
    }

    # 3. 复制成带版本号的名字 + 重写 sha256
    $src = "target\distrib"
    $out = "dist"
    New-Item -ItemType Directory -Force $out | Out-Null
    $made = @()
    foreach ($ext in @("zip", "msi")) {
        $from = Join-Path $src "adbtools-rust-$Target.$ext"
        if (-not (Test-Path $from)) { continue }
        $name = "adbtools-rust-$version-$Target.$ext"
        Copy-Item $from (Join-Path $out $name) -Force
        $hash = (Get-FileHash $from -Algorithm SHA256).Hash.ToLower()
        # 格式与 dist 一致：<hash> *<文件名>
        Set-Content -Path (Join-Path $out "$name.sha256") -Value "$hash *$name" -NoNewline
        $made += $name
    }
    if (-not $made) { throw "target\distrib 里没有 $Target 的 zip / msi" }

    # 4. 绿色版解包成 dist\adbtools-rust-<版本>\，解压即用
    $green = Join-Path $out "adbtools-rust-$version"
    if (Test-Path $green) { Remove-Item $green -Recurse -Force }
    $zip = Join-Path $out "adbtools-rust-$version-$Target.zip"
    if (Test-Path $zip) { Expand-Archive -Path $zip -DestinationPath $green -Force }

    # 5. 汇总
    Write-Host ""
    Write-Host "版本 $version 打包完成：" -ForegroundColor Green
    Get-ChildItem $out -File | Where-Object { $_.Name -like "*$version*" } | ForEach-Object {
        $size = if ($_.Name.EndsWith(".sha256")) { "" } else { "{0:N1} MB" -f ($_.Length / 1MB) }
        "  {0,-54} {1}" -f $_.Name, $size
    }
    if (Test-Path $green) { "  {0,-54} {1}" -f "$green\", "绿色版目录" }
} finally {
    Pop-Location
}

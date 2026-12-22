#!/usr/bin/env pwsh
<#
.SYNOPSIS
  出带版本号的发布包：dist 生成 zip / MSI，再复制成 adbtools-rust-<版本>-<target> 的名字，
  最后用 NSIS 打一个 setup.exe。

.DESCRIPTION
  cargo-dist 的产物名固定是「应用名-target」，里面不含版本（版本在 Release 的 tag 上），
  而且 dist 没有改名的配置项。这个脚本在 dist build 之后补一层：按 Cargo.toml 的版本
  复制出带版本号的文件、重算 sha256，并把绿色版 zip 解到 dist\adbtools-rust-<版本>\ 直接能跑。

  安装版有两条并行的产物：
    - MSI（dist + WiX v3，wix\main.wxs）：企业分发/静默部署用，保留作为退路；
    - setup.exe（packaging\windows\installer.nsi，NSIS）：单文件安装包，个人用户用。
  两者装出来的目录结构一致（bin\ + bin\tools\），但不要同时装：切换前先卸掉旧的。

.PARAMETER SkipInstaller
  只出 zip / MSI，不调 makensis（没装 NSIS 或只想出绿色版时用）。

.PARAMETER Nsis
  makensis.exe 的路径。不给时依次找 PATH、Program Files\NSIS、%USERPROFILE%\.nsis。

.EXAMPLE
  pwsh -File scripts\pack.ps1
  pwsh -File scripts\pack.ps1 -SkipBuild          # 已经在 target\distrib 里放好了产物
  pwsh -File scripts\pack.ps1 -SkipInstaller      # 不装 NSIS 也能出 zip / MSI
#>
param(
    [string]$Target = "x86_64-pc-windows-msvc",
    [switch]$SkipBuild,
    [switch]$SkipInstaller,
    [string]$Nsis
)

$ErrorActionPreference = "Stop"

# 把 1.0.1 补成 VIProductVersion 要的四段数字，预发布后缀按 0 处理
function Get-FourPartVersion {
    param([string]$Version)
    $nums = @()
    foreach ($p in @($Version -split '\.')) {
        if ($p -match '^(\d+)') { $nums += $Matches[1] } else { $nums += '0' }
        if ($nums.Count -eq 4) { break }
    }
    while ($nums.Count -lt 4) { $nums += '0' }
    return ($nums -join '.')
}

# 依次找 makensis：显式传入 > PATH > 常见安装位置
function Find-Makensis {
    param([string]$Hint)
    if ($Hint) {
        if (-not (Test-Path $Hint)) { throw "-Nsis 指向的路径不存在：$Hint" }
        return (Get-Item $Hint).FullName
    }
    $cmd = Get-Command makensis.exe -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }

    $candidates = @()
    if (${env:ProgramFiles(x86)}) { $candidates += (Join-Path ${env:ProgramFiles(x86)} 'NSIS\makensis.exe') }
    if ($env:ProgramFiles) { $candidates += (Join-Path $env:ProgramFiles 'NSIS\makensis.exe') }
    $candidates += (Join-Path $env:USERPROFILE '.nsis\makensis.exe')
    foreach ($c in $candidates) {
        if (Test-Path $c) { return $c }
    }
    return $null
}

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

    # 5. NSIS 安装包（packaging\windows\installer.nsi）
    if ($SkipInstaller) {
        Write-Host "跳过 setup.exe（-SkipInstaller）" -ForegroundColor DarkGray
    } else {
        # 优先用 zip 里解出来的那份（第 4 步刚解压的 $green）：
        # setup.exe 装上的 exe 必须和绿色版/MSI 是同一个二进制。
        # dist 用的是 lto="thin"，target\release 是 lto=true，两者大小都不同，
        # 所以 target\release 只作为「没走 dist、直接 cargo build」时的兜底。
        $greenExe = Join-Path $green "adbtools-rust.exe"
        $greenTools = Join-Path $green "tools"
        $appExe = @(
            $greenExe,
            (Join-Path "target\distrib" "adbtools-rust-$Target\adbtools-rust.exe"),
            (Join-Path "target\$Target\release" "adbtools-rust.exe"),
            "target\release\adbtools-rust.exe"
        ) | Where-Object { Test-Path $_ } | Select-Object -First 1

        # tools 跟着 exe 走：exe 取自 zip 时也用它带的 tools，
        # 免得仓库里改过、但还没进这版 zip 的文件混进安装包。
        $toolsDir = if ($appExe -eq $greenExe -and (Test-Path $greenTools)) { $greenTools } else { "tools" }

        if (-not $appExe) {
            Write-Warning "没找到已编译的 adbtools-rust.exe，跳过 setup.exe"
        } else {
            $makensis = Find-Makensis -Hint $Nsis
            if (-not $makensis) {
                Write-Warning @"
没找到 makensis.exe，跳过 setup.exe。装 NSIS 3 后可重跑：
  winget install --id NSIS.NSIS -e
  pwsh -File scripts\pack.ps1 -SkipBuild
也可以用 -Nsis 指定 makensis.exe 的路径，或 -SkipInstaller 明确跳过。
"@
            } else {
                $arch = if ($Target -like "aarch64*") { "arm64" } else { "x64" }
                $setupName = "adbtools-rust-$version-$arch-setup.exe"
                $setupPath = Join-Path (Resolve-Path $out).Path $setupName
                Write-Host "  exe: $((Resolve-Path $appExe).Path)" -ForegroundColor DarkGray
                Write-Host "  tools: $((Resolve-Path $toolsDir).Path)" -ForegroundColor DarkGray

                & $makensis /V2 /NOCD `
                    "/DVERSION=$version" `
                    "/DVER4=$(Get-FourPartVersion $version)" `
                    "/DAPPEXE=$((Resolve-Path $appExe).Path)" `
                    "/DTOOLSDIR=$((Resolve-Path $toolsDir).Path)" `
                    "/DOUTNAME=$setupPath" `
                    "/DICON=$((Resolve-Path 'assets\app.ico').Path)" `
                    ((Resolve-Path 'packaging\windows\installer.nsi').Path)
                if ($LASTEXITCODE -ne 0) { throw "makensis 失败（$LASTEXITCODE）" }
                if (-not (Test-Path $setupPath)) { throw "makensis 说成功了，但 $setupPath 不存在" }

                $hash = (Get-FileHash $setupPath -Algorithm SHA256).Hash.ToLower()
                Set-Content -Path "$setupPath.sha256" -Value "$hash *$setupName" -NoNewline
                $made += $setupName
            }
        }
    }

    # 6. 汇总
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

# 打包与发布

产物、签名、发版流程都在这里。配置只有三份：

| 文件 | 作用 | 谁来维护 |
| --- | --- | --- |
| `dist-workspace.toml` | dist 的全局配置：平台、安装器、include、签名 | 手动改 |
| `wix/main.wxs` | MSI 的 WiX 定义 | 前半段 dist 生成，`bin\tools` 两段手工加 |
| `.github/workflows/release.yml` | CI：plan → build → sign → 上传 Release | **dist 生成，不要手改** |

## 一次性准备

本机出包需要两样东西：

```powershell
# 1. cargo-dist（0.34.0，与 dist-workspace.toml 里 cargo-dist-version 一致）
irm https://github.com/axodotdev/cargo-dist/releases/latest/download/cargo-dist-installer.ps1 | iex

# 2. WiX v3.14（dist 生成 MSI 要 candle.exe / light.exe，v4 不支持）
#    解压后把目录临时加进 PATH 即可，不用装到系统里
$env:PATH = "$env:USERPROFILE\.wix3;$env:PATH"
```

GitHub Actions 的 `windows-2022` runner 自带 WiX v3，CI 不需要这一步。

## 出包

```powershell
pwsh -File scripts\pack.ps1     # 带版本号，推荐
dist build --artifacts=local    # 裸产物，名字不带版本
```

`pack.ps1` 先跑 `dist build`，再把产物复制成带版本号的名字、重算 sha256，并把绿色版解到 `dist\adbtools-rust-<版本>\`：

```text
dist\
├── adbtools-rust-1.0.0-x86_64-pc-windows-msvc.zip         9.3 MB
├── adbtools-rust-1.0.0-x86_64-pc-windows-msvc.zip.sha256
├── adbtools-rust-1.0.0-x86_64-pc-windows-msvc.msi         9.3 MB
├── adbtools-rust-1.0.0-x86_64-pc-windows-msvc.msi.sha256
└── adbtools-rust-1.0.0\        解压即用的绿色版（exe + tools\ + README.md）
```

版本号取自 `Cargo.toml` 的 `[package] version`，不用手填。`-SkipBuild` 会跳过编译，只对 `target\distrib\` 里现成的产物改名。WiX v3 不在 PATH 时脚本会自动找 `~\.wix3`。

`dist plan` 只打印「会出哪些产物」，不编译，改配置后先跑它。

### 为什么 dist 自己的产物名不带版本

cargo-dist 的命名固定是 `应用名-target`（`adbtools-rust-x86_64-pc-windows-msvc.msi`），**没有改成带版本的配置项**——它的设计前提是「一个 tag 一个 Release，版本由 URL 里的 tag 表达」。所以：

- **GitHub Release 上的附件名保持 dist 默认**（不带版本）；
- **本地分发 / 存档走 `scripts\pack.ps1`**，文件名带版本，压缩包里也带着 `README.md` 说明版本。

真要连 Release 附件也带版本，只能改 dist 生成的 `release.yml`（需额外加 `allow-dirty = ["ci"]`，以后升级 dist 就不会再帮你更新 CI 了），或者另写一个 `release: published` 后处理 workflow 把附件重命名上传，两种都不建议，收益只是好看。

## 发版

版本号只改 `Cargo.toml` 的 `version`，然后打 tag：

```powershell
# 改 Cargo.toml: version = "1.0.1"
git commit -am "1.0.1"
git tag v1.0.1
git push origin main --tags
```

tag 必须是 `v<version>`，且与 `Cargo.toml` 一致，否则 plan 阶段就会报错。CI 串起来是：
`plan`（核算产物，ubuntu）→ `build-local-artifacts`（编译 + 出 zip/MSI，windows）→ `build-global-artifacts`（汇总校验和，ubuntu）→ `sign-artifacts`（签名，windows-2022）→ `host`（上传 Release）。

## MSI 的目录结构，以及为什么 main.wxs 是「脏」的

程序用 `resolve_tool()` 按 **exe 同级**的 `tools\` 找 adb 和 scrcpy，所以 MSI 必须把 tools 放到 `bin\tools\` 下，不能放安装根目录：

```text
%ProgramFiles%\adbtools-rust\bin\
├── adbtools-rust.exe
└── tools\
    ├── platform-tools\   adb.exe / AdbWinApi.dll / AdbWinUsbApi.dll
    └── scrcpy\           scrcpy.exe / scrcpy-server / SDL2.dll / av*.dll / ...
```

`dist` 的 `include` 只会把文件塞进压缩包，**不进 MSI**（MSI 里默认只有 `bin\` 下的二进制）。所以 `wix/main.wxs` 里手加了两段：

- `toolsAdb`（`Bin\BinTools\BinToolsAdb`）—— `BDB843B4-…`
- `toolsScrcpy`（`Bin\BinTools\BinToolsScrcpy`）—— `3624500B-…`

另外还有一段 `AppStartMenuShortcut`（`ProgramMenuFolder\AppStartMenuDir`，`532E2FAC-…`），负责开始菜单：

```text
所有用户 → 开始菜单 → ADB Tools\ADB Tools   →   %ProgramFiles%\adbtools-rust\bin\adbtools-rust.exe
```

MSI 是 perMachine，所以落到**全用户**开始菜单；快捷方式图标复用 `ProductICO`（`assets\app.ico`），`WorkingDirectory='Bin'` 保证从开始菜单启动时工作目录正确。卸载时 `RemoveFolder` 会把 `ADB Tools` 这个开始菜单目录一起删掉。改显示名就改 `AppStartMenuDir` 的 `Name` 和 `Shortcut` 的 `Name` 两处。

这几个 Component 的 GUID 都是固定的，**升级时不要改**（改了会出现旧版本文件残留，开始菜单快捷方式也会重复）。同时 `dist-workspace.toml` 里写死了 `allow-dirty = ["msi"]`，否则 dist 一跑 generate 就把这几段覆盖掉。

代价是：`main.wxs` 不再受 dist 管理，以后升级到 WiX 4 或 dist 调整模板结构时，得把这些手工段搬过去。`[dist]` 里其他配置（版本、平台、签名）照常生效。

## 代码签名

走 SSL.com eSigner 云签名（CI 里没有 USB token，只能云签）。仓库 Settings → Secrets 里加四个：

| Secret | 内容 |
| --- | --- |
| `SSLDOTCOM_USERNAME` | SSL.com 账号邮箱 |
| `SSLDOTCOM_PASSWORD` | 账号密码 |
| `SSLDOTCOM_CREDENTIAL_ID` | eSigner 证书的 credential id，账号只有一张证书时可留空 |
| `SSLDOTCOM_TOTP_SECRET` | 绑定 eSigner 时给出的 TOTP 种子（不是 6 位验证码） |

`dist-workspace.toml` 里 `ssldotcom-windows-sign` **目前是注释掉的**，因为踩过一次坑：

> CI 里 `${{ secrets.SSLDOTCOM_* }}` 即使没配也是「存在但为空字符串」，dist 的检查是「env 存在就签」，
> 于是它会真的去调 eSigner，然后因为授权失败把整个 build 判失败：
> `× failed to sign windows artifacts (status: exit code: 10)`、`Error: The provided authorization grant is invalid`。
> 本地跑不会遇到——本地变量是「不存在」，dist 只 WARN 跳过。

所以顺序是：**先把四个 secret 配进仓库，再把那一行取消注释并 `dist generate`**。四个齐了之后 `sign-artifacts` 会把 exe 和 MSI 都签上，SmartScreen 不再报「未知发布者」。想先在沙箱验证流程，值写 `"test"`。换 Azure Artifact Signing 的话，配置换成：

```toml
[dist.azure-windows-sign]
endpoint = "https://weu.codesigning.azure.net/"
account-name = "你的签名账号"
certificate-profile-name = "你的证书配置文件名"
```

同时要在 CI 里加 `azure/login`（OIDC）和 `AZURE_CLIENT_ID` / `AZURE_TENANT_ID` / `AZURE_SUBSCRIPTION_ID` 三个 secret，它和 `ssldotcom-windows-sign` 不能同时开。

## 已知限制

- **MSI 是 perMachine**：装到 `%ProgramFiles%`，要管理员权限（UAC 提权；PATH 环境变量也是系统级的）。程序自己的 `settings.ini`、历史设备、Shell 右键菜单仍然在用户目录/HKCU，不冲突。
- **升级时程序在跑**：MSI 靠 Windows Installer 的 Restart Manager 提示关闭进程，装完不会自动重启程序。
- **卸载不会删 adb server**：`adb.exe` 被 kill 之前 `bin\tools` 删不干净，卸载前先在程序里退出、或在托盘「退出」。
- **MSI 是英文向导**（`Language=1033`）。要中文界面得引 `WixUI_zh-CN.wxl` 并改 `Product/@Language` 和 `Package/@SummaryCodepage`，目前没做。
- **没有自动更新**：升级靠重新装 MSI（`MajorUpgrade` 会自动卸旧版）或 `winget`。想加的话是 `dist` 之外的事，得程序里自己查 Releases。

## 校验

```powershell
# MSI 里到底装了什么（不实际安装）
$wi = New-Object -ComObject WindowsInstaller.Installer
$db = $wi.GetType().InvokeMember('OpenDatabase','InvokeMethod',$null,$wi,@("$PWD\target\distrib\adbtools-rust-x86_64-pc-windows-msvc.msi",0))
$v = $db.GetType().InvokeMember('OpenView','InvokeMethod',$null,$db,@('SELECT `File`,`FileName` FROM `File`'))
$v.GetType().InvokeMember('Execute','InvokeMethod',$null,$v,$null) | Out-Null
while ($r = $v.GetType().InvokeMember('Fetch','InvokeMethod',$null,$v,$null)) {
  ($r.GetType().InvokeMember('StringData','GetProperty',$null,$r,@(2)) -split '\|')[-1]
}

# 目录结构对齐与否，用管理安装铺一遍到临时目录
msiexec /a "$PWD\target\distrib\adbtools-rust-x86_64-pc-windows-msvc.msi" /qn TARGETDIR="$env:TEMP\msi-check"
```

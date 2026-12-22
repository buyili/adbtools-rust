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

## setup.exe（NSIS）

单文件安装包，脚本只有一份：`packaging/windows/installer.nsi`。由 `scripts\pack.ps1` 调 `makensis` 编译，产物 `dist\adbtools-rust-<版本>-x64-setup.exe`，同样带 `.sha256`。

```powershell
pwsh -File scripts\pack.ps1                 # zip + MSI + setup.exe
pwsh -File scripts\pack.ps1 -SkipInstaller  # 只出 zip / MSI
pwsh -File scripts\pack.ps1 -SkipBuild      # 不改代码，只重打包
```

需要本机装 NSIS 3（`winget install --id NSIS.NSIS -e`）。脚本找不到 `makensis.exe` 时只警告并跳过安装包，不会让整次打包失败；也可以用 `-Nsis <路径>` 指定。

它和 MSI 装出来的目录结构完全一致（`bin\` + `bin\tools\`），但**两套安装器不要同时用**：切换时先卸掉旧的，否则两边的 ARP 条目和文件所有权会打架。

### 和 MSI 的差别

| | MSI | setup.exe |
| --- | --- | --- |
| 工具链 | cargo-dist + WiX v3 | NSIS 3 + 手写 `.nsi` |
| 升级 | `MajorUpgrade` 自动卸旧版 | 直接覆盖安装（同一目录） |
| 程序在跑 | Restart Manager 提示 | 弹窗确认后 `taskkill`，静默安装直接杀 |
| PATH | `<Environment>` 表，卸载自动回滚 | 手写注册表 + `WM_SETTINGCHANGE` 广播 |
| 静默 | `msiexec /i x.msi /qn` | `setup.exe /S /D=<目录>` |
| 企业分发 | 支持（MST、GPO、修复安装） | 不支持 |

### 「加入系统 PATH」默认不勾选

组件页的「加入系统 PATH」**默认未勾选**，装完不会动系统 PATH；要用命令行直接敲 `adbtools-rust` 的用户自己在组件页勾上。默认不勾选由 `.onInit` 里无条件 `UnselectSection ${SEC_PATH}` 实现（section ID 只有在 `Section` 声明之后才是常量，所以 `.onInit` 写在 section 后面；`MUI2` 自己占用了 `.onGUIInit`，不能用那个回调）。

静默安装没有界面，因此**默认完全不碰 PATH**。要让静默安装也写 PATH，得显式给运行期开关 `/ADDPATH`（不是 `makensis` 的编译期 `/D`）：

```powershell
# 冒烟测试：装到临时目录，不碰 PATH
dist\adbtools-rust-1.0.1-x64-setup.exe /S /D=C:\temp\adbtools-smoke
C:\temp\adbtools-smoke\uninstall.exe /S

# 需要命令行直接可用
dist\adbtools-rust-1.0.1-x64-setup.exe /S /ADDPATH /D=C:\tools\adbtools
```

`/ADDPATH` 在 `.onInit` 里用 `${GetOptions}` 解析，给了就把组件页那一项也预先勾上（图形界面下同理），其余照常（文件、注册表、快捷方式）。`/D=` 仍然必须是最后一个参数、不带引号。

### PATH 的处理与限制

PATH 是安装包最危险的一步，NSIS 的字符串上限是 1024 字符，`ReadRegStr` 读到超长 PATH 会截断——写回去就是把用户的 PATH 写坏。所以：

- 系统 PATH 超过 1000 字符时**直接不动**，装完弹窗提示手动添加；
- 追加时先用 `shlwapi::StrStrIW` 查重（大小写不敏感），已在里面就不重复加；
- 卸载时只处理「在结尾」「在开头」「整个 PATH 就这一条」三种情况，中间位置不动、提示手动删；
- 安装成功会写 `HKLM\Software\adbtools-rust` 的 `PathAdded=1`，卸载据此判断要不要动 PATH。

改完 PATH 会向所有窗口广播 `WM_SETTINGCHANGE`，已打开的资源管理器/终端能直接读到新值，不用注销。

### 卸载

- `tools\` 里最容易被占住的是 `adb.exe`（adb server 常驻）。卸载先直接删目录，**删不掉才** `taskkill adb.exe / scrcpy.exe` 再重试，避免误杀用户其它 SDK 里的 adb。
- 仍然删不掉时提示重启后清理，不留半残目录。
- 用户目录下的 `settings.ini`、历史设备、Shell 右键菜单不删（和 MSI 一致）。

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

### setup.exe 由独立工作流补进 Release

`release.yml` 是 `dist generate` 生成的，手改会被覆盖，所以安装包不走它。另有一条 `.github/workflows/nsis-setup.yml`：

- 触发：`workflow_run`（挂在 `Release` 这个 workflow 跑完上，`conclusion == success` 且引用以 `v` 开头才跑），也可 `workflow_dispatch` 手填 tag；
  - 为什么不用 `release: published`：dist 建 Release 用的是 `GITHUB_TOKEN`，GitHub 不允许 `GITHUB_TOKEN` 引发新的 workflow run（防递归），那条路不会触发（v1.0.2 实测）；
- 步骤：`windows-latest` → `choco install nsis` → `gh release download` 取 `*-x86_64-pc-windows-msvc.zip` → 解压出 `adbtools-rust.exe` + `tools\` → `makensis` 按 `packaging\windows\installer.nsi` 编译 → 写 `.sha256` → `gh release upload --clobber`；
- **不重新编译 Rust**：exe 和 tools 取自 Release 上的 zip，保证和这一版二进制完全一致；
- 版本号从 tag 推：`v1.0.1` → `VERSION=1.0.1`、`VER4=1.0.1.0`（预发布后缀会被切掉，四段式缺位补 0）；
- 需要 `permissions: contents: write`，用内置 `GITHUB_TOKEN`，不用额外 secret。

本地 `pack.ps1` 走的是同一条路子：第 5 步优先取第 4 步刚从 zip 解出来的 `$green\adbtools-rust.exe` 和 `$green\tools`，`target\release` 只作为「没走 dist、直接 cargo build」时的兜底。这是必须的——dist 用 `lto = "thin"`、`[profile.release]` 用 `lto = true`，两个二进制大小都不一样，混用会让“绿色版/MSI 里的 exe”和“setup.exe 装上的 exe”对不上。改完之后同一个版本在本地和 CI 编出的 setup.exe 哈希完全相同。

手动补一次：

```powershell
gh workflow run "NSIS Setup" -f tag=v1.0.1
gh run watch
```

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

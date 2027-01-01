# 打包与发布

产物、签名、发版流程都在这里。配置只有两份：

| 文件 | 作用 | 谁来维护 |
| --- | --- | --- |
| `dist-workspace.toml` | dist 的全局配置：平台、include、签名 | 手动改 |
| `.github/workflows/release.yml` | CI：plan → build → sign → 上传 Release | **dist 生成**；Release 标题改为固定只显示 tag 名，见下文 |

安装包只有一种：NSIS 编的 `setup.exe`（`packaging/windows/installer.nsi`）。**MSI 方案已整体移除**——`[dist] installers` 为空，不再需要 WiX（`candle.exe` / `light.exe`）、`wix\main.wxs` 和 `Cargo.toml` 里的 `[package.metadata.wix]`。

## 一次性准备

本机出包只需要一个东西：

```powershell
# cargo-dist（0.34.0，与 dist-workspace.toml 里 cargo-dist-version 一致）
irm https://github.com/axodotdev/cargo-dist/releases/latest/download/cargo-dist-installer.ps1 | iex
```

出安装包还要 NSIS 3（`winget install --id NSIS.NSIS -e`），不装时 `pack.ps1` 只警告并跳过 setup.exe。

## 出包

```powershell
pwsh -File scripts\pack.ps1     # 带版本号，推荐
dist build --artifacts=local    # 裸产物，名字不带版本
```

`pack.ps1` 先跑 `dist build`，再把 zip 复制成带版本号的名字、重算 sha256，把绿色版解到 `dist\adbtools-rust-<版本>\`，最后调 `makensis` 出 setup.exe：

```text
dist\
├── adbtools-rust-1.0.0-x86_64-pc-windows-msvc.zip         9.3 MB
├── adbtools-rust-1.0.0-x86_64-pc-windows-msvc.zip.sha256
├── adbtools-rust-1.0.0-x64-setup.exe                      7.0 MB
├── adbtools-rust-1.0.0-x64-setup.exe.sha256
└── adbtools-rust-1.0.0\        解压即用的绿色版（exe + tools\ + README.md）
```

版本号取自 `Cargo.toml` 的 `[package] version`，不用手填。`-SkipBuild` 会跳过编译，只对 `target\distrib\` 里现成的 zip 改名。

`dist plan` 只打印「会出哪些产物」，不编译，改配置后先跑它——正常情况下应该只列出 `adbtools-rust-x86_64-pc-windows-msvc.zip`（外加可选签名产物）。

### 为什么 dist 自己的产物名不带版本

cargo-dist 的命名固定是 `应用名-target`（`adbtools-rust-x86_64-pc-windows-msvc.zip`），**没有改成带版本的配置项**——它的设计前提是「一个 tag 一个 Release，版本由 URL 里的 tag 表达」。所以：

- **GitHub Release 上的附件名保持 dist 默认**（不带版本）；
- **本地分发 / 存档走 `scripts\pack.ps1`**，文件名带版本，压缩包里也带着 `README.md` 说明版本。

真要连 Release 附件也带版本，只能改 dist 生成的 `release.yml`（需额外加 `allow-dirty = ["ci"]`，以后升级 dist 就不会再帮你更新 CI 了），或者另写一个 `release: published` 后处理 workflow 把附件重命名上传，两种都不建议，收益只是好看。

### Release 标题只显示 tag 名

dist 默认把 Release 标题取成 CHANGELOG 小节标题解析出的 `announcement_title`（形如 `v1.1.0 · 2026-12-28`，带日期段）。本仓库在 `release.yml` 的 `Create GitHub Release` 步骤里把 `--title` 改回纯 tag 名（`needs.plan.outputs.tag`），body 仍用 dist 生成的 `announcement_github_body`。

这是对 dist 生成文件的一处**有意改动**：以后 `dist generate` 重新生成 CI 后，需要把这一处再改回来（`--title` 用 `$RELEASE_TAG` 而非 `$ANNOUNCEMENT_TITLE`）。CHANGELOG 小节标题里的日期照常保留，不影响 body 与归档。

## setup.exe（NSIS）

单文件安装包，脚本只有一份：`packaging/windows/installer.nsi`。由 `scripts\pack.ps1` 调 `makensis` 编译，产物 `dist\adbtools-rust-<版本>-x64-setup.exe`，带 `.sha256`。

```powershell
pwsh -File scripts\pack.ps1                 # zip + setup.exe
pwsh -File scripts\pack.ps1 -SkipInstaller  # 只出 zip
pwsh -File scripts\pack.ps1 -SkipBuild      # 不改代码，只重打包
```

脚本找不到 `makensis.exe` 时只警告并跳过安装包，不会让整次打包失败；也可以用 `-Nsis <路径>` 指定。

### 装出来的目录结构

程序用 `resolve_tool()` 按 **exe 同级**的 `tools\` 找 adb 和 scrcpy，所以安装包必须把 tools 放到 `bin\tools\` 下，不能放安装根目录：

```text
%ProgramFiles%\adbtools-rust\
├── bin\
│   ├── adbtools-rust.exe
│   └── tools\
│       ├── platform-tools\   adb.exe / AdbWinApi.dll / AdbWinUsbApi.dll
│       └── scrcpy\           scrcpy.exe / scrcpy-server / SDL3.dll / av*.dll / ...
├── app.ico
└── uninstall.exe
```

开始菜单快捷方式落在**全用户**的 `所有用户 → 开始菜单 → ADB Tools\ADB Tools`，图标复用 `assets\app.ico`，卸载时把这个目录一起删掉。改显示名就改 `installer.nsi` 里 `CreateDirectory` / `CreateShortcut` 两处的 `ADB Tools`。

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

### 升级时保留 adb / scrcpy（可选）

随包的 adb / scrcpy 在升级时是整份覆盖 `bin\tools\` 的。手动换过更新版本的 adb（platform-tools）或 scrcpy 的人，可以在组件页勾一下把它留下来：

- 组件页「保留现有的 adb / scrcpy」：勾上就完全不动 `bin\tools\`，只替换 `adbtools-rust.exe` 以及卸载信息、快捷方式这些。安装目录里没有 `platform-tools\adb.exe` 时（首次安装）这一项直接不显示——没东西可留。
- 选择会写进 `HKLM\Software\adbtools-rust` 的 `KeepTools`（1/0），下次升级在 `.onInit` 里按它预勾；卸载时这个键跟别的安装信息一起删掉。
- 静默安装用运行期开关控制：`/KEEPTOOLS` 强制保留、`/REPLACETOOLS` 强制替换；两个都不给就按注册表里记的选择，没有记录时默认替换（和 1.0.5 及以前的安装包行为一致）。
- `SEC_MAIN` 里还有一次 `FileExists` 兜底：勾了保留但安装目录里没有 adb 时照样装，免得装出一个没 adb 的版本。

```powershell
# 覆盖安装并保留现成的 tools\（adb / scrcpy 不被换掉）
dist\adbtools-rust-<版本>-x64-setup.exe /S /KEEPTOOLS

# 明确要换成安装包自带的版本
dist\adbtools-rust-<版本>-x64-setup.exe /S /REPLACETOOLS
```

代价要清楚：保留的是**旧** scrcpy 与 `scrcpy-server`，新版本如果依赖新的 server 协议（比如新 Android 版本的投屏），保留后可能用不了；这种情况把这一项取消勾选再装一次即可。

### PATH 的处理与限制

PATH 是安装包最危险的一步，NSIS 的字符串上限是 1024 字符，`ReadRegStr` 读到超长 PATH 会截断——写回去就是把用户的 PATH 写坏。所以：

- 系统 PATH 超过 1000 字符时**直接不动**，装完弹窗提示手动添加；
- 追加时先用 `shlwapi::StrStrIW` 查重（大小写不敏感），已在里面就不重复加；
- 卸载时只处理「在结尾」「在开头」「整个 PATH 就这一条」三种情况，中间位置不动、提示手动删；
- 安装成功会写 `HKLM\Software\adbtools-rust` 的 `PathAdded=1`，卸载据此判断要不要动 PATH。

改完 PATH 会向所有窗口广播 `WM_SETTINGCHANGE`，已打开的资源管理器/终端能直接读到新值，不用注销。

### 升级与卸载

- 升级直接覆盖安装：`.onInit` 会从 `HKLM\Software\adbtools-rust\InstallDir` 沿用上次的安装目录（`/D=` 可以覆盖）。
- 自动更新用运行期开关 `/RESTART`：安装成功后（`.onInstSuccess`）经 `explorer.exe` 以普通权限重新启动 `$INSTDIR\bin\adbtools-rust.exe`；图形向导不带这个开关，行为不变。
- `tools\` 默认整份换成安装包自带的版本；勾「保留现有的 adb / scrcpy」（或 `/KEEPTOOLS`）就跳过，见上面小节。替换时先 `RMDir /r` 掉 `bin\tools\scrcpy\` 再铺新的：scrcpy 的 dll 名字跟着版本走（5.0 起是 SDL3 + FFmpeg 9），只覆盖不清理会留一堆旧 dll 死文件。
- 程序在跑时弹窗确认，确认后 `taskkill /F /IM adbtools-rust.exe`；静默安装不问，直接杀。
- 卸载优先删目录，`tools\` 删不掉才 `taskkill adb.exe / scrcpy.exe` 再重试——先杀会误伤用户其它 SDK 里的 adb。
- 仍然删不掉时提示重启后清理，不留半残目录。
- 用户目录下的 `settings.ini`、历史设备、Shell 右键菜单不删。

## 程序内更新

程序自己会查 Release 并把 setup.exe 拉下来装，实现全在 `src/update.rs`，跟打包链路只有一个约定：

- **Release 上必须有 `adbtools-rust-<版本>-x64-setup.exe`**。程序只认这个 `*-setup.exe` 后缀（zip、`.sha256`、msi 都跳过），没有它就只显示「有新版本」+「Release 页面」，不给下载按钮。
- **校验用资产自带的 `digest` 字段**（`sha256:...`），拿系统 `certutil -hashfile` 算本地哈希比对；接口没给 digest 的旧资产退化成只比文件大小。下载完不一致会删掉文件并报错，不会把坏包交给安装向导。

流程与几个必须这么做的点：

| 步骤 | 做法 | 为什么 |
| --- | --- | --- |
| 查版本 | `curl.exe` 取 `api.github.com/repos/buyili/adbtools-rust/releases/latest`，`--max-time 25`，按 HTTP 状态码分支（403 = 频率限制、0 = 网络不通） | 不引 HTTP 库，Windows 自带 curl；频率限制和断网要给人话，不能只说「失败」 |
| 比版本 | 只比 `x.y.z` 三段数字，`1.0.3-beta.1` 与 `1.0.3` 视为同版 | 预发布不该催人升级 |
| 下载 | `%TEMP%\adbtools-rust-update\<文件名>`，每 250ms 回报进度，`--retry 3` | 国内直连 GitHub 会 `Connection reset`，不重试大概率失败；同目录已有同大小且校验通过的文件直接复用 |
| 取消 | 掐掉 curl 进程 + 删半截文件 + 递增下载编号让旧回包失效 | 编号不递增的话，取消后飞回来的进度会把界面又拉回「下载中」 |
| 安装 | `ShellExecuteW(0, "runas", path, args, ...)`，返回值 >32 才算成功；成功才 `quit_pending` | setup.exe 带 `requireAdministrator`，`Command::spawn` 直接 740；`runas` 会弹 UAC，用户点「否」就留在界面上，不能退出 |
| 自动安装 | setup 安装版且 `update.autoInstall` 开着（默认开）时，发现新版自动下载校验，完成后自动传 `/S /RESTART` 静默安装；便携版不触发，仍在 About 手动点「下载并安装」走向导 | 自动路径不弹向导，但 perMachine 安装仍会弹一次 UAC；被拒时留在界面可手动重试，本轮不再自动重试 |
| 退出与重启 | 自动安装拉起安装包后本进程退出；`/RESTART` 让安装器在装完后经 `explorer.exe` 以普通权限重新启动新版。手动向导不带 `/RESTART`，仍由完成页勾选是否运行 | NSIS 要覆盖 `bin\adbtools-rust.exe`，文件被占着换不掉；提权安装器直接 `ExecShell` 会拉起管理员窗口，交给 `explorer.exe` 代启才是普通权限 |

UAC 弹窗期间 `ShellExecute` 是同步阻塞的（实测无人值守时约 2 分钟才返回），所以这一步扔在后台线程里，界面照常刷新；结果回来再决定退出还是弹错误。

安装包按运行期开关调用：

```powershell
# 自动更新（程序内使用）：静默安装并在装完后重启新版
dist\adbtools-rust-<版本>-x64-setup.exe /S /RESTART

# 手动向导（About 里点「退出并安装」）：照旧带界面
dist\adbtools-rust-<版本>-x64-setup.exe
```

## 发版

版本号只改 `Cargo.toml` 的 `version`，然后打 tag：

```powershell
# 改 Cargo.toml: version = "1.0.1"
git commit -am "1.0.1"
git tag v1.0.1
git push origin main --tags
```

tag 必须是 `v<version>`，且与 `Cargo.toml` 一致，否则 plan 阶段就会报错。CI 串起来是：
`plan`（核算产物，ubuntu）→ `build-local-artifacts`（编译 + 出 zip，windows）→ `build-global-artifacts`（汇总校验和，ubuntu）→ `sign-artifacts`（签名，windows-2022）→ `host`（上传 Release）。

### setup.exe 由独立工作流补进 Release

`release.yml` 是 `dist generate` 生成的，手改会被覆盖，所以安装包不走它。另有一条 `.github/workflows/nsis-setup.yml`：

- 触发：`workflow_run`（挂在 `Release` 这个 workflow 跑完上，`conclusion == success` 且引用以 `v` 开头才跑），也可 `workflow_dispatch` 手填 tag；
  - 为什么不用 `release: published`：dist 建 Release 用的是 `GITHUB_TOKEN`，GitHub 不允许 `GITHUB_TOKEN` 引发新的 workflow run（防递归），那条路不会触发（v1.0.2 实测）；
- 步骤：`windows-latest` → `choco install nsis` → `gh release download` 取 `*-x86_64-pc-windows-msvc.zip` → 解压出 `adbtools-rust.exe` + `tools\` → `makensis` 按 `packaging\windows\installer.nsi` 编译 → 写 `.sha256` → `gh release upload --clobber`；
- **不重新编译 Rust**：exe 和 tools 取自 Release 上的 zip，保证和这一版二进制完全一致；
- 版本号从 tag 推：`v1.0.1` → `VERSION=1.0.1`、`VER4=1.0.1.0`（预发布后缀会被切掉，四段式缺位补 0）；
- 需要 `permissions: contents: write`，用内置 `GITHUB_TOKEN`，不用额外 secret。

本地 `pack.ps1` 走的是同一条路子：第 5 步优先取第 4 步刚从 zip 解出来的 `$green\adbtools-rust.exe` 和 `$green\tools`，`target\release` 只作为「没走 dist、直接 cargo build」时的兜底。这是必须的——dist 用 `lto = "thin"`、`[profile.release]` 用 `lto = true`，两个二进制大小都不一样，混用会让「绿色版里的 exe」和「setup.exe 装上的 exe」对不上。改完之后同一个版本在本地和 CI 编出的 setup.exe 哈希完全相同。

手动补一次：

```powershell
gh workflow run "NSIS Setup" -f tag=v1.0.1
gh run watch
```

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

所以顺序是：**先把四个 secret 配进仓库，再把那一行取消注释并 `dist generate`**。四个齐了之后 `sign-artifacts` 会把 zip 里的 exe 签上，SmartScreen 不再报「未知发布者」。想先在沙箱验证流程，值写 `"test"`。

> MSI 移除后，签名只覆盖 dist 出的 exe。`setup.exe` 是 NSIS 在另一条工作流里编的，要签它得在 `nsis-setup.yml` 里单独加一步（signtool / eSigner），目前没做。

换 Azure Artifact Signing 的话，配置换成：

```toml
[dist.azure-windows-sign]
endpoint = "https://weu.codesigning.azure.net/"
account-name = "你的签名账号"
certificate-profile-name = "你的证书配置文件名"
```

同时要在 CI 里加 `azure/login`（OIDC）和 `AZURE_CLIENT_ID` / `AZURE_TENANT_ID` / `AZURE_SUBSCRIPTION_ID` 三个 secret，它和 `ssldotcom-windows-sign` 不能同时开。

## 已知限制

- **安装包是 perMachine**：装到 `%ProgramFiles%\adbtools-rust`，要管理员权限（UAC 提权；PATH 也是系统级的）。程序自己的 `settings.ini`、历史设备、Shell 右键菜单仍然在用户目录/HKCU，不冲突。
- **升级时程序在跑**：安装包弹窗确认后强杀进程，装完不会自动重启程序（原来的 MSI 靠 Restart Manager 提示，现在没有这层）。程序内自动更新会传 `/RESTART`，装完后经 `explorer.exe` 以普通权限重新拉起新版；手动向导仍由完成页勾选是否运行。
- **没有修复安装 / MST 定制**：MSI 那套企业分发能力（`msiexec /f`、MST、GPO）随着 MSI 移除一起没有了，只剩静默安装 `/S /D=` 与 `/ADDPATH`。
- **卸载不会删 adb server**：`adb.exe` 被 kill 之前 `bin\tools` 删不干净，卸载前先在程序里退出、或在托盘「退出」。
- **自动更新只覆盖 setup.exe**：程序内更新下载的是 `*-setup.exe`（perMachine，自动安装时也仍要一次 UAC），绿色版 zip 不能被自己覆盖；About 版本行会显示 `setup 安装版` 或 `便携版`（按注册表 `InstallDir` 与当前 exe 路径精确匹配，读不到或不匹配按便携版），setup 版默认自动下载静默安装并重启，便携版只能手动下载 setup 包更新；1.0.2 及更早的版本里没有更新器，升上来仍需手工装一次。完整说明见上面「程序内更新」。

## 校验

```powershell
# 产物校验和
Get-FileHash dist\adbtools-rust-1.0.1-x86_64-pc-windows-msvc.zip -Algorithm SHA256
Get-Content dist\adbtools-rust-1.0.1-x86_64-pc-windows-msvc.zip.sha256

# 目录结构对齐与否：静默装到临时目录（不碰 PATH），看一眼再卸
dist\adbtools-rust-1.0.1-x64-setup.exe /S /D=C:\temp\adbtools-check
Get-ChildItem C:\temp\adbtools-check\bin -Recurse -Depth 1 | Select-Object FullName
C:\temp\adbtools-check\uninstall.exe /S
```

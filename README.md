# ADB Tools（Rust + CPUI 版）

把 Flutter 版 [adb-tools](../flutter/adb-tools) 用 **Rust + [CPUI](https://crates.io/crates/cpui)** 重写的桌面工具，功能对齐原版：无线调试连接/配对、scrcpy 投屏、APK 安装、文件推送、命令控制台，开箱自带 adb 与 scrcpy，不用另外装。

![主界面](docs/main-dark.png)

## 功能

- **设备列表**：`adb devices -l` 每 10 秒刷新，区分 USB / 无线设备，自动补全品牌 + 型号（一次 `shell` 往返读 7 个属性），支持读取手机端自定义设备名（`settings get global adb_tools_device_name`，`b64:` 前缀按 base64url 解码）
- **无线连接**：`IP:端口` 直连、mDNS 自动发现（只收 `_adb-tls-connect`，默认 30 秒节流，间隔可在「设置」里调整）、配对（`adb pair`）；设备行上的 `TCP/IP`（`adb tcpip 5555`）和 `Wi-Fi`（重开端口 + 连到当前 Wi-Fi）两个按钮对**所有在线设备**都显示 —— Wi-Fi 连着时也可能要重开端口（adbd 重启后得重新监听），或者把不稳定的 mDNS 连接换成固定的 `ip:5555`。`Wi-Fi` 的顺序固定为 `tcpip 5555` → 取 IP 与端口 → `adb connect ip:port`：无线设备的 IP 直接取 serial 里的 host（tcpip 会重启 adbd、原连接随之失效，不能再从那条 transport 读 IP），mDNS 设备从扫描结果里查地址，只有 USB 设备才轮询 `ip addr show wlan0`；端口读 `getprop service.adb.tcp.port`、读不到回落 5555，connect 会多试几次等 adbd 重新监听，成功弹 toast 并立刻刷新列表；想反过来关掉端口时用设备行「更多 → 关闭 TCP/IP」（`adb usb`），adbd 退回 USB 模式、`service.adb.tcp.port` 置 -1，无线连着的设备会当场掉线（插回 USB 才能继续用），成功同样弹 toast 并刷新列表
- **mDNS 区块**：`Local（mDNS）` 独立成块，右上角可手动刷新；标题右侧固定以「上次刷新时间」打头 —— 上次扫完是 `14:05:32 · 发现 2 台`，扫描期间变成「扫描中… · 上次 14:05:30」、按钮置灰，失败时同样带时间（`14:05:32 · mDNS 不可用：…`），一眼看出列表/报错有多旧；结束后显示过滤后的条数，手动刷新失败保留上次结果并把错误首行写在标题旁。adb 输出里同名服务的 ` (2)` 后缀按 TAB 分列解析（以前按空白切会整行丢掉新端口）；已经连上的设备按 IP 从列表里去掉，条数跟着变 0，空态提示对应改成「发现的设备都已经连接」；无线调试直接连上的设备（serial 就是 mDNS 名字）不再被当成残留丢掉，同一台手机同时有 `ip:port` 和 mDNS 两条 transport 时按硬件号去重、只留能重连也能进历史的那条（硬件号读不到时宁可多列一条，不把两台同型号手机并掉）；每轮扫描后对每条地址做一次 250ms 的 TCP 探活，端口没响应的标「端口未响应」（标题旁写明「发现 2 台 · 1 个未响应」），条目仍然保留、可以照常 `Connect` 或在刷新后消失
- **扫码配对**：点 `Pair` 直接出二维码，手机「开发者选项 → 无线调试 → 使用二维码配对设备」扫一下即可 —— 手机扫到后会以二维码里的服务名广播 `_adb-tls-pairing._tcp`，这边从 mDNS 认出来自动 `adb pair`，再顺着 `_adb-tls-connect._tcp` 自动 `adb connect`，配对成功自动关框。二维码 2 分钟有效，右下角有倒计时（最后 20 秒变红），过期后二维码收起来、提示换一张；Android 11 以下没有扫码入口，用「改用配对码」手输 IP:端口和 6 位码
- **历史设备**：只记无线连接过的设备（`ip:port`），USB 连接过的设备不进历史；连过的地址落盘保存，列表里直接一键重连。同一台手机**插着 USB 或正以 mDNS 名称连着时，这条 Wi-Fi 地址照样留在历史里**，副标题标注「已连接（USB）」/「已连接（无线）」，点 `Connect` 就能走 Wi-Fi 连上去；只有同机已经有 `ip:port` 在线时才隐藏，不和 Devices 里那行重复。行内 `↗` 把这台的 `IP` 和端口填回顶部两个输入框（光标落在 IP 末尾），改完再 `Connect`。mDNS 发现的行同样有这个入口，USB 设备没有端口，所以不显示
- **断开连接**：无线设备行内就有红色的断链按钮，点一下走 `adb disconnect <serial>`，掉线（offline）的无线设备也能先断开重连；USB 设备不显示（对它断开没有意义）
- **scrcpy 投屏**：随包 scrcpy v5.0.1（SDL3 + FFmpeg 9，视频默认走显卡硬解），码率 1–128 Mbps、关屏、显示触控、保持唤醒、键盘输入方式（`--keyboard`：`SDK (default)` / `UHID` / `AOA` / `Disabled` 四档，默认 SDK 不传参；UHID / AOA 需先在手机里配好物理键盘布局，AOA 仅 USB 可用）五个选项，参数拼好后以 `CREATE_NO_WINDOW` 起独立进程（不会顺带蹦出一串终端黑框），输出实时回填。投屏的 `-s` 直接用选中那台的 serial —— 包括 mDNS 重名时带空格的 `adb-…… (2)._adb-tls-connect._tcp`（scrcpy 4.0 起自己就能认）。个别显卡驱动上硬解画面异常时，在命令框写 `scrcpy --hwdec=disabled` 退回软解
- **APK 安装 / 文件推送**：拖拽文件到窗口或点选文件，安装走 `adb install -r`，推送走 `adb push --sync` 到 `/sdcard/ADBTools/`
- **命令控制台**：随便写 `adb …` / `scrcpy …` / `shell …` / `install <path>` / `push <path>` / `shizuku` / `brevent` / `tcpip` / `usb`，其余按 `adb -s <serial> shell …` 执行；输入框下方先给一行预览，告诉你这条最终会怎么跑。`Examples` 里有 20 条常用命令，点命令本身直接执行，点行尾的「填入」把它放进输入框（光标停在末尾，改完再按 Execute 或回车）；`version` / `devices` / `mdns` 这类不挑设备的示例没选设备也能跑，`shell …` 那类未选设备时置灰（`Execute` 按钮同样要选设备才亮）。`shell` 后面的整段原样交给手机端 shell，管道和引号都能用
- **已执行命令的四个操作**：输出区每条命令右侧有复制、查看完整输出（弹窗看可选中全文）、填入输入框（改完再跑）、重跑。重跑沿用原来的设备和超时，`install` / `push` / `uninstall` / `pm clear` / 单独的 `rm` 会先弹确认框，设备掉线则直接拒绝；命令太长时命令和输出都按面板宽度折行，不横向截断。输出区按时间正序（最早一条在上），新命令一入列就自动滚到它 —— 正在往上翻旧结果也会拉回最新，单条输出变长则只在停在底部时跟随、翻上去不打扰；单条输出底部留 20px、任务之间合计 28px。标题行还能一键滚到顶部 / 底部。命令框的 `Clear` 只清输入，输出标题右侧的 `Clear` 清输出列表
- **命令自动补全**：接的是原版那份 43 KB 数据集（202 条命令 + 20 条 adb 子命令 + 59 条权限），外加设备上已安装的包名，四类候选随输入实时出现：命令、`adb` 子命令、`pm grant/revoke` 的权限、`pm enable/disable` 的包名；↑↓ 选、Tab / Enter 填入（光标留在末尾）或直接鼠标点，Esc 收起。`adb shell …` / `adb exec-out …` 之后会自动回到普通 shell 的补全规则
- **adb 环境检测**：顶栏「环境」里自动探一遍 —— 当前用的 adb（路径 + 版本 `1.0.41 · 37.0.3`）、正在运行的 server（版本、端口、`server-status` 里报的 exe 路径、USB / mDNS 后端），以及这份 server exe、PATH、随包 `tools`、`ANDROID_HOME`、`ANDROID_SDK_ROOT` 里所有 adb 的版本清单（同一文件多来源合并成一行）。候选列表单选，点了就切换执行命令用的 adb（写 `tool.adb`，重启后仍生效），「自动」则回到原查找顺序。对话框里每处路径（当前 adb、server 程序、候选 adb、scrcpy）右侧都有文件夹按钮，点了在资源管理器里定位到该文件，不存在的路径不出按钮，路径文字仍可拖选复制。探测只跑 `adb version`，server 先探端口再问版本，检测本身不会拉起或重启 server
- **其它**：Shizuku / Brevent 启动、设备重命名、已连接设备行右键菜单（`复制`、`手机快捷操作`、常用命令）、System/Light/Dark 主题（原生标题栏一起跟随）、窗口与 exe 图标、输出记录可清空；主界面左右两栏按可用宽度 6:4 加权分配，全屏时等比放大，缩到最小宽度也不会溢出
- **资源管理器右键菜单**：顶栏「右键菜单」按钮（图标随状态：已注册是勾、没装是加号）管 Windows Shell 的「使用 ADBTools (Rust) 打开」—— 注册在 `HKCU\Software\Classes\*\shell\ADBToolsRust`（对任意文件生效，不需要管理员），`command` 里留 `%1`，点一下就把文件带进待安装列表。菜单图标写成菜单项下的 `Icon` **命名值**（`"<exe>",0`），不是子键 —— Win11 的 Explorer 不再回退去读子键；对话框里显示当前构建、注册表里真实的菜单名和 `EXE 路径`，exe 换了位置或文案和当前 build 不一致就提示「更新」。Debug / Release 用不同 key（`ADBToolsRust_Debug` / `ADBToolsRust`），两份能共存，也和 Flutter 版的 `ADBTools` 各装各的
- **在线更新**：About 里查 GitHub 上的最新 Release（`api.github.com/repos/buyili/adbtools-rust/releases/latest`），比版本号发现新版就摊开说明，点「下载并安装」把 `*-setup.exe` 下到 `%TEMP%\adbtools-rust-update\`，用 Release 资产自带的 `digest` 做 SHA256 校验，校验通过才给「退出并安装」——走 `ShellExecute(..., "runas")` 弹 UAC 拉起 NSIS 向导，然后本进程退出，否则安装包换不掉 exe。下载中途能取消（curl 被掐掉、半截文件删掉），换页/关框不影响下载；发现新版本时顶栏「环境」左边多一个 `↑ v1.0.10` 小徽标。启动时自动查一次、一天最多一次（`update.autoCheck=0` 关掉），HTTP 走系统自带的 `curl.exe`，没引 HTTP 库。About 版本行还会标出运行形态：`setup 安装版` 或 `便携版`（按注册表 `InstallDir` 与当前 exe 路径精确比对，同机两份并存不会误判）；**setup 安装版**默认开启「自动下载并安装更新」（`update.autoInstall=0` 可在 About 关掉）：发现新版自动下载并校验，随后 `setup.exe /S /RESTART` 静默安装并自动重启新版（安装包是 perMachine，仍会弹一次 UAC；点「否」留在旧版界面，可手动重试）；便携版不显示该勾选项，仍按下「下载并安装」手动装 setup 包
- **单实例**：再从右键菜单打开第二个文件时，新进程把路径转给已在跑的窗口（`127.0.0.1:6765/6766`）后自己退出，老窗口被拉到前台、文件直接入列。端口和 Flutter 版的 6665/6666 是分开的，两个版本可以同时开，互不抢文件
- **Debug / Release 区分**：Debug 构建顶栏版本号后面挂一个橙边「Debug」小徽标，窗口标题是 `ADB Tools — Debug`（Release 就是 `ADB Tools`，不带标记），托盘悬停提示和 About 也跟着带；About 里还写了单实例端口和当前 exe 路径，方便确认右键打开的文件进了哪个进程。两版同时开时任务栏上是两个图标，不会合并
- **托盘**：点窗口的关闭按钮不退出，而是把窗口藏到托盘（图标在通知区的溢出栏里）。托盘图标左键单击唤回窗口并强制刷新一次设备 / mDNS，右键出「打开主窗口 / 退出」；真要退出走托盘菜单的「退出」或顶栏右上角那个电源图标按钮。开关在顶栏「设置」对话框里（「关闭窗口」一节，`settings.ini` 的 `window.closeToTray=1`），关掉后关闭按钮恢复成直接退出。窗口藏在托盘时，从资源管理器右键再打开一个文件也会把它叫回来

按模块拆开的完整功能清单（规则、实现要点、代码位置）见 [docs/features.md](docs/features.md)。

## 构建与运行

```powershell
cargo build --release
.\target\release\adbtools-rust.exe
```

只有两个运行期依赖：`cpui = "0.2.1"`（界面）和 `qrcode = "0.15"`（只用来出二维码矩阵，关掉了 image / svg 后端）。构建期多一个 `winresource = "0.1"`，只负责把 `assets/app.ico` 嵌进 exe 的资源段，不参与运行。Rust 1.89+ / edition 2021。

### 图标

图标是橙色 Rust 齿轮 + 内部镂空的 Android 机器人头，透明底。`assets/` 下三个文件都从同一张母版 `icon-source.png` 确定性生成，改了母版就重跑脚本：

```powershell
pwsh -File scripts\make-icon.ps1
```

| 文件 | 用途 |
| --- | --- |
| `assets/icon-source.png` | 母版（1536×1536，深色底板） |
| `assets/icon.png` | 512×512 透明底橙色版，窗口图标（`Options::icon`） |
| `assets/icon-white.png` | 512×512 透明底纯白版，给深色背景/浅色界面留用 |
| `assets/app.ico` | 16/24/32/48/64/128/256 七个尺寸，`build.rs` 嵌进 exe 资源 |

脚本做的事：等比缩到 512 → 按**色度**（`max-min` 通道差）判图形，中性深灰底板整片转透明 → 裁掉透明边、留 4% 留白 → 单色填充 → 打包 ICO。用色度而不是亮度，是因为底板边缘抗锯齿后会偏亮，用亮度会把圆角底板一圈误留成实色。

### 打包（绿色版 / setup.exe）

绿色版 zip 由 [cargo-dist](https://axodotdev.github.io/cargo-dist/) 出，配置在 `dist-workspace.toml`；安装包只有 NSIS 的 setup.exe，脚本在 `packaging\windows\installer.nsi`：

```powershell
pwsh -File scripts\pack.ps1   # 出带版本号的包，落在 dist\
```

产物名带版本（版本号取自 `Cargo.toml`）：`adbtools-rust-1.0.10-x86_64-pc-windows-msvc.zip` 带 `.sha256`，绿色版同时解到 `dist\adbtools-rust-1.0.10\` 直接能跑。想自己跑裸 dist 命令就是 `dist build --artifacts=local`，产物在 `target\distrib\`，但那边的名字不带版本。

本机还要装 NSIS 3 才能出 setup.exe（`winget install --id NSIS.NSIS -e`）；没装时脚本会警告并跳过，只出 zip，也可以 `-SkipInstaller` 明确跳过。

发版时 CI 会自动补安装包：`.github/workflows/nsis-setup.yml` 在 Release 发布后取那条 zip 重新编一次 `setup.exe` 并上传（不重编 Rust，也不碰 `dist` 生成的 `release.yml`）。

| 产物 | 结构 |
| --- | --- |
| `adbtools-rust-x86_64-pc-windows-msvc.zip` | 绿色版：`adbtools-rust.exe` + `tools\` + `README.md` 同层解压即用（约 20 MB） |
| `adbtools-rust-1.0.10-x64-setup.exe` | 安装版（NSIS）：一个文件装完 exe + tools，装到 `%ProgramFiles%\adbtools-rust\bin\`；开始菜单、卸载；「加入系统 PATH」默认不勾选；`/S /D=<目录>` 静默安装，加 `/ADDPATH` 才写 PATH；升级时组件页可勾「保留现有的 adb / scrcpy」（静默 `/KEEPTOOLS`），手动换过的 adb 不被覆盖 |

```text
%ProgramFiles%\adbtools-rust\bin\
├── adbtools-rust.exe
└── tools\
    ├── platform-tools\   # adb.exe + AdbWinApi.dll + AdbWinUsbApi.dll
    └── scrcpy\           # scrcpy.exe + scrcpy-server + SDL3 / av* 等 dll（v5.0.1）
```

推 `v*` tag 会触发 `.github/workflows/release.yml`，自动出 zip 并上传 GitHub Release；仓库配好 `SSLDOTCOM_*` 四个 secret 后顺带做代码签名。细节见 [docs/packaging.md](docs/packaging.md)。

### 自动更新的前提

程序里的更新只认 Release 上文件名以 **`-setup.exe`** 结尾的资产（实际产物是 `adbtools-rust-<版本>-x64-setup.exe`）：没有这个附件时，About 只会给出「有新版本」和「Release 页面」，不会出现下载按钮（绿色版 zip 不能自我覆盖，不参与更新）。CI 的 `nsis-setup.yml` 会在 Release 发布后自动补一个，所以正常发版不用管；但**先发 Release 再补 setup.exe 的那几分钟里，点更新会拿不到安装包**。另外 1.0.2 及更早的版本里没有更新器，从那些版本升上来还得手工装一次。

## 配置

`%APPDATA%\adbtools-rust\settings.ini`，首次运行自动生成，纯文本可直接改：

| 键 | 说明 |
| --- | --- |
| `theme` | `system` / `light` / `dark` |
| `scrcpy.bitrate` | 码率，单位 Mbps |
| `scrcpy.turnScreenOff` / `showTouches` / `stayAwake` | 三个投屏开关 |
| `scrcpy.keyboard` | 键盘输入方式，对应 `--keyboard`：`sdk`（默认）/ `uhid` / `aoa` / `disabled` |
| `tool.adb` / `tool.scrcpy` | 手动指定可执行文件路径 |
| `window.closeToTray` | `1` / `0`，点关闭按钮时隐藏到托盘（默认 `1`） |
| `mdns.intervalSecs` | mDNS 自动扫描间隔，秒（默认 `30`，钳到 10–300；「设置」里的下拉就是改这一项） |
| `mdns.autoRefresh` | `1` / `0`，是否按间隔自动扫描 mDNS 设备（默认 `1`；关闭后只能点刷新按钮手动扫） |
| `devices.intervalSecs` | 在线设备列表自动刷新间隔，秒（默认 `30`，钳到 5–300） |
| `devices.autoRefresh` | `1` / `0`，是否按间隔自动刷新在线设备列表（默认 `1`；关闭后只能点刷新按钮手动刷） |
| `update.autoCheck` | `1` / `0`，启动时是否自动检查更新（默认开，一天最多一次） |
| `update.lastCheck` | 上次检查的毫秒时间戳，用来算「一天一次」的节流 |
| `alias=<key>` | 设备别名 |
| `device=<8 个 \t 分隔字段>` | 历史设备记录（只存 `ip:port`；USB 串号行读进来时会丢掉，文件随之清干净） |

转义规则：`%` → `%25`、`\t` → `%09`、`\n` → `%0A`、`\r` → `%0D`；写盘是 tmp + rename 的原子替换。

## 工具查找顺序

1. 配置里显式写的路径
2. 程序所在目录的 `tools\...`（绿色版用这个）
3. 编译时工程目录的 `tools\...`（开发时用这个）
4. 当前工作目录
5. `PATH`

被调用的 adb、reg、curl 统一加了 `CREATE_NO_WINDOW`，不会闪黑框。scrcpy 也是 `CREATE_NO_WINDOW`：它自己起 adb 时会继承父进程的控制台，父进程若连控制台都没有（`DETACHED_PROCESS` 就是），系统会给每个 adb 新分配一个，一次投屏就冒出几个黑框。

投屏时 scrcpy 用的是这里解析到的**同一个** adb：启动前把该路径写进子进程的 `ADB` 环境变量（scrcpy 只认这个变量，Windows 上不会去 exe 同目录找 `adb.exe`），所以随包 adb 即使不在 `PATH` 里，投屏也能用上它；解析结果只是裸名字 `adb` 时不设，保持继承。

## adb 环境检测

顶栏「环境」按钮点开就自动检测一次（后台线程，标题右侧转圈），「重新检测」可以随时再跑：

- **当前使用**：程序执行 adb 命令真正会调到的那条路径 + `adb version` 的版本（`1.0.41 · 37.0.3`，老版本只有协议版本）。顶栏「环境」的 tooltip 也会带上这个版本和 server 版本。
- **adb server**：先 `TcpStream::connect_timeout` 探 `127.0.0.1:5037`（设了 `ANDROID_ADB_SERVER_PORT` / `ADB_SERVER_SOCKET` 就按它来），不通直接写「未运行」；通了才跑 `adb server-status`，列出 server 版本、端点、`executable_absolute_path`（server 自己的 exe，排查「换过 adb 但 server 还是老的」最直接）、USB 后端、mDNS 后端和 `mdns_enabled`。34 及更老的 server 不回这个 exe 字段，就顺着监听端口的 PID 反查（`netstat -ano` + PowerShell 读进程路径），拿不到也不报错。客户端和 server 版本对不上时补一行提醒：下一条命令会重启 server，无线连接要重连。这条 exe 同时会作为候选列进下面的清单（标「运行中的 server」），哪怕它不在 PATH 里也能点一下切过去。
- **候选清单**：来源顺序是「当前使用 → 运行中的 server → 随包 `tools\platform-tools` → 手动指定 → `PATH` 每个目录 → `ANDROID_HOME → ANDROID_SDK_ROOT` 的 `platform-tools`」，按规范化路径去重，来源合并成 `随包 · PATH` 这种标签；每个候选只跑 `adb version`（3 秒超时），跑不起来的（不是 adb、没权限）置灰并写失败首行。正在跑 server 的那份 adb 文件已经删了就不列，只在上面那行「server 程序 …」里留着。
- **切换**：候选前面单选，点了立刻生效 —— 写 `settings.ini` 的 `tool.adb`、重建内部 `Adb`、弹 toast、重新检测并刷新设备列表；选「自动」就把 `tool.adb` 清空，回到上面的查找顺序。探测本身不会拉起或重启 server：除了 `adb version`，只有端口真的通着才会去问 `server-status`。

## mDNS 与 Bonjour（Windows）

Windows 上 adb 的 mDNS 分两代：34 以前的构建是包着 Apple `Bonjour Service`（`mDNSResponder.exe`）的客户端，服务一停，adb server 里的 mDNS 后端就永久失效且不会自愈；34 起的 `OPENSCREEN`、37 起的 `LIBADBMDNS` 是编译进 adb 的实现，不依赖系统服务。无论哪一代挂了，表现都差不多：`adb mdns services` 挂住、无线调试设备列表空着、扫码配对一直等。

- 程序会自动诊断：扫描失败时读一次 `adb server-status` 的 `mdns_backend` / `mdns_enabled` 和 `sc.exe query "Bonjour Service"`，把原因写成一句话放在 `Local（mDNS）` 标题旁，右侧出「排查」按钮（只读展示 + 可复制的命令，不替你改系统服务）。归因跟着后端走：内置后端失败不会赖 Bonjour。
- 坏环境里自动扫描会退避：连续失败两次后从正常间隔退到 5 分钟一次，手动刷新不受限；正常间隔可在顶栏「设置」里改（默认 30 秒，10–300 秒）。
- 扫码配对遇到「Bonjour 停用 / 未安装 / `ADB_MDNS=0`」这类硬故障会立刻收工，把「改用配对码」提为主按钮：`adb pair ip:端口 码` 不走 mDNS，这条路始终可用。
- 手动恢复：`sc.exe start "Bonjour Service"`，然后 `adb kill-server` + `adb start-server`（mDNS 后端只随 server 重建）。也可以用「排查」里的「重启 adb server」按钮代替后两条。

细节见 [docs/features.md](docs/features.md) 第 3 节。

## 目录

```
build.rs       把 assets/app.ico 嵌进 exe 资源段（资源管理器/任务栏图标）
src/
├── main.rs      入口、窗口选项、窗口图标、原生标题栏深色适配、启动参数
├── app.rs       全部界面与交互
├── adb.rs       adb 命令封装与输出解析（含 base64url 实现、adb 环境检测与版本解析）
├── scrcpy.rs    scrcpy 参数拼装与启动
├── model.rs     Device / 任务 / 配置等数据结构
├── qr.rs        扫码配对：生成一次性服务名 / 密码、二维码矩阵转位图
├── autocomplete.rs  shell 命令补全：数据集解析、四类候选判定、前缀过滤
├── shell_menu.rs  Windows 右键菜单：注册表读写、状态判断、安装/卸载
├── instance.rs  单实例：端口抢占、文件路径转交给已有窗口
├── tray.rs      托盘图标：隐藏消息窗口 + Shell_NotifyIconW，事件转给界面
├── update.rs    在线更新：查 Release、解析 JSON、curl 下载、sha256 校验、拉起安装包
└── store.rs     settings.ini 读写
assets/command_examples.json       示例命令（编译期 include_str! 进二进制）
assets/ashell_autocomplete_data.json  补全数据集：202 条命令 / 20 条 adb 子命令 / 59 个权限
assets/icon-source.png         图标母版
assets/icon.png / icon-white.png   透明底橙色 / 纯白 512×512
assets/app.ico                 多尺寸图标，嵌进 exe
scripts/make-icon.ps1          母版 → 上面三个文件的生成脚本
tools/                         随包 adb 与 scrcpy
dist/                          打包好的绿色版
```

## 和 Flutter 版的差异

- 原版的自动补全数据（`assets/ashell_autocomplete_data.json`）原样搬过来了，但补全逻辑按 cpui 的输入框重写：候选面板是自己画的（两行式：命令 + 英文说明），原版那套 Flutter 组件没有对应物
- 原版 About 里拉 GitHub API 的 release history 需要联网，这里换成本地的功能列表 + 只查一次 `latest` 的在线更新：不列全部历史，够用又不拖慢开框
- 原版「断开连接」藏在设备行的「+」（more）菜单里，这里提到行内做成按钮，和 Scrcpy 并排，少一次点击
- 原版配对只有「输 IP + 6 位码」一种方式，这里加了 Android Studio 那套扫码配对：一次性 `studio-xxxx` 服务名 + 密码编进 `WIFI:T:ADB;S:…;P:…;;` 二维码，手机扫完会自己广播 `_adb-tls-pairing._tcp`，这边按名字从 `adb mdns services` 里找回来再 `adb pair`（TLS / SPAKE2 握手仍然交给 adb，不用自己实现协议）
- 其它功能一一对应，配置从 `shared_preferences` 换成本地的 ini 文件

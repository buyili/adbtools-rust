# ADB Tools（Rust + CPUI 版）

把 Flutter 版 [adb-tools](../flutter/adb-tools) 用 **Rust + [CPUI](https://crates.io/crates/cpui)** 重写的桌面工具，功能对齐原版：无线调试连接/配对、scrcpy 投屏、APK 安装、文件推送、命令控制台，开箱自带 adb 与 scrcpy，不用另外装。

![主界面](docs/main-dark.png)

## 功能

- **设备列表**：`adb devices -l` 每 10 秒刷新，区分 USB / 无线设备，自动补全品牌 + 型号（一次 `shell` 往返读 7 个属性），支持读取手机端自定义设备名（`settings get global adb_tools_device_name`，`b64:` 前缀按 base64url 解码）
- **无线连接**：`IP:端口` 直连、mDNS 自动发现（只收 `_adb-tls-connect`，30 秒节流）、配对（`adb pair`）、USB 设备一键 `tcpip 5555` + 切到当前 Wi-Fi
- **扫码配对**：点 `Pair` 直接出二维码，手机「开发者选项 → 无线调试 → 使用二维码配对设备」扫一下即可 —— 手机扫到后会以二维码里的服务名广播 `_adb-tls-pairing._tcp`，这边从 mDNS 认出来自动 `adb pair`，再顺着 `_adb-tls-connect._tcp` 自动 `adb connect`，配对成功自动关框。二维码 2 分钟有效，右下角有倒计时（最后 20 秒变红），过期后二维码收起来、提示换一张；Android 11 以下没有扫码入口，用「改用配对码」手输 IP:端口和 6 位码
- **历史设备**：连过的设备落盘保存，列表里直接一键重连
- **断开连接**：无线设备行内就有红色的断链按钮，点一下走 `adb disconnect <serial>`，掉线（offline）的无线设备也能先断开重连；USB 设备不显示（对它断开没有意义）
- **scrcpy 投屏**：码率 1–128 Mbps、关屏、显示触控、保持唤醒四个选项，参数拼好后脱离进程启动，输出实时回填
- **APK 安装 / 文件推送**：拖拽文件到窗口或点选文件，安装走 `adb install -r`，推送走 `adb push --sync` 到 `/sdcard/ADBTools/`
- **命令控制台**：随便写 `adb …` / `scrcpy …` / `shell …` / `install <path>` / `push <path>` / `shizuku` / `brevent` / `tcpip`，其余按 `adb -s <serial> shell …` 执行；`Examples` 里有 18 条常用命令，点命令本身直接执行，点行尾的「填入」把它放进输入框（光标停在末尾，改完再按 Execute 或回车）。不需要设备的 `version` / `devices` / `mdns` 不挑设备，`shell …` 那类没选设备时置灰；`shell` 后面的整段原样交给手机端 shell，管道和引号都能用
- **命令自动补全**：接的是原版那份 43 KB 数据集（202 条命令 + 20 条 adb 子命令 + 59 条权限），外加设备上已安装的包名，四类候选随输入实时出现：命令、`adb` 子命令、`pm grant/revoke` 的权限、`pm enable/disable` 的包名；↑↓ 选、Tab / Enter 填入（光标留在末尾）或直接鼠标点，Esc 收起。`adb shell …` / `adb exec-out …` 之后会自动回到普通 shell 的补全规则
- **其它**：Shizuku / Brevent 启动、设备重命名、System/Light/Dark 主题（原生标题栏一起跟随）、输出记录可清空

## 构建与运行

```powershell
cargo build --release
.\target\release\adbtools-rust.exe
```

只有两个依赖：`cpui = "0.2.1"`（界面）和 `qrcode = "0.15"`（只用来出二维码矩阵，关掉了 image / svg 后端）。Rust 1.89+ / edition 2021。

### 打包成绿色版

把 `adbtools-rust.exe` 和 `tools\` 放在同一层目录即可，`tools\` 里已经有 adb 和 scrcpy：

```
adbtools-rust\
├── adbtools-rust.exe
├── tools\
│   ├── platform-tools\   # adb.exe + AdbWinApi.dll + AdbWinUsbApi.dll
│   └── scrcpy\           # scrcpy.exe + scrcpy-server + SDL2 等 dll
└── README.md
```

`dist\adbtools-rust\` 就是按这个结构打好的（约 20 MB）。

## 配置

`%APPDATA%\adbtools-rust\settings.ini`，首次运行自动生成，纯文本可直接改：

| 键 | 说明 |
| --- | --- |
| `theme` | `system` / `light` / `dark` |
| `scrcpy.bitrate` | 码率，单位 Mbps |
| `scrcpy.turnScreenOff` / `showTouches` / `stayAwake` | 三个投屏开关 |
| `tool.adb` / `tool.scrcpy` | 手动指定可执行文件路径 |
| `alias=<key>` | 设备别名 |
| `device=<8 个 \t 分隔字段>` | 历史设备记录 |

转义规则：`%` → `%25`、`\t` → `%09`、`\n` → `%0A`、`\r` → `%0D`；写盘是 tmp + rename 的原子替换。

## 工具查找顺序

1. 配置里显式写的路径
2. 程序所在目录的 `tools\...`（绿色版用这个）
3. 编译时工程目录的 `tools\...`（开发时用这个）
4. 当前工作目录
5. `PATH`

被调用的 adb 统一加了 `CREATE_NO_WINDOW`，不会闪黑框；scrcpy 用 `DETACHED_PROCESS` 独立运行。

## 目录

```
src/
├── main.rs      入口、窗口选项、原生标题栏深色适配
├── app.rs       全部界面与交互
├── adb.rs       adb 命令封装与输出解析（含 base64url 实现）
├── scrcpy.rs    scrcpy 参数拼装与启动
├── model.rs     Device / 任务 / 配置等数据结构
├── qr.rs        扫码配对：生成一次性服务名 / 密码、二维码矩阵转位图
└── store.rs     settings.ini 读写
assets/command_examples.json   示例命令（编译期 include_str! 进二进制）
tools/                         随包 adb 与 scrcpy
dist/                          打包好的绿色版
```

## 和 Flutter 版的差异

- 原版的自动补全数据（`assets/ashell_autocomplete_data.json`）原样搬过来了，但补全逻辑按 cpui 的输入框重写：候选面板是自己画的（两行式：命令 + 英文说明），原版那套 Flutter 组件没有对应物
- 原版 About 里拉 GitHub API 的 release history 需要联网，这里换成纯本地的功能列表
- 原版「断开连接」藏在设备行的「+」（more）菜单里，这里提到行内做成按钮，和 Scrcpy 并排，少一次点击
- 原版配对只有「输 IP + 6 位码」一种方式，这里加了 Android Studio 那套扫码配对：一次性 `studio-xxxx` 服务名 + 密码编进 `WIFI:T:ADB;S:…;P:…;;` 二维码，手机扫完会自己广播 `_adb-tls-pairing._tcp`，这边按名字从 `adb mdns services` 里找回来再 `adb pair`（TLS / SPAKE2 握手仍然交给 adb，不用自己实现协议）
- 其它功能一一对应，配置从 `shared_preferences` 换成本地的 ini 文件

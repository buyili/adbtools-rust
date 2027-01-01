# 功能清单

按模块清点 v1.0.10 已有的能力，每条写清「规则 / 实现要点 / 代码位置」。使用方式看 [README](../README.md)，产物与发版看 [packaging.md](packaging.md)。

位置只写到函数名、不写行号：代码会动，函数名相对稳定。

## 模块索引

| 模块 | 职责 | 文件 |
| --- | --- | --- |
| 启动与单实例 | 启动参数、抢占主实例、窗口选项、标题栏主题 | `main.rs`、`instance.rs` |
| 设备发现 | `adb devices -l` 轮询、属性补全、双 transport 去重 | `app.rs`、`adb.rs` |
| 无线连接与配对 | 直连、TCP/IP、Wi-Fi 切换、mDNS、扫码/配对码 | `app.rs`、`adb.rs`、`qr.rs` |
| 文件与安装 | 待安装列表、拖放、`install` / `push` | `app.rs` |
| 投屏 | scrcpy 参数与进程 | `scrcpy.rs` |
| 命令控制台 | 命令解析、执行、输出区、示例、重跑 | `app.rs` |
| 自动补全 | 四类候选与交互 | `autocomplete.rs`、`app.rs` |
| 设备操作 | 重命名、Shizuku、Brevent、断开 | `app.rs`、`adb.rs` |
| 顶栏与对话框 | 版本、环境、右键菜单、About、退出 | `app.rs` |
| 资源管理器右键菜单 | 注册表读写与状态判断 | `shell_menu.rs` |
| 托盘 | 关闭改为隐藏、唤回、退出 | `tray.rs` |
| 在线更新 | 查 Release、下载校验、拉起安装包 | `update.rs` |
| 配置 | `settings.ini` 读写 | `store.rs`、`model.rs` |
| 工具查找 | adb / scrcpy 定位与进程调用约定 | `app.rs`、`adb.rs`、`scrcpy.rs` |

---

## 1. 启动、窗口与单实例

| 功能点 | 规则与实现要点 | 位置 |
| --- | --- | --- |
| 启动参数 | 只收「存在的文件」；双击启动自然是空列表 | `main::main` |
| 单实例 | 端口按构建分离：Debug `6765`、Release `6766`，刻意避开 Flutter 版的 `6665/6666`，两版可同开。抢不到端口就把文件路径逐行写给主实例，本进程直接退出 | `instance::claim`、`instance::port` |
| 端口被占 | 单实例能力失效时退化成「永远空的收件箱」，程序照常启动 | `instance::idle` |
| 窗口 | `1080×680`、最小 `900×600`、居中；图标取 `assets/icon.png` | `main::main`、`main::app_icon` |
| 主题初值 | 先读一次 `settings.ini`，窗口一打开就是用户选的主题，不闪白 | `main::main`、`store::load` |
| 原生标题栏 | 深色主题单独告诉 DWM（`DWMWA_USE_IMMERSIVE_DARK_MODE`，20 失败退 19）；按「标题 + 同 PID」找窗口，5 秒内每 100ms 重试 | `main::titlebar::{start,sync,find_window}` |
| 拉回前台 | `ShowWindow(SW_RESTORE=9)` + `SetForegroundWindow`，从右键菜单再打开文件时用 | `main::titlebar::bring_to_front` |
| 退出清理 | `cpui::run` 返回后调 `tray::stop()`，让托盘线程卸图标、退消息循环 | `main::main` |
| 标题唯一来源 | 窗口标题只在 `app::window_title` 定义，Debug 带后缀；`FindWindowW` 的两处都按它找，改标题必须一起改 | `app::window_title` |

## 2. 设备发现与列表

| 功能点 | 规则与实现要点 | 位置 |
| --- | --- | --- |
| 自动刷新 | 按 `devices.intervalSecs` 轮询，可由标题行 / 设置页「自动刷新」开关（`devices.autoRefresh`）关闭；关闭后只在点 `Devices` 右侧刷新按钮时显式刷新，会额外在输出区留一条 `adb devices -l` | `app::tick`、`app::refresh` |
| 轮询超时与重试 | `adb devices -l` 单次超时 6 秒，超时直接 kill 子进程并在失败文案里写明是哪条命令、等了多久；只对「server 没起来 / 起来了就死 / 握手读不到 OKAY」这类瞬时故障隔 300ms 重试一次，设备不在、参数错这类真失败原样返回，不循环重试（以前 adb server 卡死会永久停在刷新中） | `adb::Adb::run_timeout`、`adb::Adb::run_retry`、`adb::is_transient`、`adb::DEVICES_TIMEOUT` |
| 设备解析 | `adb devices -l` 按行解析，状态映射 `device` / `offline` / `unauthorized` / 其它。serial 里可能带空格（手机侧 mDNS 重名时 adb 给实例名加 ` (2)`，整串是 `adb-xxx-Pj0nX2 (2)._adb-tls-connect._tcp`）：先按 TAB 切，没有 TAB 就从右往左摘掉 `k:v` 属性、剩下的最后一个已知状态词才是 state，切不出已知状态再退回「首词 serial、次词 state」 | `adb::parse_devices`、`adb::split_device_row`、`model::DevState` |
| USB / 无线判定 | serial 里带 `:` 视为网络设备，行首图标分别是 USB / Wi-Fi | `app::device_row` |
| 属性补全 | 一台设备一次 `shell` 往返读 7 项：`ro.product.brand`、`ro.product.marketname`、`ro.product.model`、`ro.serialno`、`ro.boot.serialno`、`adb_tools_device_name`、`android_id` | `adb::Adb::enrich` |
| 显示名 | 优先级：手机端自定义名 > 品牌 · 市场名 / 型号 > product > serial | `model::Device::{display_name,real_name}` |
| 自定义名解码 | 手机端以 `b64:` 前缀存 base64，按 base64url 规则解码，兼容无填充 | `adb::decode_alias`、`adb::base64_decode` |
| 硬件身份 | 在线设备：`ro.serialno` > `ro.boot.serialno` > `android_id:<值>`；都没有时退化用 serial 比较。离线 mDNS 发现项不发 shell，从实例名 `adb-<id>[-随机后缀]` 提取 `adb-` 后第一段作为硬件 ID（先去 ` (2)` 重名序号），取不到则 None | `model::Device::{identity_key,is_same}`、`app::mdns_instance_id` |
| 双 transport 去重 | 同一台手机可能同时以 mDNS 名字和 `ip:port` 各占一条；认出硬件号相同后丢掉 mDNS 那条（`ip:port` 能重连、能进历史）。硬件号读不到就不猜 | `app::dedupe_mdns_transports` |
| mDNS 形式的 serial | `adb-xxxx._adb-tls-connect._tcp` 能直接当 `-s` 用，但不写进历史（每次重连都会变）；实例名带 ` (2)` 这类重名后缀时照样可用 | `adb::is_mdns_service_serial`、`adb::strip_dup_suffix` |
| 历史只收网络地址 | 只有 `ip:port` 形式的 serial 才写历史：USB 串号（`bb0c022c`、`d76a415d`）、`emulator-*` 与 mDNS 服务名一律不落盘。同一台手机插 USB 时也不去改已有历史条目（serial / wifi / last_seen 都不动），读配置时顺带丢掉老版本写进去的 USB 串号行；上屏时同机以 USB / mDNS 在线不隐藏（见下条「历史设备」） | `model::is_network_serial`、`app::visible_history`、`app::merge_history_into`、`store::parse` |
| mDNS 已连判定 | `Local（mDNS）` 里只列「还没连上」的服务：主机相同或 mDNS 实例名相同就隐藏。实例名比较前两边都去掉 ` (2)` 重名后缀，避免同一台手机（旧端口残留 + 新端口）多列一行 | `app::mdns_already_connected`、`adb::strip_dup_suffix` |
| mDNS 行副标题 | 第二行写「mDNS 自动发现 · <实例名>」，实例名原样取 `adb mdns services` 第一列（重名时带 ` (2)`），方便和 adb 输出对照、区分同名服务；实例名为空时只显示「mDNS 自动发现」 | `app::device_row` |
| 在线计数 | 顶栏「N 台在线」按 `connected && state == Device` 统计 | `app::header` |
| 行选中 | 只有在线的 `device` 行可选中；选中行给手型光标与底色，再点一次取消；点行内按钮不改变选中状态 | `app::device_row` |
| 排序分组 | 一块滚动区里依次是 `Devices(n)`、`Local（mDNS）(n)`、`Previously connected(n)`，设备少时历史紧跟其后，不被固定高度推下去 | `app::left_pane` |

## 3. 无线连接、配对与历史

| 功能点 | 规则与实现要点 | 位置 |
| --- | --- | --- |
| 直连 | 顶部两个输入框（地址、端口），回车或 `Connect` 走 `adb connect ip:port`；端口留空默认 5555 | `app::connect_from_input`、`app::target_address` |
| Save | 把手填的地址写进历史记录（只有地址，没有机型信息） | `app::save_current_input` |
| TCP/IP | 行内 `TCP/IP` 按钮对任何在线设备都可点，执行 `adb tcpip 5555` | `app::run_tcpip`、`adb::Adb::tcpip` |
| 关闭 TCP/IP | 设备行「更多」菜单里的「关闭 TCP/IP」，执行 `adb -s <serial> usb`：adbd 退回 USB 模式、`service.adb.tcp.port` 置 -1，5555 端口随之关闭。点了就跑不弹确认框；走 Wi-Fi 连着的设备会立刻掉线（adbd 重启、那条 transport 失效），插回 USB 才能继续用。成功弹右上角 toast「已关闭 TCP/IP，adbd 已退回 USB 模式」并立刻刷新列表，失败把输出首行写进 toast；命令框的 `usb` 简写和 `adb usb` 走同一个动作，重跑照样可用 | `app::run_usb`、`app::Msg::UsbDone`、`adb::Adb::usb` |
| 切 Wi-Fi | `Wi-Fi` 按钮，顺序固定：`tcpip 5555`（20 秒超时，失败直接把 stderr 首行报出来收工）→ 成功后取 IP 与端口 → `adb connect ip:port`（最多 8 次 × 700ms，`already connected` 也算成功）。IP 取法按设备类型分：无线设备的 serial 本身就是 `ip:port`，IP 直接取 host，不再走已被 tcpip 重启掉的那条 transport；mDNS 设备从扫描结果里查地址；只有 USB 设备才轮询 `ip addr show wlan0`（回退 `ip -f inet addr show`，最多 5 次 × 500ms）。端口读 `getprop service.adb.tcp.port`，读不到回落 5555。成功弹右上角 toast 并立刻刷新设备列表，失败提示卡在哪一步 | `app::switch_to_wifi`、`app::Msg::WifiDone`、`adb::{tcpip,tcpip_port,ip_address,connect_succeeded}` |
| 断开 | 红色断链按钮，`adb disconnect <serial>`；只对网络设备显示，历史 / mDNS 行不显示；掉线（offline）的无线设备仍保留，先断开再重连是常规操作 | `app::disconnect_device` |
| 历史设备 | 只记网络设备：连上过的 `ip:port` 落盘，USB 连接过的设备不进历史（USB 在线时也不会覆写已有条目）。列表里一行一个：`Connect` 重连、`↗` 把 IP 与端口填回顶部两个框（光标落 IP 末尾）、垃圾桶删除；标题下写明「历史记录只保存地址」。同一台手机以 USB 串号或 mDNS 服务名在线时这条地址仍列出，副标题标「已连接（USB）」/「已连接（无线）」，`Connect` 可切到无线；只有同机已有 `ip:port` 在线 transport 时才隐藏，避免与 Devices 重复 | `app::history_view`、`app::visible_history`、`app::history_link`、`app::merge_history_into`、`app::remove_history`、`model::split_host_port` |
| mDNS 扫描 | `adb mdns services` 自动扫：正常间隔可在「设置」对话框里改（默认 30 秒，范围 10–300 秒，落盘 `mdns.intervalSecs`），可由标题行 / 设置页「自动扫描」开关（`mdns.autoRefresh`）关闭；连续失败两次退到 5 分钟一次，成功即复位；右上角按钮手动重扫，不受退避与开关限制；扫描期间按钮置灰、标题右侧显示「扫描中…」 | `app::scan_mdns`、`app::scan_interval`、`app::MDNS_INTERVAL_OPTIONS`、`adb::Adb::mdns` |
| mDNS 刷新时间 | 标题右侧固定以「上次刷新时间」打头：成功 `14:05:32 · 发现 2 台`、失败 `14:05:32 · mDNS 不可用：…`、扫描中 `扫描中… · 上次 14:05:30`；旁边另挂当前间隔标签（如 `每 30 秒` / `每 1 分钟`）；时间在结果回包时记一次（成功失败都记），取本地时钟 `HH:MM:SS`（`kernel32!GetLocalTime`，不引时间库） | `app::mdns_refreshed_at`、`app::clock_hms`、`app::mdns_interval_label`、`app::left_pane` |
| mDNS 解析 | 先按 TAB 切三列；切不出来退空白切分并跳过 `(2)` 序号。带 `(2)` 后缀的行常常正是新端口，不能整行丢 | `adb::parse_mdns_line` |
| mDNS 过滤 | 已连上的设备不再占一行（按 host 或实例名比对），条数随之变 0，空态提示改成「发现的设备都已经连接」 | `app::mdns_view`、`app::mdns_already_connected` |
| mDNS 条目探活 | 每轮扫描结果落地后，对每条 `ip:port` 做一次 250ms 的 TCP 握手（`TcpStream::connect_timeout`，和探 5037 同一路子，不发 adb 协议、无副作用）；一台一个后台线程，回包带批次号，扫描换代后的慢回包直接丢。只认「探过且不通」为失效，没探完不标；自动扫描失败清空列表时连结论一起清 | `adb::port_reachable`、`app::Msg::MdnsProbe`、`app::mdns_alive`、`app::MDNS_PROBE_TIMEOUT` |
| mDNS 未响应标注 | 标注但不隐藏：副标题后缀 `· 端口未响应`（感叹号图标 + warning 色），行 tooltip 说明多半是旧地址、可刷新重扫或直接 Connect；标题旁计数写成 `发现 2 台 · 1 个未响应`；条目照旧可点 `Connect` / `↗` | `app::device_row`、`app::left_pane` |
| mDNS 失败态 | 手动刷新失败保留上次结果，自动扫描失败清空列表；成功时清掉诊断与失败计数 | `app::scan_mdns`、`app::left_pane` |
| mDNS 诊断 | 失败时后台顺带读 `adb server-status`（`mdns_backend` / `mdns_enabled`）与 `sc.exe query "Bonjour Service"`，归成 Bonjour 未装 / 已停用 / `ADB_MDNS=0` / Bonjour 后端过期 / 超时 / 其它，写成一句结论放在标题旁；只在失败路径查，成功不多花钱。归因看后端：`OPENSCREEN` / `LIBADBMDNS` 是编译进来的实现，Bonjour 停不停都不赖它；没有 `mdns_backend` 字段的老 adb 才按 Bonjour 判断 | `adb::{parse_server_status,classify_mdns_issue,bonjour_state}`、`adb::Adb::diagnose_mdns`、`app::Msg::Mdns` |
| 排查对话框 | 只读展示结论、后端、`mdns_enabled`、Bonjour 状态，加一串可复制、可选中、但**不代跑**的恢复命令；Bonjour 类硬故障时「重启 adb server」置灰（重启也没用） | `app::dialogs`（`mdns_help`）、`app::MDNS_HELP_COMMANDS` |
| 重启 adb server | 二次确认后 `kill-server` + `start-server`，清空失败计数并立刻重扫；会断开当前无线连接，重连即可 | `app::restart_adb_server`、`adb::Adb::restart_server`、`app::dialogs`（`mdns_restart`） |
| 扫码配对 | 点 `Pair` 生成一次性 `studio-xxxx` 服务名 + 密码，编成 `WIFI:T:ADB;S:…;P:…;;` 二维码；手机扫码后广播 `_adb-tls-pairing._tcp`，这边按名字从 mDNS 认领 → `adb pair` → 顺 `_adb-tls-connect._tcp` → `adb connect` → 自动关框。TLS / SPAKE2 握手全交给 adb | `app::start_qr_pairing`、`qr::{Ticket,bitmap}`、`adb::Adb::pair` |
| 扫码的坏环境 | mDNS 已是硬故障（Bonjour 停用 / 未安装 / `ADB_MDNS=0`）时，第一次失败就收工并把结论写进对话框，「改用配对码」提为主按钮；偶发超时给到第三次。轮询从 700ms 退到 2 秒，不再空转满 2 分钟 | `app::start_qr_pairing`、`app::qr_should_abort` |
| 二维码有效期 | 2 分钟，右下角倒计时（`m:ss`），最后 20 秒变红；过期后二维码收起、提示「重新生成」；对话框不自动关，方便换一张 | `app::tick`、`app::QR_TTL`、`app::dialogs` |
| 二维码渲染 | 按最终像素尺寸直接生成位图（每模块 `module` 像素 + 4 模块静区），不让 cpui 再缩放，边缘是硬黑白方块 | `qr::bitmap` |
| 取消配对 | `Cancel` 立即停掉后台线程；对话框被 Esc 等关掉时，会话超过 1 秒就自动停（避开刚打开的那一帧），不会偷偷继续配；成功结果先留在框里再自动收起并弹 toast | `app::stop_qr_worker`、`app::cancel_qr`、`app::tick` |
| 配对码 | `改用配对码` 或 Android 11 以下走 `pair` 对话框：`IP:端口` + 6 位码，`adb pair` 超时 30 秒。这条路不走 mDNS，Bonjour 停用、mDNS 卡死时照常可用；从扫码框切过来时地址框空着就自动填上面那台 | `app::pair_now`、`adb::Adb::pair`、`app::dialogs`（`pair`） |
| 弹窗淡出 | 二维码 / 完整输出对话框关闭后内容再留几帧，否则淡出动画里会闪一个空框 | `app::QrView`、`app::output_dialog` |

## 4. 文件与 APK

| 功能点 | 规则与实现要点 | 位置 |
| --- | --- | --- |
| 加入列表 | 拖文件进窗口、`Add Files`、`Pick APK` 三种入口；也接启动参数与其他实例转来的路径 | `app::add_files`、`app::accept_external` |
| Pick APK | 只挑 `.apk`，选完直接安装 | `app::install_after_pick`、`app::ui` |
| 列表展示 | 每行文件名一行、完整路径一行（等宽字体，超宽截断靠 tooltip），右侧单条移除 | `app::selected_panel` |
| 空态 | 只有中间提示块可点（打开文件选择框），四周留白只接拖放，免得想拖文件时误点 | `app::selected_panel` |
| 设备门控 | 未选设备时 `Pick APK` / `Push` / `Install` 留在原位置灰，不整排消失；`Add Files` 始终可用 | `app::selected_panel` |
| 安装 | `adb -s <serial> install -r <apk>`，超时 300 秒 | `adb::Adb::install`、`app::install_files` |
| 推送 | `adb -s <serial> push --sync <file> /sdcard/ADBTools/`，超时 300 秒 | `adb::Adb::push`、`app::push_files` |
| 重复文件 | 同一路径再次送入时按原版习惯提示「已存在」，不重复入列 | `app::accept_external` |

## 5. scrcpy 投屏

| 功能点 | 规则与实现要点 | 位置 |
| --- | --- | --- |
| 码率 | 8 档：1 / 2 / 4 / 8 / 16 / 32 / 64 / 128 Mbps，默认 8 | `model::ScrcpyOptions::BITRATES` |
| 三个开关 | `Turn screen off`、`Show touches`、`Stay awake`，默认全开；改任一项即落盘 | `app::right_pane`、`store::save` |
| 键盘模式 | `Keyboard` 下拉四档：`SDK (default)`、`UHID`、`AOA`、`Disabled`，对应 scrcpy v5.0.1 的 `--keyboard=<mode>`；默认 `sdk` 不传参，其余三档才写旗标；与码率同处一张卡片平铺，改任一项即落盘 `scrcpy.keyboard`，旧配置缺这行时按 `sdk` 读 | `model::KeyboardMode`、`app::right_pane`、`store::save` |
| 参数拼装 | `-s <serial>`、`-S`、`--show-touches`、`--stay-awake`、`--keyboard=<mode>`（非 sdk 时）、`-b <n>M` | `scrcpy::args` |
| 命令框追加参数 | 用户写的 `scrcpy --record a.mp4` 去掉首个 `scrcpy` 后追加 | `scrcpy::extra_args` |
| 进程启动 | 用 `CREATE_NO_WINDOW`（`0x0800_0000`），输出 piped 回填输出区。**不能换 `DETACHED_PROCESS`**：scrcpy 自己起 adb 时继承父进程控制台，父进程没控制台就会给每个 adb 新分配一个，一次投屏冒出几个黑框 | `scrcpy::spawn` |
| 默认参数 | 行内 `Scrcpy` 按钮与命令框的 `scrcpy` 都走同一套选项 | `app::launch_scrcpy` |
| 投屏用的 adb | 启动前把本应用当前解析到的 adb 设进子进程的 `ADB` 环境变量，scrcpy 只认这个变量（Windows 上不看 exe 同目录），投屏和命令行才是同一个客户端；解析结果只是裸名字 `adb` 时不设，免得覆盖用户自己的 `ADB` | `scrcpy::spawn`、`scrcpy::adb_env`、`app::launch_scrcpy` |
| 带空格的 serial | serial 原样交给 `-s`，包括 mDNS 重名时带空格的 `adb-…… (2)._adb-tls-connect._tcp`：scrcpy 4.0 起（随包是 v5.0.1）自己就能解析带空格的 serial，不用先换 `ip:port` | `app::launch_scrcpy` |
| 硬件解码 | 随包 v5.0.1 默认 `--hwdec=auto`，个别显卡驱动上画面异常时在命令框追加 `scrcpy --hwdec=disabled` 退回软解（不改代码） | `scrcpy::extra_args` |
| 随包文件 | `scrcpy.exe`、`scrcpy-server`、`SDL3.dll`、`avcodec-63` / `avformat-63` / `avutil-61` / `swresample-7`、`libusb-1.0.dll`、`scrcpy.png`、`disconnected.png`、`LICENSE.txt`；不随包 `adb.exe`（adb 由 `tools/platform-tools` 提供，走 `ADB` 环境变量） | `tools/scrcpy/` |

## 6. 命令控制台

| 功能点 | 规则与实现要点 | 位置 |
| --- | --- | --- |
| 命令解析 | `adb …` 补 `-s`；`adb usb` 与 `usb` 归到「关闭 TCP/IP」专属动作；`shell …` → `adb -s <serial> shell <整段>`（整段原样交给手机 shell，管道与引号都能用）；`scrcpy …` → 投屏；`install <path>`、`push <path>`、`shizuku`、`brevent`、`tcpip` 各有专属动作；其余按 `adb -s <serial> shell <原文>` | `app::resolve_command`、`model::CmdAction` |
| 预览行 | 输入框下方实时显示这条命令最终会怎么跑 | `app::preview_text` |
| 执行门控 | 必须先选设备才能 `Execute`（未选时按钮置灰）；空命令给 toast | `app::execute_command` |
| 超时 | `install` / `push` 300 秒，其余 120 秒 | `app::execute_command` |
| Clear 两处 | 输入框上方 `Clear` 只清输入；输出标题右侧 `Clear` 清输出列表 | `app::right_pane` |
| 输出区 | 正序（最早在上、最新在下）、状态符号 `›` / `✓` / `✗`、任务之间 28px、长命令与输出按面板宽度折行不横向截断、输出底部留 20px | `app::task_view`、`app::right_pane` |
| 跟随滚动 | 新命令一入列就跟到底（`push_task_with` 置标记，渲染完滚动区当帧滚到最新，翻在上面看旧结果也拉下来）；单条输出变长仍按 `stick_to_end`：停在底部才跟随，翻上去不打扰 | `app::push_task_with`、`app::output_follow`、`app::right_pane` |
| 跳顶 / 跳底 | 标题行两个图标按钮，分别滚到最早 / 最新一条 | `app::right_pane`、`app::OutputJump` |
| 单条四个操作 | 复制命令、查看完整输出（可选中全文的弹窗）、填入输入框（光标落末尾）、重跑 | `app::task_view` |
| 重跑语义 | 存的是解析好的动作 + 设备 + 原文 + 原超时，不再二次解析字符串（否则 `scrcpy -s x` 会多叠一层 `-s`、`push` 会掉进普通 adb 分支） | `model::Rerun`、`app::run_action` |
| 重跑门控 | 命令还在跑、或任务不是从命令框来的，两个按钮置灰并说明原因 | `app::task_view` |
| 高危确认 | `install` / `push` / `uninstall` / `pm clear` / 单独的 `rm` 重跑前弹确认框；`rm` 按参数边界判断，`/sdcard/rm-test` 不算 | `app::is_dangerous`、`app::dialogs` |
| 掉线拒绝 | 重跑前确认设备还在线，否则直接提示先连上 | `app::rerun_task` |
| 常用命令 | `Examples` 弹层 20 条（`assets/command_examples.json`，编译期 `include_str!`）：点命令直接执行、点行尾「填入」放进输入框；需要设备的条目在未选设备时置灰 | `app::examples_popup`、`app::run_example`、`app::command_examples` |
| 手机快捷操作 | Examples 右侧 `Actions` 弹层 12 条（`assets/phone_actions.json`，与常用命令分开存放）：唤醒/熄灭屏幕、电源键、返回、主屏幕、最近任务、音量±、播放/暂停、静音、屏幕常亮（USB）/取消常亮。按钮显示中文名、tooltip 给完整命令；点名称直接在选中设备执行（复用 `run_example_on`，一律补 `-s`），「填入」放命令原文进输入框；未选设备时置灰 | `app::actions_popup`、`app::phone_actions`、`app::json_line_string` |
| 示例规则 | 去掉开头 `adb`；`shell` 后的整段作为一个参数；只有需要设备的命令才补 `-s` | `app::example_args` |
| JSON 反转义 | 示例里的 `sed -E 's/…/\\1/'` 要解成单个反斜杠，和 `jsonDecode` 一致 | `app::json_unescape` |

## 7. 命令自动补全

| 功能点 | 规则与实现要点 | 位置 |
| --- | --- | --- |
| 数据集 | `assets/ashell_autocomplete_data.json`：202 条 shell 命令、20 条 adb 子命令、59 个权限；编译期 `include_str!`，用文件内最小 JSON 解析器读 | `autocomplete::data` |
| 四类候选 | 命令（带英文说明）、已安装包名、`android.permission.*`、`adb` 子命令 | `autocomplete::Kind` |
| 上下文判定 | 以 `adb` 开头先按 adb 子命令补；`adb shell …` / `adb exec-out …` 之后回到普通 shell 判定，包名与权限补全依然有效 | `autocomplete::detect`、`autocomplete::adb_context` |
| 过滤规则 | 命令用 contains（敲 `list` 也能找到 `pm list packages`），其余用 startsWith；前缀命中的排前面，其余保持数据集原顺序 | `autocomplete::filter` |
| 包名来源 | 选中设备后拉一次 `pm list packages`（20 秒超时），按 serial 缓存，不重复拉 | `app::load_packages`、`adb::Adb::packages` |
| 交互 | `↑` / `↓` 选、`Tab` / `Enter` 填入（光标留末尾）、鼠标点选、`Esc` 收起；面板最多露 5 行、可滚动，命令候选两行式（命令 + 说明），包名/权限一行 | `app::right_pane`、`app::hint_list` |
| 收起规则 | 失焦超过 150ms 才收起，避免点候选那一下被吞；按 Esc 或刚接受候选后，同一份输入不再弹 | `app::hints`、`app::blur_since` |
| 空输入 | 空输入 / 只有空格时不给命令建议，避免一上手糊一屏 | `autocomplete::suggest` |

## 8. 设备操作

| 功能点 | 规则与实现要点 | 位置 |
| --- | --- | --- |
| 重命名 | 写在手机 `settings` 的 `global adb_tools_device_name`，换电脑也能读回；内容 base64 编码避开空格与中文；本地 `settings.ini` 再缓存一份 alias | `app::rename_device`、`adb::Adb::set_alias`、`model::Config::set_alias` |
| 启动 Shizuku | 先 `dumpsys package` 看是否安装；`versionCode < 1086` 走 `start.sh`，否则按 `legacyNativeLibraryDir` + `primaryCpuAbi` 执行 `libshizuku.so` | `adb::Adb::start_shizuku` |
| 启动 Brevent | `sh /data/data/me.piebridge.brevent/brevent.sh` | `adb::Adb::start_brevent` |
| 更多菜单 | 设备行 `+` 弹出「重命名设备 / 启动 Shizuku / 启动 Brevent / 关闭 TCP/IP」 | `app::device_row` |
| 行内顺序 | 无线设置（`TCP/IP`、`Wi-Fi`）→ `Scrcpy` → 断开 → 更多，和 Flutter 版一致 | `app::device_row` |
| 设备行右键菜单 | 已连接设备行右键弹出常用命令（`assets/command_examples.json`）：需要设备的命令以这台行设备为目标，不依赖全局选中；不需要设备的全局命令照常列出。每条一条菜单项「执行」、右侧「填入」按钮把命令放进输入框并选中这台设备。菜单最上面是 `复制` 二级菜单（见下一行），接着是 `手机快捷操作` 二级菜单（`assets/phone_actions.json` 的 12 条，中文名 + tooltip 完整命令）：悬停或点击展开，点条目直接以这台设备执行，纯菜单项被选中后整条菜单链自动收起；分隔线下面才是常用命令列表 | `app::device_row`、`app::run_example_on`、`app::run_phone_action`、`app::command_examples`、`app::phone_actions` |
| 右键菜单复制 | 右键菜单第一项 `复制` 二级菜单，把设备文本一键写进系统剪贴板（`ui.copy_text`）并 toast「已复制…」。条目按设备形态生成，取不到值的直接不出现：「设备名」= `display_name()`（自定义别名 > 品牌 · 型号 > serial）总是有；「ip:port」（`split_host_port` 认得的网络地址）和「序列号」（USB 串号、`emulator-5554` 这类）二选一，同一个 `serial` 不重复出两遍；「设备 ID」= `hardware_id`（`ro.serialno` / `boot.serialno` / `android_id`），为空不出；「设备型号」= `real_name()`，只在这台设备有自定义别名时才出（否则和设备名完全重复）。条目短名 + tooltip 打全值，和 `手机快捷操作` 一致；全是纯菜单项，`chosen` 冒泡、点完整条菜单自动收起 | `app::device_row`、`app::copy_entries`、`app::CopyEntry` |
| 右键菜单关闭限制（cpui 0.2.1） | **已知限制，暂不改动**：右键 `context_menu` 里「命令 + 填入」两按钮的行点完不会自动收起。框架只在「可点击的纯菜单项」被选中时置 `chosen` 并清掉菜单；行内普通 `button`（如「填入」）不置 `chosen`，`ui.close_popover()` 也只清顶部弹层、不碰右键菜单的状态（`menus` 表），且 cpui 对外没有关闭右键菜单的公开方法，`chosen` 结果在 `children` 回调里拿不到。`disabled` 的空菜单项不会被点击、也无法替代码触发关闭；要在不碰依赖源码的前提下自动关闭，只能把动作挂在纯菜单项上（执行 / 填入各拆一条），两种动作并存则需把 cpui 转本地路径依赖补关闭方法。当前保留一行两按钮布局，点击后菜单需手动再点空白处关闭；`手机快捷操作` 二级菜单里全是纯菜单项，`chosen` 会冒泡到链上，能正常自动收起 | `cpui::ui::popup`（`ContextMenu`）、`cpui::ui::menu`（`MenuOutcome`/`menu_row`、`Submenu`） |

## 9. 顶栏与对话框

| 功能点 | 规则与实现要点 | 位置 |
| --- | --- | --- |
| 顶栏左侧 | 图标 + `ADB Tools` + `v<版本>`；Debug 构建多一个橙边 `Debug` 徽标；再往右是「N 台在线」 | `app::header` |
| 顶栏右侧布局 | 三块，两块之间一条 1×14 的竖线：`↑ vX` 更新徽标（有更新才出现）┆ `环境`、`右键菜单`（组内贴紧）┆ `设置`、`About`、退出。五个入口统一 `ghost` 小按钮，高 24、内边距 10，只有更新徽标带描边（它是行动号召） | `app::header`、`app::header_divider` |
| 更新徽标 | 有新版本 `↑ vX`、安装包已就绪同样出徽标，点了打开 About | `app::update_badge` |
| 环境按钮 | 状态直接写在这条按钮上：都正常是 `环境`（终端图标，跟其它入口同色）；缺 scrcpy 变黄并改写成 `scrcpy 未找到`，缺 adb 变红并改写成 `找不到 adb`（硬故障优先）。adb / scrcpy 路径和版本只在 tooltip 与环境对话框里，顶栏不再单独出行内红黄字，行宽不会左右跳 | `app::env_chip` |
| 告警着色方式 | ghost 按钮的文字色取 `theme.foreground`，故障态用 `ui.with_theme` 只在这个控件的作用域里替换 `foreground`，图标和文案一起变色，不额外挂状态点 | `app::env_chip` |
| adb 环境检测 | 打开对话框就自动在后台探一遍：当前使用的 adb 路径 + 版本（`1.0.41 · 37.0.3`）、正在运行的 server 版本/端点/`server-status` 里报的 exe 路径、`USB 后端 · mDNS 后端 · mdns_enabled`；候选来源按「当前使用 → 运行中的 server → 随包 → 手动指定 → PATH → `ANDROID_HOME` → `ANDROID_SDK_ROOT`」去重合并，来源标签写在第二行。server 自己的那条 exe 也是候选（标「运行中的 server」），它不在 PATH / 随包里时也能在列表里看到并切过去；文件已删的不塞进列表，只在上面那行「server 程序 …」里留着 | `adb::probe_env`、`adb::candidates`、`app::detect_adb_env` |
| 检测不拉起 server | 先用 `TcpStream::connect_timeout` 探 `127.0.0.1:5037`（`ADB_SERVER_SOCKET` / `ANDROID_ADB_SERVER_PORT` 优先），端口不通直接判「未运行」；通了才跑 `adb server-status`。server 先探、候选后跑（`server-status` 的 exe 要进候选），候选只跑 `adb version`，不碰 server，否则不同版本的客户端会把 server 杀掉重启。34 及更老的 server 不回 `executable_absolute_path`，用 `netstat -ano` 找到监听该端口的 PID、再 `powershell (Get-Process -Id N).Path` 反查 exe，失败就安静放弃 | `adb::probe_server`、`adb::server_target_from`、`adb::{server_exe_from_port,parse_listener_pid,run_capture}` |
| 切换 adb | 候选列表单选，点了就写 `settings.ini` 的 `tool.adb`、重建 `Adb`、toast 提示、重新检测并刷新设备；「自动」= 清空 `tool.adb` 回到原查找顺序。版本对不上时提示下一条命令会重启 server（无线连接要重连）。探测失败的候选（不是 adb / 没权限）置灰不可选 | `app::use_adb`、`app::dialogs`（`env`） |
| 环境对话框 | 其余：scrcpy 路径可选中复制；四处路径（当前 adb、server 程序、候选 adb 每行、scrcpy）右侧各有一个文件夹图标按钮（ghost 小按钮 + tooltip「在文件夹中打开」），点了走 `update::reveal` 在资源管理器里选中该文件，只对存在的文件出按钮（裸名字 `adb`、已删除的 server exe 不出），点按钮不切单选项、不关框；候选滚动区右侧留 14px 给悬停时加宽的滚动条，免得按钮被盖住点不到；`Close` / `重新检测`（重解析工具 + 重探测，不关框） | `app::dialogs`（`env`）、`update::reveal` |
| 设置对话框 | 顶栏齿轮「设置」入口，独立对话框，三节：① mDNS 扫描间隔下拉（10 秒 ~ 5 分钟）+「自动扫描」开关（`mdns.autoRefresh`），选择后写 `settings.ini` 并立即把下一次自动扫描按当前失败状态重排；提示「连败两次临时退避 5 分钟、手动刷新不受限」。② 在线设备刷新间隔下拉（5 秒 ~ 5 分钟）+「自动刷新」开关（`devices.autoRefresh`）。③ `关闭窗口` 一节：`点关闭按钮时隐藏到托盘` 开关（写 `window.closeToTray`，改了立刻生效），下面一行说明托盘左键唤回 / 右键退出 | `app::dialogs`（`settings`）、`app::MDNS_INTERVAL_OPTIONS` |
| 右键菜单入口 | 图标随状态：已注册 = 勾，未注册 = 加号（中性色，没装不算故障）；点开管理对话框 | `app::shell_menu_chip` |
| About | 版本 + 构建类型 + 运行形态（`setup 安装版` / `便携版`）、单实例端口与当前 exe 路径（排查「文件进了哪个进程」）、更新区、功能列表 | `app::dialogs`（`about`）、`edition::current` |
| 主题切换 | 右栏 `Scrcpy Options` 标题行的 `System / Light / Dark` 分段控件，改了立刻落盘，原生标题栏跟着变 | `app::right_pane`、`app::apply_theme`、`main::titlebar::sync` |
| 退出确认 | 顶栏最右只留电源图标（tooltip 写明「关闭窗口只是收进托盘」），点了弹确认框，说明「正在运行的 scrcpy 窗口会一起关闭」；托盘菜单里的「退出」同样走这个确认框 | `app::header`、`app::dialogs`（`exit`） |
| toast | 普通提示绿色、错误红色，统一走 `notice` | `app::notice`、`app::ui` |

## 10. 资源管理器右键菜单

| 功能点 | 规则与实现要点 | 位置 |
| --- | --- | --- |
| 注册位置 | `HKEY_CURRENT_USER\Software\Classes\*\shell\<key>`，对所有文件类型生效，写 HKCU 不需要管理员 | `shell_menu::Menu::reg_path` |
| 双版本隔离 | Debug 用 `ADBToolsRust_Debug`、文案「使用 ADBTools (Rust Debug) 打开」；Release 用 `ADBToolsRust`、文案「使用 ADBTools (Rust) 打开」。前缀 `ADBToolsRust` 与 Flutter 版（`ADBTools` / `ADBTools_Debug`）彻底分开 | `shell_menu::current` |
| 菜单项结构 | 默认值 = 显示文案；`Icon` 是菜单项下的**命名值** `REG_SZ`（`"<exe>",0`），不是子键——Win11 的 Explorer 不再回退读子键；`command` 默认值 `"<exe>" "%1"` | `shell_menu::install` |
| 旧写法清理 | 装的时候顺手删掉同名 `Icon` 子键，避免值与子键共存导致图标行为不确定 | `shell_menu::install` |
| 状态判断 | 读 `command` 得到已注册 exe，读默认值得到实际菜单文案；只有文案也算已装 | `shell_menu::status` |
| 失效检测 | 已注册 exe 与当前 exe 不区分大小写比较，不一致提示「更新」并显示旧路径 | `shell_menu::State::stale` |
| 文案漂移 | 对话框展示注册表里的真值；与当前 build 的文案不一致时提示点「更新」刷新 | `app::dialogs`（`shell_menu`） |
| 安装 / 移除 | `reg.exe add / delete`，失败时带上出错的子键和 reg 原话；结果弹 toast | `shell_menu::{install,uninstall}` |
| 子进程无黑框 | `reg.exe` 一律 `CREATE_NO_WINDOW` | `shell_menu::run_reg` |
| 中文路径 | `reg.exe` 按控制台代码页输出（中文系统 GBK），用 `MultiByteToWideChar(CP_ACP)` 转 UTF-16 再比较，否则路径比较不准 | `shell_menu::decode` |

## 11. 托盘

| 功能点 | 规则与实现要点 | 位置 |
| --- | --- | --- |
| 实现方式 | cpui 没有托盘 API：常驻线程 + 不可见消息窗口 + `Shell_NotifyIconW`，裸 `#[link]` 声明 Win32，不引 `windows` crate | `tray::imp` |
| 关闭按钮 | `window.closeToTray=1` 时拦下关闭、把窗口藏到托盘；返回 `false` 后不一定还有下一帧，自己 `wake` 一下让 `update` 去 `hide_window` | `app::close_requested`、`app::update` |
| 左键唤回 | 恢复窗口并强制刷新一次设备与 mDNS（藏起来期间没有帧，列表停在老状态） | `app::update`（`tray::Event::Open`） |
| 右键菜单 | 「打开主窗口 / 退出」；真要退出走这里或顶栏最右的电源图标按钮 | `tray::imp`、`app::update` |
| 跨平台 | 非 Windows 整体空实现，调用点不用改 | `tray`（`#[cfg(not(windows))]`） |
| 线程收尾 | 窗口结束后 `tray::stop()` 卸图标、退消息循环 | `tray::stop`、`main::main` |

## 12. 在线更新

| 功能点 | 规则与实现要点 | 位置 |
| --- | --- | --- |
| 查询 | `api.github.com/repos/buyili/adbtools-rust/releases/latest`，只取正式版（草稿、预发布不会出现在 `/latest`）；必须带 `User-Agent`，否则 403 | `update::check` |
| 版本比较 | 只比三段数字；`1.0.3-beta` 与 `1.0.3` 视为同一版 | `update::is_newer` |
| 说明清洗 | Release 说明去掉代码围栏、表格分隔行、链接只留文字、表格行压成 `·` 分隔、去反引号、连续空行合一 | `update::plain_notes` |
| HTTP | 不引 HTTP 库，走系统自带 `curl.exe`（优先 `%SystemRoot%\System32\curl.exe`，没有才用 `PATH` 里的）；子进程 `CREATE_NO_WINDOW` | `update::{curl_exe,run,hide_console}` |
| 下载 | 落到 `%TEMP%\adbtools-rust-update\`，每 250ms 回传已下载字节数画进度条；可取消（掐 curl、删半截文件）；会话号递增，旧线程回包一律丢弃 | `update::download`、`app::start_update_download`、`app::cancel_update_download` |
| 校验 | `certutil -hashfile` 取 SHA256（按「哪一行是 64 位十六进制」识别，不依赖本地化提示），与 Release 资产自带的 `digest` 比对，通过才给「退出并安装」 | `update::sha256_of` |
| 拉起安装 | `ShellExecuteW(..., "runas")` 弹 UAC：setup.exe 带 `requireAdministrator`，普通权限 `CreateProcess` 会拿到 740；用户点「否」返回错误、留在界面；成功才退出本进程（安装包要替换 exe）。自动更新传 `/S /RESTART`，手动「退出并安装」不带参数走安装向导 | `update::launch_installer`、`update::SILENT_INSTALL_ARGS`、`app::install_update` |
| 构建形态识别 | 读注册表安装目录（`HKLM\Software\adbtools-rust\InstallDir` → 卸载项 `InstallLocation` → `DisplayIcon` → `UninstallString`，固定 64 位视图）后与当前 exe 精确比对：必须正好是 `<安装目录>\bin\adbtools-rust.exe` 才算 `setup 安装版`（先 canonicalize，失败再归一化字符串忽略大小写比较）；读不到或对不上（含同机并存时跑的便携版）一律 `便携版`。进程内只算一次，不在 About 每帧起 `reg.exe` | `edition::{current,classify}`、`shell_menu::query_value` |
| 自动下载安装 | 仅 `setup 安装版` 生效：`update.autoInstall` 默认开（About 可关）；检查到新版满足「有 setup 资产 + 本轮没为这个版本试过」就自动进入下载，校验通过后不等用户点，直接静默安装并退出本进程；`/RESTART` 装完由安装器以普通权限经 `explorer.exe` 重新拉起新版。UAC 被拒或下载失败：toast 报错、退回可手动重试的状态，本轮不再自动重试。便携版不显示勾选项，仍手动下载 setup 包更新 | `app::begin_auto_update`、`app::install_update`、`edition::should_auto_install`、`packaging/windows/installer.nsi`（`.onInstSuccess`） |
| 资产筛选 | 只认文件名以 `-setup.exe` 结尾的资产（zip、`.sha256`、msi 都跳过）；绿色版 zip 不能自我覆盖，没有 setup.exe 时只给「Release 页面」 | `update::Release::setup`、`update::check` |
| 自动检查 | 启动查一次，一天最多一次（`update.autoCheck=0` 关掉）；`update.lastCheck` 记时间；自动检查失败静默，手动检查失败才弹 toast | `app::tick`、`app::check_update` |
| About 更新区 | 状态机：未查 / 检查中 / 已最新 / 有新版本（说明 + Release 页面 + 下载）/ 下载中（进度 + 取消；自动更新时文案不同）/ 已就绪（打开文件夹 + 退出并安装）/ 失败（重试）；底部「启动时自动检查更新」「自动下载并安装更新（仅 setup 安装版）」 | `app::UpdateState`、`app::dialogs`（`about`） |

## 13. 配置

| 功能点 | 规则与实现要点 | 位置 |
| --- | --- | --- |
| 文件 | `%APPDATA%\adbtools-rust\settings.ini`，首次运行自动生成；纯文本可直接改 | `store::config_path` |
| 键 | `theme`、`scrcpy.bitrate`、`scrcpy.turnScreenOff`、`scrcpy.showTouches`、`scrcpy.stayAwake`、`scrcpy.keyboard`、`window.closeToTray`、`mdns.intervalSecs`、`update.autoCheck`、`update.autoInstall`、`update.lastCheck`、`tool.adb`、`tool.scrcpy`、`alias=`、`device=` | `store::serialize`、`store::parse` |
| 转义 | `%` → `%25`、`\t` → `%09`、`\n` → `%0A`、`\r` → `%0D` | `store::{escape,unescape}` |
| 原子写 | 先写 `.tmp` 再 `rename`，写崩不留坏配置 | `store::save` |
| 历史记录 | `device=` 后 8 个 TAB 分隔字段：serial、硬件号、product、model、device、brand、marketname、last_seen；字段不足 8 个、serial 为空、或者 serial 不是 `ip:port`（USB 串号 / mDNS 服务名）就丢弃；丢掉过条目时 `store::load` 顺手把干净内容写回文件 | `store::parse`、`store::load`、`model::is_network_serial` |
| 取值范围 | 读盘时码率钳到 1–512；读取失败一律回落到默认配置 | `store::parse`、`store::load` |
| 默认值 | 主题 System、码率 8 Mbps、三个投屏开关全开、关闭到托盘开、自动检查更新开、自动下载安装更新开（缺省行按开读） | `model::Config::default` |

## 14. 工具查找与进程调用约定

| 功能点 | 规则与实现要点 | 位置 |
| --- | --- | --- |
| 查找顺序 | 配置里的显式路径 → 程序所在目录 → 编译时工程目录 → 当前工作目录 → `PATH` | `app::resolve_tool` |
| 两种布局 | 每个根目录先试 `<root>\tools\<subdir>\<exe>`（绿色版、修过 `SetOutPath` 的 setup.exe），试不到再试 `<root>\<subdir>\<exe>`（1.0.3 及以前的安装包把 `tools\` 铺平在 `bin\` 下） | `app::resolve_tool` |
| PATH 扫描 | 只有一份实现 `adb::find_in_path`：环境检测要列全部同名文件，`app::which` 取第一个 | `adb::find_in_path`、`app::which` |
| 版本解析 | `Android Debug Bridge version 1.0.41` + `Version 37.0.3-16887417`（34+）或 `Revision …`（老版），`Installed as` 一并留着；界面标签 `1.0.41 · 37.0.3` | `adb::parse_version`、`adb::AdbVersion` |
| server-status 解析 | 值带引号、路径里的反斜杠被转义（`D:\\Program Files\\…`），解析时一起还原；35 起 `version` 是构建号（`35.0.2`），更老的是协议号（`1.0.41`），比较版本时两种都算 | `adb::parse_server_status`、`adb::unescape_status_value` |
| 无黑框 | adb / reg / curl 全部 `CREATE_NO_WINDOW`；scrcpy 用 `CREATE_NO_WINDOW`（见第 5 节） | `adb::Adb::run`、`shell_menu::run_reg`、`update::hide_console`、`scrcpy::spawn` |
| 大输出 | 带超时的运行必须边跑边读 stdout/stderr：Windows 匿名管道只有 64 KB，子进程写满会阻塞、永不退出（`dumpsys activity top` 就有 80 KB） | `adb::Adb::run_timeout`、`app::spawn_reader` |
| 失败判定 | 只认退出码，外加「正文以 `error:` 开头」的明确行；不再扫 `cannot` / `Exception` 这类关键字，否则 `dumpsys` / `logcat` 的正常输出会被判成失败 | `adb::Out::failed` |
| 输出合并 | stdout + stderr 合成一段给人看的文本 | `adb::Out::text` |

## 15. 界面与资源

| 功能点 | 规则与实现要点 | 位置 |
| --- | --- | --- |
| 两栏宽度 | 按可用宽度加权：右栏 40%，左栏吃剩余；左栏不低于 320，右栏不低于 340；用 `min().max()` 而非 `clamp()`，防止极端窗口下上下界颠倒 panic。全屏时两栏等比放大 | `app::ui`、`app::RIGHT_WEIGHT` / `LEFT_MIN` / `RIGHT_MIN` |
| 主题 | `System` / `Light` / `Dark`，只切换外观，不改布局 | `model::ThemeMode`、`app::apply_theme` |
| 图标 | 橙色 Rust 齿轮 + 镂空 Android 机器人头，透明底：`icon.png`（窗口图标）、`icon-white.png`（深底备用）、`app.ico`（16–256 七尺寸，`build.rs` 嵌进 exe） | `assets/`、`main::app_icon`、`build.rs` |
| 图标生成 | `scripts/make-icon.ps1`：按**色度**（`max-min` 通道差）判图形、中性深灰底板整片转透明、裁透明边留 4% 留白、单色填充、打 ICO。用色度而不是亮度，避免抗锯齿的底板边被误留一圈 | `scripts/make-icon.ps1` |
| 依赖面 | 运行期只有 `cpui` 与 `qrcode`（关掉 image / svg 后端）；`winresource` 只在构建期 | `Cargo.toml` |

## 16. 自测覆盖

`cargo test` 共 123 条（其中 2 条需要外界的用例带 `#[ignore]`：联网查更新、真机 adb 环境探测），按模块：

| 文件 | 条数 | 覆盖点 |
| --- | --- | --- |
| `adb.rs` | 56 | 失败判定（退出码、`error:` 前缀、正文里的 error 不算）、瞬时失败重试与超时、mDNS 行 TAB / 空白 / `(2)` 后缀解析、mDNS 条目 TCP 探活（本地监听端口算通、端口 1 与不可解析地址算不通）、`server-status` 字段解析（37.x 两字段、35 的构建号 + 转义路径 + exe 路径、带引号的值、老版本缺字段、`mdns_enabled: false`）、mDNS 失败归类（Bonjour 停/未装、`ADB_MDNS=0`、BONJOUR 后端过期、OPENSCREEN 不赖 Bonjour、超时、原文兜底）、`adb version` 三种写法、候选去重与来源合并、运行中 server 的 exe 进候选（排位、与随包合并不重复、没有 server 时不多出空行）、`netstat -ano` 取监听 PID（只认 LISTENING / 不串端口）、PATH 多 adb、server 端点环境变量、切 Wi-Fi 的解析（`ip addr` 里取 IPv4 并跳过 `inet6` 与回环、`getprop service.adb.tcp.port` 读端口含空值/报错/超范围、`adb connect` 输出判定把 `already connected` 算成功而 `failed/cannot/unable` 算失败）；另有 1 条 `#[ignore]` 的真机探测（顺带断言 server 的 exe 在候选里且带「运行中的 server」标签） |
| `app.rs` | 15 | `ip:port` 拆分只认真实地址、示例与 JSON 对齐、快捷操作与 JSON 对齐（中文名 + shell 命令）、快捷操作 keyevent 整段补 `-s`、JSON 反转义保留 sed 反斜杠、示例参数规则、双 transport 去重、单 transport 保留、无硬件号时同型号不合并、已连手机的 mDNS 行隐藏、扫描退避间隔、扫码提前放弃判定 |
| `autocomplete.rs` | 4 | 数据集完整读取、待补类型判定、建议与填入、空输入无建议 |
| `qr.rs` | 3 | 二维码 payload 格式、两次 ticket 不同、位图为方形且有暗像素 |
| `update.rs` | 6 | Release 字段解析、版本比较、JSON 嵌套与转义、说明清洗成纯文本、体积格式化，另 1 条联网用例带 `#[ignore]` |
| `shell_menu.rs` | 4 | Debug / Release 用不同 key、失效比较忽略大小写、`"<exe>" "%1"` 取出 exe、`reg query` 输出里取 `REG_SZ` 值 |
| `edition.rs` | 6 | `DisplayIcon` / `UninstallString` 推出安装目录、路径归一化比对（大小写/斜杠/`\\?\` 前缀）、同机并存时便携版判便携、canonicalize 分支、自动安装触发条件、形态文案 |
| `scrcpy.rs` | 6 | 裸名字 `adb` 不导出、完整路径原样导出、`spawn` 真的把 `ADB` 写进子进程环境（起 `cmd /c echo %ADB%` 读回来）；默认键盘模式不写 `--keyboard`、uhid/aoa/disabled 各拼出 `--keyboard=<mode>` 且排在 `-b` 之前、命令框追加参数排在面板参数之后 |
| `store.rs` | 5 | 丢 USB 历史行、行数差检出脏条目、历史字段回环、`scrcpy.keyboard` 四档回环与未知值回落 `sdk`、`update.autoInstall` 默认值与回环 |

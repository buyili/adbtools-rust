//! 主界面：左侧设备与文件，右侧 scrcpy 选项与命令控制台。

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use cpui::*;

use crate::adb::{self, Adb, Out};
use crate::autocomplete::{self, Suggestion};
use crate::edition::{self, Edition};
use crate::model::*;
use crate::qr;
use crate::scrcpy;
use crate::shell_menu;
use crate::store;
use crate::tray;
use crate::update;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const IS_DEBUG: bool = cfg!(debug_assertions);
/// Debug / Release 的展示名，顶栏徽标和 About 都用它。
pub const BUILD_TAG: &str = if IS_DEBUG { "Debug" } else { "Release" };

/// 窗口标题。Debug 版带后缀，两个版本同时开时任务栏上是两个图标、不会合并。
///
/// 标题只在这里定义：`main.rs` 的 `find_window`（标题栏深色同步）和 `bring_to_front`
/// （从右键菜单再打开文件时把窗口拉到前台）都是按标题精确 `FindWindowW`，改标题必须
/// 跟这里一起走，否则那两处会静默失效。
pub fn window_title() -> String {
    if IS_DEBUG {
        "ADB Tools — Debug".to_string()
    } else {
        "ADB Tools".to_string()
    }
}

/// 后台线程回传的消息。
enum Msg {
    Devices {
        devices: Vec<Device>,
        raw: String,
        /// 这一轮没拿到有效结果（adb 报错或超时），设备列表不可信。
        stalled: bool,
    },
    /// `manual` 表示是用户点了刷新按钮，还是自动节流扫的。
    Mdns {
        result: Result<Vec<adb::MdnsService>, String>,
        manual: bool,
        /// 失败时顺手做的诊断（后端字段 + Bonjour 状态），成功时为 None。
        diagnosis: Option<adb::MdnsDiagnosis>,
    },
    /// mDNS 条目的探活回包：一台一条，`alive` 是 TCP 握手通没通。
    MdnsProbe {
        tag: u64,
        address: String,
        alive: bool,
    },
    /// 重启 adb server 的结果（只有用户点「重启 adb server」才会有）。
    ServerRestarted {
        ok: bool,
        text: String,
    },
    /// adb 环境检测的结果（打开「环境」对话框或点「重新检测」时回包）。
    AdbEnv {
        tag: u64,
        report: Box<adb::EnvReport>,
    },
    Packages {
        serial: String,
        list: Vec<String>,
    },
    Done {
        id: u64,
        output: String,
        ok: bool,
    },
    /// 一键切 Wi-Fi 的结果：`address` 是成功时的 `ip:port`，`reason` 是失败时能直接显示的一句话。
    WifiDone {
        id: u64,
        output: String,
        ok: bool,
        address: Option<String>,
        reason: String,
    },
    /// 关闭 TCP/IP（`adb usb`）的结果：成功要让列表立刻刷新，`reason` 是失败时的一句话。
    UsbDone {
        id: u64,
        output: String,
        ok: bool,
        reason: String,
    },
    /// 重命名设备的结果：写手机成功后才回写在线行与本地缓存；失败保持旧值。
    /// `name` 为 None 表示清除别名，`key` 是缓存别名的身份键。
    RenameDone {
        id: u64,
        ok: bool,
        serial: String,
        key: String,
        name: Option<String>,
        reason: String,
    },
    Line {
        id: u64,
        line: String,
    },
    Exit {
        id: u64,
        ok: bool,
    },
    /// 二维码配对的进度：`status` 更新一行提示，`done` 到了就是终局。
    QrProgress {
        tag: u64,
        status: Option<String>,
        done: Option<(bool, String)>,
    },
    /// 查更新的结果：Ok 是 Release 信息，Err 是能直接显示的一句话。
    UpdateChecked(Result<update::Release, String>),
    /// 安装包的下载进度（已下载字节数）；`tag` 用来丢掉被取消/过期的那次下载的回包。
    UpdateProgress {
        tag: u64,
        done: u64,
    },
    /// 下载结束：成功给（文件路径, 版本号）。
    UpdateDownloaded {
        tag: u64,
        result: Result<(PathBuf, String), String>,
    },
    /// 安装包的启动结果。放在后台线程里做，是因为 UAC 弹窗期间 ShellExecute 会一直阻塞。
    UpdateLaunched {
        version: String,
        /// 静默安装（自动更新）：成功文案和手动拉向导不同。
        silent: bool,
        result: Result<(), String>,
    },
}

/// 自动检查更新的间隔：一天一次，启动太频繁也不会一直打 GitHub 的接口。
const UPDATE_INTERVAL_MS: i64 = 24 * 60 * 60 * 1000;

/// mDNS 条目探活的单条超时。只为了区分「端口还开着 / 已经是旧地址」，
/// 局域网里 250ms 足够；探活跑在后台线程里，慢一点也不会拖住界面。
const MDNS_PROBE_TIMEOUT: Duration = Duration::from_millis(250);

/// About 对话框里更新区的状态机。
#[derive(Clone)]
enum UpdateState {
    /// 还没查过。
    Idle,
    Checking,
    /// 已经是最新版本；带上远端版本号，方便显示「已是最新 v1.0.2」。
    Latest {
        version: String,
    },
    /// 有新版本可用。
    Available(Box<update::Release>),
    /// 正在下安装包；带上 Release 是为了「取消」能原地退回 Available。
    /// `auto` 为真表示这是自动更新触发的下载：下完校验通过后直接静默安装并重启。
    Downloading {
        release: Box<update::Release>,
        done: u64,
        total: u64,
        auto: bool,
    },
    /// 安装包下载并校验完，等用户点安装。
    Ready {
        path: PathBuf,
        version: String,
    },
    Failed(String),
}

/// 二维码能用的时间。手机那边的配对弹窗开太久就失效了，这里给一致的 2 分钟。
const QR_TTL: Duration = Duration::from_secs(120);

/// 「排查」对话框里给用户自己执行的命令：程序只负责复制，不代跑、不改系统服务。
const MDNS_HELP_COMMANDS: &str = "sc.exe query \"Bonjour Service\"\n\
sc.exe start \"Bonjour Service\"\nadb kill-server\nadb start-server\nadb mdns services";

/// 主界面外层内边距（左右各一份）。
const PANE_PAD: f32 = 10.0;
/// 左右两栏之间的间距。
const PANE_GAP: f32 = 12.0;
/// 两栏权重：左 6 : 右 4。只留右栏这一个自由度，左栏吃剩余，
/// 这样两栏之和恒等于可用宽，窗口拉到任意尺寸都不会溢出。
const RIGHT_WEIGHT: f32 = 0.4;
/// 左栏窄限：窗口缩到最小时右栏让位，别把设备列表压没。
const LEFT_MIN: f32 = 320.0;
/// 右栏窄限：Bit rate 那行（60 + 120）加上内边距的硬需求。
const RIGHT_MIN: f32 = 340.0;

/// 一次二维码配对会话：只有后台线程的识别信息，界面上的东西在 [`QrView`]。
struct QrSession {
    tag: u64,
    started: Instant,
    cancel: Arc<AtomicBool>,
}

/// 二维码对话框当前画的内容。
///
/// 关掉对话框时不能立刻清空：cpui 的弹窗关闭后还会淡出几帧，这几帧里 `children`
/// 照样执行，内容一变空就会闪出一个小的空框。
#[derive(Clone)]
struct QrView {
    image: Bitmap,
    status: String,
    error: bool,
    done: bool,
    /// 二维码到什么时候失效，界面按它显示倒计时。
    expires_at: Instant,
    expired: bool,
}

struct Resolved {
    action: CmdAction,
    display: String,
}

/// 命令栏下方的一条示例，对应 assets/command_examples.json 的一项。
#[derive(Clone)]
struct Example {
    args: String,
    /// 这条命令必须选一台设备才跑得起来（`adb -s <serial> ...`）。
    need_device: bool,
}

/// Actions 弹层里的一条手机快捷操作，对应 assets/phone_actions.json 的一项。
/// 与常用命令分开存放；全部是设备操作，执行时一律补 `-s <serial>`，不需要 needDevice 字段。
#[derive(Clone)]
struct PhoneAction {
    /// 按钮上显示的中文名，tooltip 才给完整命令。
    name: String,
    args: String,
}

/// Output 区滚动到哪一头。
#[derive(Clone, Copy, PartialEq, Eq)]
enum OutputJump {
    Top,
    Bottom,
}

pub struct AdbTools {
    cfg: Config,
    adb: Adb,
    scrcpy_exe: Option<String>,

    ip: String,
    port: String,
    cmd: String,
    selected: Option<String>,

    connected: Vec<Device>,
    mdns: Vec<Device>,
    /// 扫描失败时的错误首行；成功时清空。数量不存这里 —— 列表会按「已连接」过滤，
    /// 存下来的数字和界面上看到的条数会对不上，渲染时用过滤后的长度算。
    mdns_note: Option<String>,
    /// 是否已经扫过至少一次，没扫过就别在标题右侧写「发现 0 台」。
    mdns_scanned: bool,
    /// 上一次扫描结果落到列表的时刻（用来算「上次刷新 X 前」）。失败也记，好判断
    /// 报错有多旧。
    mdns_refreshed_at: Option<Instant>,
    /// 上一次扫描结果落到列表的本地时钟读数（`HH:MM:SS`），只用于标题展示。
    mdns_refreshed_at_clock: Option<String>,
    /// 最近一次失败的归类；成功就清空。`mdns_note` 是它的展示文案。
    mdns_issue: Option<adb::MdnsIssue>,
    /// 失败时抓到的后端字段与 Bonjour 状态，给「排查」对话框用（只读展示）。
    mdns_diag: Option<adb::MdnsDiagnosis>,
    /// 连续失败次数：决定自动扫描退到多慢。
    mdns_fail_streak: u32,
    /// mDNS 条目的探活结论：serial → 端口通不通。每轮扫描结果落地先清空再重探，
    /// 免得上一轮的结论粘到新条目上；没探完之前查不到，界面就不标。
    mdns_alive: HashMap<String, bool>,
    /// 探活批次号：新一轮扫描结果一到就 +1，上一轮的慢回包按它丢掉。
    mdns_probe_tag: u64,

    tasks: Vec<CmdTask>,
    files: Vec<PathBuf>,

    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    waker: Option<Waker>,
    next_id: u64,
    pending_refresh: Option<u64>,

    refreshing: bool,
    scanning: bool,
    last_refresh: Instant,
    /// 上一次在线设备列表**完成**刷新的时刻（`last_refresh` 是开始刷新的时刻，不能直接当完成时刻）。
    last_devices_refreshed: Option<Instant>,
    /// 上一次在线设备列表完成刷新的本地时钟读数（`HH:MM:SS`），只用于标题展示。
    last_devices_refreshed_at: Option<String>,
    mdns_next_scan: Instant,
    refresh_due: bool,
    /// adb server 卡死过（最近一次轮询拿不到有效结果）。只在状态翻转时提示一次。
    adb_stalled: bool,

    pair_ip: String,
    pair_code: String,
    /// 二维码配对的当前会话；对话框关掉就置空并让后台线程退出。
    qr: Option<QrSession>,
    qr_seq: u64,
    /// 对话框要画的内容。关闭后多留一会儿，等淡出动画走完。
    qr_view: Option<QrView>,
    qr_view_until: Option<Instant>,
    /// 配对并连接成功之后，过一小会儿自动收起对话框，把结果留给 toast。
    qr_close_at: Option<Instant>,
    qr_toast: Option<String>,
    rename_serial: Option<String>,
    rename_buf: String,

    install_after_pick: bool,

    /// 选中的设备上装了哪些应用，key 是 serial，给包名补全用。
    packages: HashMap<String, Vec<String>>,
    pkg_requests: HashSet<String>,
    /// 补全候选里上下键选中的第几条。
    hint_pick: usize,
    /// 按 Esc 或者刚接受过候选时，把这一份输入对应的补全暂时收起来。
    hint_hidden: Option<String>,
    /// 从示例「填入输入框」过来时置上，下一帧把焦点送进输入框。
    focus_command: bool,
    /// 命令输入框从什么时候开始没焦点。cpui 里 Esc 会把焦点清掉，靠它收起候选；
    /// 但点候选那一瞬间也会失焦，所以超过一小会儿才算真的收起，免得把点击吞掉。
    blur_since: Option<Instant>,

    applied_theme: Option<ThemeMode>,
    toast: Option<(String, bool)>,

    /// 「查看完整输出」弹窗的内容：(命令, 输出)。
    ///
    /// 和 `qr_view` 一样，关闭后还得留几帧给淡出动画，不能在关的那一刻清空。
    output_dialog: Option<(String, String)>,
    /// 高危命令重跑前的确认框：(命令, 重跑载荷)。
    pending_rerun: Option<(String, Rerun)>,
    /// Output 区要跳到哪一头，渲染完滚动区当帧执行掉。标题行在滚动区上面，
    /// 点按钮时滚动区还没建，只能先记下来。
    output_jump: Option<OutputJump>,
    /// 有新命令刚入列，Output 区这一帧要跟到底（哪怕正往上翻旧输出）。
    /// 和 `output_jump` 分开：那个是标题行按钮点的，两者优先级不一样。
    output_follow: bool,

    /// 别的实例（右键菜单又开一个文件）转过来的路径。
    incoming: Receiver<PathBuf>,
    /// 托盘图标点出来的事件。窗口藏起来时没有帧，只能在 `App::update` 里收。
    tray: Receiver<tray::Event>,
    tray_tx: Sender<tray::Event>,
    tray_started: bool,
    /// 这一轮要藏到托盘（关闭按钮被拦下来了）。
    hide_pending: bool,
    /// 设备行点了「填入」：把地址塞回顶部两个输入框，等列表画完再动手。
    fill_pending: Option<(String, String)>,
    /// 真的要退出（托盘的「退出」或顶栏 Exit）。
    quit_pending: bool,
    /// Windows 右键菜单的注册状态，`None` 表示还没查过。
    shell_menu: Option<shell_menu::State>,

    /// 在线更新的状态，About 里那块「更新」区按它画。
    update: UpdateState,
    /// 自动检查只在第一帧做一次。
    update_started: bool,
    /// 这次检查是用户点的：只有手动检查失败才值得弹 toast，自动检查失败静默。
    update_manual: bool,
    /// 下载会话的编号：取消或重新下载时递增，旧线程再送回什么都不会被采用。
    dl_tag: u64,
    /// 正在下载时给后台线程留的取消开关。
    dl_cancel: Option<Arc<AtomicBool>>,
    /// 本轮进程里已经为哪个版本自动下载安装过：UAC 被拒或失败后同一会话不再循环重试。
    auto_tried_version: Option<String>,
    /// 当前运行形态：setup 安装版还是便携版，启动时算一次。
    edition: Edition,

    /// 「环境」对话框的检测结果；打开对话框或点「重新检测」才开始探测。
    env_report: Option<adb::EnvReport>,
    env_probing: bool,
    /// 探测会话编号：连点重新检测时，旧线程的回包按编号丢掉。
    env_tag: u64,
}

impl AdbTools {
    /// `initial_files`：启动参数带进来的文件；`incoming`：别的实例转过来的路径。
    pub fn new(initial_files: Vec<PathBuf>, incoming: Receiver<PathBuf>) -> Self {
        let (tx, rx) = channel();
        let (tray_tx, tray) = channel();
        let cfg = store::load();
        let adb_exe = resolve_tool(&cfg.adb_path, "adb", "platform-tools", "adb.exe")
            .unwrap_or_else(|| "adb".to_string());
        let scrcpy_exe = resolve_tool(&cfg.scrcpy_path, "scrcpy", "scrcpy", "scrcpy.exe");

        Self {
            adb: Adb::new(adb_exe),
            scrcpy_exe,
            cfg,
            ip: String::new(),
            port: String::new(),
            cmd: String::new(),
            selected: None,
            connected: Vec::new(),
            mdns: Vec::new(),
            mdns_note: None,
            mdns_scanned: false,
            mdns_refreshed_at: None,
            mdns_refreshed_at_clock: None,
            mdns_issue: None,
            mdns_diag: None,
            mdns_fail_streak: 0,
            mdns_alive: HashMap::new(),
            mdns_probe_tag: 0,
            tasks: Vec::new(),
            files: initial_files
                .into_iter()
                .filter(|path| path.is_file())
                .collect(),
            tx,
            rx,
            waker: None,
            next_id: 0,
            pending_refresh: None,
            refreshing: false,
            scanning: false,
            last_refresh: Instant::now() - Duration::from_secs(60),
            last_devices_refreshed: None,
            last_devices_refreshed_at: None,
            mdns_next_scan: Instant::now() - Duration::from_secs(60),
            refresh_due: false,
            adb_stalled: false,
            pair_ip: String::new(),
            pair_code: String::new(),
            qr: None,
            qr_seq: 0,
            qr_view: None,
            qr_view_until: None,
            qr_close_at: None,
            qr_toast: None,
            rename_serial: None,
            rename_buf: String::new(),
            install_after_pick: false,
            packages: HashMap::new(),
            pkg_requests: HashSet::new(),
            hint_pick: 0,
            hint_hidden: None,
            focus_command: false,
            blur_since: None,
            applied_theme: None,
            toast: None,
            output_dialog: None,
            pending_rerun: None,
            output_jump: None,
            output_follow: false,
            incoming,
            tray,
            tray_tx,
            tray_started: false,
            hide_pending: false,
            fill_pending: None,
            quit_pending: false,
            shell_menu: None,
            update: UpdateState::Idle,
            update_started: false,
            update_manual: false,
            dl_tag: 0,
            dl_cancel: None,
            auto_tried_version: None,
            edition: edition::current(),
            env_report: None,
            env_probing: false,
            env_tag: 0,
        }
    }

    fn notice(&mut self, text: impl Into<String>, error: bool) {
        self.toast = Some((text.into(), error));
    }

    /// 去 GitHub 查一次最新版本。`manual` 只决定失败时弹不弹 toast。
    fn check_update(&mut self, manual: bool) {
        if matches!(
            self.update,
            UpdateState::Checking | UpdateState::Downloading { .. }
        ) {
            return;
        }
        self.update = UpdateState::Checking;
        self.update_manual = manual;
        // 不管成没成功都记下时间：断网时也别每次启动都再试一遍。
        self.cfg.update_check_ms = now_ms();
        store::save(&self.cfg);
        let (tx, waker) = (self.tx.clone(), self.waker.clone());
        thread::spawn(move || {
            let result = update::check();
            if tx.send(Msg::UpdateChecked(result)).is_ok() {
                if let Some(waker) = &waker {
                    waker.wake();
                }
            }
        });
    }

    /// 后台下载安装包，过程中把已下载的字节数回传，画进度条。
    /// `auto` 为真表示自动更新：下完校验通过后不等用户点，直接静默安装并重启。
    fn start_update_download(
        &mut self,
        release: Box<update::Release>,
        asset: update::Asset,
        auto: bool,
    ) {
        let version = release.version.clone();
        let total = asset.size;
        self.update = UpdateState::Downloading {
            release,
            done: 0,
            total,
            auto,
        };
        self.dl_tag += 1;
        let tag = self.dl_tag;
        let cancel = Arc::new(AtomicBool::new(false));
        self.dl_cancel = Some(cancel.clone());
        let (tx, waker) = (self.tx.clone(), self.waker.clone());
        thread::spawn(move || {
            let progress = |done: u64| {
                let _ = tx.send(Msg::UpdateProgress { tag, done });
                if let Some(waker) = &waker {
                    waker.wake();
                }
            };
            let result = update::download(&asset, &cancel, &progress).map(|path| (path, version));
            let _ = tx.send(Msg::UpdateDownloaded { tag, result });
            if let Some(waker) = &waker {
                waker.wake();
            }
        });
    }

    /// 满足条件就直接开始自动下载安装。返回 `false` 表示本次不自动（便携版、
    /// 开关关了、Release 没带 setup.exe，或本轮已经为这个版本试过一次）。
    fn begin_auto_update(&mut self, release: &update::Release) -> bool {
        let already_tried = self.auto_tried_version.as_deref() == Some(release.version.as_str());
        let has_setup = release.setup.is_some();
        if !edition::should_auto_install(
            self.edition,
            self.cfg.auto_install_update,
            has_setup,
            already_tried,
        ) {
            return false;
        }
        let Some(asset) = release.setup.clone() else {
            return false;
        };
        self.auto_tried_version = Some(release.version.clone());
        self.notice(
            format!("发现新版本 v{}，正在自动下载安装包…", release.version),
            false,
        );
        self.start_update_download(Box::new(release.clone()), asset, true);
        true
    }

    /// 放弃这次下载。curl 会被掐掉，界面退回「有新版本」，可以再点一次。
    fn cancel_update_download(&mut self) {
        // 编号一变，后台线程后面送回来的进度和结果就都不认了。
        self.dl_tag += 1;
        if let Some(cancel) = self.dl_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        if let UpdateState::Downloading { release, .. } = &self.update {
            let release = release.clone();
            self.update = UpdateState::Available(release);
            self.notice("已取消下载", false);
        }
    }

    /// 拉起安装包，然后自己退出：NSIS 要替换 exe，文件不能被占着。
    ///
    /// `silent` 为真走自动更新：`/S /RESTART` 静默安装，装完由安装包重新拉起新版。
    /// ShellExecute 会一直阻塞到 UAC 弹窗有了结果（用户点「是」或「否」），所以扔到
    /// 后台线程，界面照常刷新；结果回来再决定退出还是报错。
    fn install_update(&mut self, path: &Path, version: &str, silent: bool) {
        let (path, version) = (path.to_path_buf(), version.to_string());
        let shown = version.clone();
        self.update = UpdateState::Ready {
            path: path.clone(),
            version,
        };
        self.notice(
            if silent {
                format!("正在自动安装 v{shown}（静默安装，可能弹出 UAC 提权框）…")
            } else {
                format!("正在启动 v{shown} 安装向导…")
            },
            false,
        );
        let (tx, waker) = (self.tx.clone(), self.waker.clone());
        thread::spawn(move || {
            let args: &[&str] = if silent {
                update::SILENT_INSTALL_ARGS
            } else {
                &[]
            };
            let result = update::launch_installer(&path, args);
            let _ = tx.send(Msg::UpdateLaunched {
                version: shown,
                silent,
                result,
            });
            if let Some(waker) = &waker {
                waker.wake();
            }
        });
    }

    fn tick(&mut self, ui: &mut Ui<'_>) {
        self.waker = Some(ui.waker());
        // 启动后第一帧顺手查一次更新，离上次查询不到一天就跳过。
        if !self.update_started {
            self.update_started = true;
            let due =
                self.cfg.check_updates && now_ms() - self.cfg.update_check_ms >= UPDATE_INTERVAL_MS;
            if due {
                self.check_update(false);
            }
        }
        // 配对成功后让结果在对话框里停一下，然后自动收起。
        if self.qr_close_at.is_some_and(|at| Instant::now() >= at) {
            self.qr_close_at = None;
            let text = self.qr_toast.take();
            self.cancel_qr();
            ui.close_dialog("pair_qr");
            if let Some(text) = text {
                self.notice(text, false);
            }
        }
        // 对话框被 Esc 之类关掉时，别再让后台线程偷偷配对下去。
        let qr_gone = self
            .qr
            .as_ref()
            .is_some_and(|session| session.started.elapsed() > Duration::from_secs(1))
            && !ui.is_dialog_open("pair_qr");
        if qr_gone {
            self.cancel_qr();
        }
        // 淡出动画走完了，把留着的画面也清掉。
        if self.qr_view_until.is_some_and(|at| Instant::now() >= at) {
            self.qr_view_until = None;
            self.qr_view = None;
        }
        // 二维码到期：停掉后台线程，画面上也换成过期提示（对话框不关，方便直接换一张）。
        let expired = self
            .qr_view
            .as_ref()
            .is_some_and(|view| !view.done && !view.expired && Instant::now() >= view.expires_at);
        if expired {
            if let Some(view) = self.qr_view.as_mut() {
                view.expired = true;
                view.status = "二维码已过期，点「重新生成」换一张".to_string();
            }
            self.stop_qr_worker();
        }
        // 别的实例从右键菜单送来的文件。
        let external: Vec<PathBuf> = self.incoming.try_iter().collect();
        if !external.is_empty() {
            self.accept_external(external);
        }
        let devices_interval = Duration::from_secs(self.cfg.devices_interval_secs as u64);
        let due = self.refresh_due || self.last_refresh.elapsed() > devices_interval;
        if due && !self.refreshing && self.cfg.devices_auto_refresh {
            self.refresh(false);
        }
        if self.cfg.mdns_auto_refresh && Instant::now() >= self.mdns_next_scan {
            self.scan_mdns(false);
        }
        self.load_packages();
        ui.request_repaint_after(Duration::from_millis(500));
    }

    /// 选中设备后拉一次它的应用列表，包名补全要用。
    fn load_packages(&mut self) {
        let Some(serial) = self.selected.clone() else {
            return;
        };
        let online = self
            .connected
            .iter()
            .any(|device| device.serial == serial && device.state == DevState::Device);
        if !online || self.packages.contains_key(&serial) || self.pkg_requests.contains(&serial) {
            return;
        }
        self.pkg_requests.insert(serial.clone());
        let adb = self.adb.clone();
        let (tx, waker) = (self.tx.clone(), self.waker.clone());
        thread::spawn(move || {
            let list = adb.packages(&serial);
            let _ = tx.send(Msg::Packages { serial, list });
            if let Some(waker) = waker {
                waker.wake();
            }
        });
    }

    fn refresh(&mut self, explicit: bool) {
        self.refreshing = true;
        self.refresh_due = false;
        self.last_refresh = Instant::now();
        if explicit {
            let id = self.push_task("adb devices -l".to_string());
            self.pending_refresh = Some(id);
        }
        let adb = self.adb.clone();
        let (tx, waker) = (self.tx.clone(), self.waker.clone());
        thread::spawn(move || {
            let (mut devices, raw, ok) = adb.list_devices();
            // 拿不到有效结果（错误、超时）时别接着补信息：server 卡死的时候
            // 每台设备再发一遍 shell，只会把这轮刷新拖得更久。
            if ok {
                for device in devices.iter_mut().filter(|d| d.connected) {
                    adb.enrich(device);
                }
                dedupe_mdns_transports(&mut devices);
            }
            let _ = tx.send(Msg::Devices {
                devices,
                raw,
                stalled: !ok,
            });
            if let Some(waker) = waker {
                waker.wake();
            }
        });
    }

    /// 扫一次 `adb mdns services`。`manual` 是用户点了刷新按钮，自动节流传 `false`。
    fn scan_mdns(&mut self, manual: bool) {
        // 自动节流和连点都挡在这里：一个扫描要占住 adb 好几秒。
        if self.scanning {
            return;
        }
        self.scanning = true;
        // 下一次自动扫描按当前失败次数算：连败两次之后退到 5 分钟，
        // 免得在「后端已经挂了」的环境里按正常间隔反复白卡 6 秒。手动刷新不受影响。
        self.mdns_next_scan =
            Instant::now() + scan_interval(self.mdns_fail_streak, self.cfg.mdns_interval_secs);
        let adb = self.adb.clone();
        let (tx, waker) = (self.tx.clone(), self.waker.clone());
        thread::spawn(move || {
            let result = adb.mdns();
            // 失败才诊断：成功路径一次都不多花。
            let diagnosis = match &result {
                Err(err) => Some(adb.diagnose_mdns(err)),
                Ok(_) => None,
            };
            let _ = tx.send(Msg::Mdns {
                result,
                manual,
                diagnosis,
            });
            if let Some(waker) = waker {
                waker.wake();
            }
        });
    }

    /// 重启 adb server（用户确认后才走）：kill 再 start，当前无线连接会断。
    fn restart_adb_server(&mut self) {
        let adb = self.adb.clone();
        let (tx, waker) = (self.tx.clone(), self.waker.clone());
        thread::spawn(move || {
            let out = adb.restart_server();
            let _ = tx.send(Msg::ServerRestarted {
                ok: !out.failed(),
                text: out.text(),
            });
            if let Some(waker) = waker {
                waker.wake();
            }
        });
    }

    /// 跑一轮 adb 环境检测：PATH 里有哪些 adb、各自版本、正在运行的 server 是什么版本。
    ///
    /// 探测放在后台线程：候选多时要跑好几个 `adb version`，加上一次 `server-status`，
    /// 在界面线程里做会让对话框开一半定住。
    fn detect_adb_env(&mut self) {
        self.env_probing = true;
        self.env_tag += 1;
        let tag = self.env_tag;
        let adb = self.adb.clone();
        let bundled = resolve_tool("", "adb", "platform-tools", "adb.exe");
        let explicit = self.cfg.adb_path.clone();
        let (tx, waker) = (self.tx.clone(), self.waker.clone());
        thread::spawn(move || {
            let report = adb::probe_env(&adb, bundled.as_deref(), &explicit);
            let _ = tx.send(Msg::AdbEnv {
                tag,
                report: Box::new(report),
            });
            if let Some(waker) = waker {
                waker.wake();
            }
        });
    }

    /// 切换执行 adb 命令时用的文件：`key` 是候选路径，空串表示回到「自动查找」。
    fn use_adb(&mut self, key: &str) {
        let key = key.trim();
        if key == self.cfg.adb_path.trim() {
            return;
        }
        if !key.is_empty() && !Path::new(key).is_file() {
            self.notice(format!("这个 adb 已经不在了：{key}"), true);
            return;
        }
        // 切换前先从上一轮检测里把版本捡出来：切完报告就作废了。
        let entry = self.env_report.as_ref().and_then(|report| {
            if key.is_empty() {
                report.active_entry()
            } else {
                report
                    .candidates
                    .iter()
                    .find(|candidate| candidate.path == key)
            }
        });
        let version = entry.and_then(|entry| entry.version.as_ref().ok()).cloned();
        let server_version = self
            .env_report
            .as_ref()
            .and_then(|report| match &report.server {
                adb::ServerProbe::Running(status) => status.version.clone(),
                _ => None,
            });

        self.cfg.adb_path = key.to_string();
        store::save(&self.cfg);
        let exe = resolve_tool(&self.cfg.adb_path, "adb", "platform-tools", "adb.exe")
            .unwrap_or_else(|| "adb".to_string());
        self.adb = Adb::new(exe.clone());

        let head = match &version {
            Some(version) => format!("已切换到 adb {}", version.label()),
            None if key.is_empty() => "已改回自动查找 adb".to_string(),
            None => "已切换 adb".to_string(),
        };
        // server 是全局的：版本对不上时，下一条命令会让它按新版本重启。
        let mismatch = matches!(
            (&version, &server_version),
            (Some(version), Some(server)) if &version.protocol != server
        );
        let tail = if mismatch {
            "；server 会按新版本重启，无线连接需要重连"
        } else {
            ""
        };
        self.notice(format!("{head}（{}）{tail}", short_path(&exe)), false);
        self.detect_adb_env();
        self.refresh(true);
    }

    fn push_task(&mut self, cmd: String) -> u64 {
        self.push_task_with(cmd, None)
    }

    /// 带「可重跑」载荷入列。内部的设备刷新、改名、配对走 [`push_task`]，不给载荷。
    fn push_task_with(&mut self, cmd: String, rerun: Option<Rerun>) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        self.tasks.push(CmdTask {
            id,
            cmd,
            output: String::new(),
            status: TaskStatus::Running,
            rerun,
        });
        if self.tasks.len() > 200 {
            self.tasks.remove(0);
        }
        // 新命令入列就跟到底：翻在上面看旧结果也把这条拉进视野。
        self.output_follow = true;
        id
    }

    fn finish_task(&mut self, id: u64, output: String, ok: bool) {
        if let Some(task) = self.tasks.iter_mut().find(|task| task.id == id) {
            task.output = output;
            task.status = if ok {
                TaskStatus::Ok
            } else {
                TaskStatus::Failed
            };
        }
    }

    fn run_adb(&mut self, display: String, args: Vec<String>, timeout: Duration) -> u64 {
        self.run_adb_with(display, args, timeout, None)
    }

    fn run_adb_with(
        &mut self,
        display: String,
        args: Vec<String>,
        timeout: Duration,
        rerun: Option<Rerun>,
    ) -> u64 {
        let id = self.push_task_with(display, rerun);
        let adb = self.adb.clone();
        let (tx, waker) = (self.tx.clone(), self.waker.clone());
        thread::spawn(move || {
            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
            let out = adb.run_timeout(&refs, timeout);
            let _ = tx.send(Msg::Done {
                id,
                output: out.text(),
                ok: !out.failed(),
            });
            if let Some(waker) = waker {
                waker.wake();
            }
        });
        id
    }

    fn pump(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Devices {
                    devices,
                    raw,
                    stalled,
                } => {
                    self.refreshing = false;
                    if stalled {
                        // 卡住时保留上一次的设备列表：这轮结果不可信，清空反而像「设备全掉了」。
                        if !self.adb_stalled {
                            self.adb_stalled = true;
                            let first = raw.lines().find(|line| !line.trim().is_empty());
                            let hint = first.unwrap_or("adb 无响应").trim().to_string();
                            self.notice(format!("adb 无响应，稍后重试：{hint}"), true);
                        }
                    } else {
                        if self.adb_stalled {
                            self.adb_stalled = false;
                            self.notice("adb 已恢复", false);
                        }
                        self.connected = devices;
                        self.last_devices_refreshed = Some(Instant::now());
                        self.last_devices_refreshed_at = Some(clock_hms());
                    }
                    if let Some(id) = self.pending_refresh.take() {
                        self.finish_task(id, raw, !stalled);
                    }
                    // 选中的设备掉线后就不再算选中，和原版一样（刷新时若找不到就置空）；
                    // 历史列表里的条目本来也不能选。
                    self.selected = self
                        .selected
                        .take()
                        .filter(|serial| self.connected.iter().any(|d| &d.serial == serial));
                    self.merge_history();
                }
                Msg::Mdns {
                    result,
                    manual,
                    diagnosis,
                } => {
                    self.scanning = false;
                    // 数据的「新旧」就是结果落下来的这一刻：成功失败都记，失败时也能
                    // 看出这条报错是刚发生的还是几分钟前的。
                    self.mdns_refreshed_at = Some(Instant::now());
                    self.mdns_refreshed_at_clock = Some(clock_hms());
                    match result {
                        Ok(services) => {
                            // 只留能直接 connect 的服务类型，同一地址只留一条。
                            let list = mdns_devices(services);
                            // 原始结果全部留着：列表要不要显示由 `mdns_view` 按「已连接」
                            // 过滤，这样「发现了几个」和「现在列几个」能分开算。
                            let found = list
                                .iter()
                                .filter(|device| !mdns_already_connected(device, &self.connected))
                                .count();
                            self.mdns_note = None;
                            self.mdns_issue = None;
                            self.mdns_diag = None;
                            self.mdns_fail_streak = 0;
                            // 恢复正常后自动扫描也要从「5 分钟」回到配置的正常间隔，别一直慢着。
                            self.mdns_next_scan =
                                Instant::now() + scan_interval(0, self.cfg.mdns_interval_secs);
                            self.mdns_scanned = true;
                            self.mdns = list;
                            // 条目的存活状态跟着新列表重来：先清空再并发探一遍，探完之前
                            // 不标（旧结论留在界面上比不标更容易误判）。一台一个线程，
                            // 每条最多卡 250ms，几台设备在同一个扫描周期里就出结果。
                            self.mdns_alive.clear();
                            self.mdns_probe_tag += 1;
                            let tag = self.mdns_probe_tag;
                            for address in self.mdns.iter().map(|device| device.serial.clone()) {
                                let (tx, waker) = (self.tx.clone(), self.waker.clone());
                                thread::spawn(move || {
                                    let alive = adb::port_reachable(&address, MDNS_PROBE_TIMEOUT);
                                    let _ = tx.send(Msg::MdnsProbe {
                                        tag,
                                        address,
                                        alive,
                                    });
                                    if let Some(waker) = waker {
                                        waker.wake();
                                    }
                                });
                            }
                            if manual {
                                self.notice(format!("mDNS 已刷新：发现 {found} 台"), false);
                            }
                        }
                        Err(err) => {
                            // 用诊断给出的一句话结论；拿不到诊断（理论上不会）才退回 adb 原文。
                            let summary = diagnosis
                                .as_ref()
                                .map(|diag| diag.issue.summary())
                                .unwrap_or_else(|| {
                                    err.lines()
                                        .next()
                                        .unwrap_or("mDNS 不可用")
                                        .trim()
                                        .to_string()
                                });
                            self.mdns_note = Some(format!("mDNS 不可用：{summary}"));
                            self.mdns_issue = diagnosis.as_ref().map(|diag| diag.issue.clone());
                            self.mdns_diag = diagnosis;
                            self.mdns_fail_streak = self.mdns_fail_streak.saturating_add(1);
                            self.mdns_scanned = true;
                            // 自动扫描失败照旧清空；手动刷新失败保留上次结果，
                            // 免得点一下就以为设备全掉线了。
                            if !manual {
                                self.mdns.clear();
                                // 列表都清了，探活结论也没有对应条目了，一起丢掉，
                                // 别让下一次扫描的同一地址继承旧结论。
                                self.mdns_alive.clear();
                                self.mdns_probe_tag += 1;
                            } else {
                                self.notice(format!("mDNS 刷新失败：{summary}"), true);
                            }
                        }
                    }
                }
                Msg::MdnsProbe {
                    tag,
                    address,
                    alive,
                } => {
                    // 只认当前这一轮的结论：扫描换了一轮之后，旧回包对应的条目可能已经不在列表里。
                    if tag == self.mdns_probe_tag {
                        self.mdns_alive.insert(address, alive);
                    }
                }
                Msg::ServerRestarted { ok, text } => {
                    if ok {
                        self.notice("adb server 已重启", false);
                        // server 是新起的，mDNS 后端也重新建了一次：清掉失败计数，立刻再扫。
                        self.mdns_fail_streak = 0;
                        self.refresh_due = true;
                        self.scan_mdns(true);
                    } else {
                        let first = text.lines().next().unwrap_or("adb server 重启失败");
                        self.notice(format!("adb server 重启失败：{first}"), true);
                    }
                }
                Msg::Packages { serial, list } => {
                    self.pkg_requests.remove(&serial);
                    self.packages.insert(serial, list);
                }
                Msg::AdbEnv { tag, report } => {
                    // 连点「重新检测」时只认最后一次的结果。
                    if tag != self.env_tag {
                        continue;
                    }
                    self.env_probing = false;
                    self.env_report = Some(*report);
                }
                Msg::UpdateChecked(result) => {
                    let manual = std::mem::take(&mut self.update_manual);
                    match result {
                        Ok(release) if update::is_newer(&release.version, VERSION) => {
                            let version = release.version.clone();
                            // setup 安装版且开关打开：直接自动下载并静默安装，不进 Available。
                            if !self.begin_auto_update(&release) {
                                self.update = UpdateState::Available(Box::new(release));
                                self.notice(
                                    format!("发现新版本 v{version}，点顶栏或 About 更新"),
                                    false,
                                );
                            }
                        }
                        Ok(release) => {
                            self.update = UpdateState::Latest {
                                version: release.version,
                            };
                            if manual {
                                self.notice("已经是最新版本", false);
                            }
                        }
                        Err(err) => {
                            self.update = UpdateState::Failed(err.clone());
                            if manual {
                                self.notice(format!("检查更新失败：{err}"), true);
                            }
                        }
                    }
                }
                Msg::UpdateProgress { tag, done } => {
                    if tag == self.dl_tag {
                        if let UpdateState::Downloading { done: current, .. } = &mut self.update {
                            *current = done;
                        }
                    }
                }
                Msg::UpdateDownloaded { tag, result } => {
                    // 取消过的那一次不认：状态已经退回 Available 了。
                    if tag != self.dl_tag {
                        continue;
                    }
                    self.dl_cancel = None;
                    let auto = matches!(
                        &self.update,
                        UpdateState::Downloading { auto: true, .. }
                    );
                    match result {
                        Ok((path, version)) => {
                            if auto {
                                // 自动更新：下完校验通过不等用户点，直接静默安装并重启。
                                self.notice(
                                    format!("v{version} 安装包已下载并校验通过，正在自动安装…"),
                                    false,
                                );
                                self.install_update(&path, &version, true);
                            } else {
                                self.notice(format!("v{version} 安装包已下载并校验通过"), false);
                                self.update = UpdateState::Ready { path, version };
                            }
                        }
                        Err(err) => {
                            self.notice(format!("下载安装包失败：{err}"), true);
                            self.update = UpdateState::Failed(err);
                        }
                    }
                }
                Msg::UpdateLaunched { version, silent, result } => match result {
                    Ok(()) => {
                        self.notice(
                            if silent {
                                format!("v{version} 正在静默安装，本程序即将退出并自动重启新版")
                            } else {
                                format!("v{version} 安装向导已启动，本程序即将退出")
                            },
                            false,
                        );
                        self.quit_pending = true;
                    }
                    // UAC 被取消、安装包被删之类：留在界面上，让用户再点一次。
                    Err(err) => self.notice(err, true),
                },
                Msg::Done { id, output, ok } => {
                    self.finish_task(id, output, ok);
                    if ok {
                        if let Some(task) = self.tasks.iter().find(|task| task.id == id) {
                            let cmd = task.cmd.to_lowercase();
                            if cmd.starts_with("adb connect")
                                || cmd.starts_with("adb disconnect")
                                || cmd.starts_with("adb -s") && cmd.contains(" tcpip")
                            {
                                self.refresh_due = true;
                            }
                        }
                    }
                }
                Msg::WifiDone {
                    id,
                    output,
                    ok,
                    address,
                    reason,
                } => {
                    self.finish_task(id, output, ok);
                    if ok {
                        self.refresh_due = true;
                        let text = match address {
                            Some(address) => format!("已切到 Wi-Fi：{address}"),
                            None => "已切到 Wi-Fi".to_string(),
                        };
                        self.notice(text, false);
                    } else {
                        self.notice(format!("切换 Wi-Fi 失败：{reason}"), true);
                    }
                }
                Msg::UsbDone {
                    id,
                    output,
                    ok,
                    reason,
                } => {
                    self.finish_task(id, output, ok);
                    if ok {
                        // adbd 已经退回 USB 模式：无线那条 transport 随之失效，刷新后
                        // 它会从设备列表里消失，USB 那条（如果插着线）会接手。
                        self.refresh_due = true;
                        self.notice("已关闭 TCP/IP，adbd 已退回 USB 模式", false);
                    } else {
                        self.notice(format!("关闭 TCP/IP 失败：{reason}"), true);
                    }
                }
                Msg::RenameDone {
                    id,
                    ok,
                    serial,
                    key,
                    name,
                    reason,
                } => {
                    self.finish_task(id, String::new(), ok);
                    if ok {
                        // 写手机成功后再回写在线行与本地缓存；失败保持旧值。
                        if let Some(device) = self
                            .connected
                            .iter_mut()
                            .find(|device| device.serial == serial)
                        {
                            device.custom_name = name.clone();
                        }
                        self.cfg.set_alias(&key, name.as_deref());
                        store::save(&self.cfg);
                        self.notice(reason, false);
                    } else {
                        self.notice(reason, true);
                    }
                }
                Msg::Line { id, line } => {
                    if let Some(task) = self.tasks.iter_mut().find(|task| task.id == id) {
                        if !task.output.is_empty() {
                            task.output.push('\n');
                        }
                        task.output.push_str(&line);
                    }
                }
                Msg::Exit { id, ok } => {
                    if let Some(task) = self.tasks.iter_mut().find(|task| task.id == id) {
                        task.status = if ok {
                            TaskStatus::Ok
                        } else {
                            TaskStatus::Failed
                        };
                    }
                }
                Msg::QrProgress { tag, status, done } => {
                    let active = self.qr.as_ref().is_some_and(|session| session.tag == tag);
                    let mut success: Option<String> = None;
                    if active {
                        if let Some(view) = self.qr_view.as_mut() {
                            if let Some(text) = status {
                                view.status = text;
                            }
                            if let Some((ok, message)) = done {
                                view.status = message.clone();
                                view.error = !ok;
                                view.done = true;
                                if ok {
                                    success = Some(message);
                                }
                            }
                        }
                    }
                    if let Some(message) = success {
                        self.refresh_due = true;
                        self.qr_close_at = Some(Instant::now() + Duration::from_millis(1600));
                        self.qr_toast = Some(message);
                    }
                }
            }
        }
    }

    /// 按硬件 ID / serial 在历史缓存里找一条已存过的设备（含品牌、型号等原始信息）。
    fn history_by_identity(&self, device: &Device) -> Option<&Device> {
        self.cfg.history.iter().find(|saved| saved.is_same(device))
    }

    /// mDNS 离线条目：先查缓存别名，再用历史里存过的原始设备名拼显示名，都没有才回退地址。
    fn mdns_display_name(&self, device: &Device) -> String {
        if let Some(name) = self.cfg.alias_of(device) {
            if !name.trim().is_empty() {
                return format!("{} · {}", device.serial, name.trim());
            }
        }
        if let Some(saved) = self.history_by_identity(device) {
            let raw = saved.real_name();
            if !raw.is_empty() && raw != device.serial {
                return format!("{} · {}", device.serial, raw);
            }
        }
        device.serial.clone()
    }

    /// mDNS 条目是否对应某台已连接设备：按硬件 ID / serial / 实例名或主机名匹配。
    fn mdns_is_connected(&self, device: &Device) -> bool {
        self.connected.iter().any(|online| online.is_same(device))
            || mdns_already_connected(device, &self.connected)
    }

    /// 把在线设备写进历史记录（同一台机器只留一条）。
    fn merge_history(&mut self) {
        if merge_history_into(&mut self.cfg, &self.connected) {
            store::save(&self.cfg);
        }
    }

    fn selected_device(&self) -> Option<Device> {
        let serial = self.selected.as_ref()?;
        self.connected
            .iter()
            .find(|device| &device.serial == serial)
            .cloned()
            .or_else(|| {
                self.cfg
                    .history
                    .iter()
                    .find(|device| &device.serial == serial)
                    .cloned()
            })
    }

    fn history_view(&self) -> Vec<Device> {
        visible_history(&self.cfg.history, &self.connected)
    }

    /// 历史行对应的在线 transport（USB 或 mDNS 形式）：用来在行内标注当前是怎么连着的。
    ///
    /// 同机以 `ip:port` 在线时那条历史行已被 [`visible_history`] 隐藏，所以这里命中的
    /// 只可能是 USB 串号或 mDNS 服务名。
    fn history_link<'a>(&'a self, saved: &Device) -> Option<&'a Device> {
        self.connected
            .iter()
            .find(|device| device.connected && device.is_same(saved))
    }

    fn mdns_view(&self) -> Vec<Device> {
        self.mdns
            .iter()
            .filter(|service| !mdns_already_connected(service, &self.connected))
            .cloned()
            .collect()
    }

    /// `ip[:port]` + 端口框 → `ip:port`。
    fn target_address(&self) -> Option<String> {
        let mut ip = self.ip.trim().to_string();
        if ip.is_empty() {
            return None;
        }
        let port = self.port.trim();
        if ip.contains(':') {
            return Some(ip);
        }
        if port.is_empty() {
            ip.push_str(":5555");
        } else {
            ip.push(':');
            ip.push_str(port);
        }
        Some(ip)
    }

    fn connect_from_input(&mut self) {
        match self.target_address() {
            Some(address) => self.connect_host(&address),
            None => self.notice("先填手机 IP", true),
        }
    }

    fn connect_host(&mut self, host: &str) {
        let display = format!("adb connect {host}");
        self.run_adb(
            display,
            vec!["connect".to_string(), host.to_string()],
            Duration::from_secs(25),
        );
    }

    fn save_current_input(&mut self) {
        let Some(address) = self.target_address() else {
            self.notice("先填手机 IP", true);
            return;
        };
        if self
            .cfg
            .history
            .iter()
            .any(|device| device.serial == address)
        {
            self.notice(format!("{address} 已在历史设备里"), false);
            return;
        }
        self.cfg.history.push(Device {
            serial: address.clone(),
            wifi: true,
            origin: Origin::History,
            state: DevState::Offline,
            last_seen: now_ms(),
            ..Default::default()
        });
        store::save(&self.cfg);
        self.notice(format!("已保存 {address}"), false);
    }

    fn remove_history(&mut self, serial: &str) {
        self.cfg.history.retain(|device| device.serial != serial);
        if self.selected.as_deref() == Some(serial) {
            self.selected = None;
        }
        store::save(&self.cfg);
    }

    fn add_files(&mut self, paths: Vec<PathBuf>) {
        let mut added = 0usize;
        let mut skipped = 0usize;
        for path in paths {
            if !path.is_file() {
                skipped += 1;
                continue;
            }
            if self.files.contains(&path) {
                skipped += 1;
                continue;
            }
            self.files.push(path);
            added += 1;
        }
        if added > 0 {
            self.notice(format!("已加入 {added} 个文件"), false);
        } else if skipped > 0 {
            self.notice("没有新文件可加入（已在列表里或不存在）", true);
        }
    }

    /// 别的实例送来的文件：排进待安装列表，重复的按原版习惯提示「已存在」。
    fn accept_external(&mut self, paths: Vec<PathBuf>) {
        let mut added = 0usize;
        let mut duplicate = None;
        for path in paths {
            if !path.is_file() {
                continue;
            }
            if self.files.contains(&path) {
                duplicate.get_or_insert_with(|| file_name(&path));
                continue;
            }
            self.files.push(path);
            added += 1;
        }
        if added > 0 {
            self.notice(format!("已加入 {added} 个文件"), false);
        } else if let Some(name) = duplicate {
            self.notice(format!("已存在：{name}"), true);
        }
    }

    fn install_files(&mut self) {
        let Some(serial) = self.selected.clone() else {
            self.notice("先选一台设备", true);
            return;
        };
        let apks: Vec<PathBuf> = self
            .files
            .iter()
            .filter(|path| {
                path.extension()
                    .map(|ext| ext.eq_ignore_ascii_case("apk"))
                    .unwrap_or(false)
            })
            .cloned()
            .collect();
        if apks.is_empty() {
            self.notice("列表里没有 APK", true);
            return;
        }
        let mut jobs = Vec::new();
        for apk in apks {
            let name = file_name(&apk);
            let id = self.push_task(format!("adb -s {serial} install -r {name}"));
            jobs.push((id, apk.display().to_string()));
        }
        let adb = self.adb.clone();
        let (tx, waker) = (self.tx.clone(), self.waker.clone());
        thread::spawn(move || {
            for (id, path) in jobs {
                let out = adb.install(&serial, &path);
                let _ = tx.send(Msg::Done {
                    id,
                    output: out.text(),
                    ok: !out.failed(),
                });
                if let Some(waker) = &waker {
                    waker.wake();
                }
            }
        });
    }

    fn push_files(&mut self) {
        let Some(serial) = self.selected.clone() else {
            self.notice("先选一台设备", true);
            return;
        };
        if self.files.is_empty() {
            self.notice("文件列表是空的", true);
            return;
        }
        let mut jobs = Vec::new();
        for file in self.files.clone() {
            let name = file_name(&file);
            let id = self.push_task(format!(
                "adb -s {serial} push --sync {name} → /sdcard/ADBTools/"
            ));
            jobs.push((id, file.display().to_string()));
        }
        let adb = self.adb.clone();
        let (tx, waker) = (self.tx.clone(), self.waker.clone());
        thread::spawn(move || {
            for (id, path) in jobs {
                let out = adb.push(&serial, &path);
                let _ = tx.send(Msg::Done {
                    id,
                    output: out.text(),
                    ok: !out.failed(),
                });
                if let Some(waker) = &waker {
                    waker.wake();
                }
            }
        });
    }

    fn launch_scrcpy(&mut self, serial: &str, extra: Vec<String>, rerun: Option<Rerun>) {
        let Some(exe) = self.scrcpy_exe.clone() else {
            self.notice(
                "没找到 scrcpy：把 scrcpy 放到 tools/scrcpy 目录，或写进配置 tool.scrcpy",
                true,
            );
            return;
        };
        // `-s` 直接给选中设备的 serial：scrcpy 4.0 起已经能解析带空格的 serial
        // （mDNS 重名时的 `adb-…… (2)._adb-tls-connect._tcp`），不用先换成 ip:port。
        let mut args = scrcpy::args(serial, &self.cfg.scrcpy);
        args.extend(scrcpy::extra_args(&extra));
        let display = format!("scrcpy {}", args.join(" "));
        let id = self.push_task_with(display, rerun);
        // 投屏也走这台 adb：scrcpy 自己按 PATH 找的话，可能和上面那些命令不是同一个客户端。
        let adb = self.adb.clone();
        let (tx, waker) = (self.tx.clone(), self.waker.clone());
        thread::spawn(move || {
            let mut child = match scrcpy::spawn(&exe, &adb.exe, &args) {
                Ok(child) => child,
                Err(err) => {
                    let _ = tx.send(Msg::Done {
                        id,
                        output: format!("启动 scrcpy 失败：{err}"),
                        ok: false,
                    });
                    if let Some(waker) = &waker {
                        waker.wake();
                    }
                    return;
                }
            };

            let mut readers = Vec::new();
            if let Some(stdout) = child.stdout.take() {
                readers.push(spawn_reader(stdout, id, tx.clone(), waker.clone()));
            }
            if let Some(stderr) = child.stderr.take() {
                readers.push(spawn_reader(stderr, id, tx.clone(), waker.clone()));
            }
            for reader in readers {
                let _ = reader.join();
            }
            let ok = child.wait().map(|status| status.success()).unwrap_or(false);
            let _ = tx.send(Msg::Exit { id, ok });
            if let Some(waker) = &waker {
                waker.wake();
            }
        });
    }

    fn run_shizuku(&mut self, serial: &str) -> u64 {
        let id = self.push_task(format!("adb -s {serial} shell <启动 Shizuku>"));
        let adb = self.adb.clone();
        let serial = serial.to_string();
        let (tx, waker) = (self.tx.clone(), self.waker.clone());
        thread::spawn(move || {
            let out = adb.start_shizuku(&serial);
            let _ = tx.send(Msg::Done {
                id,
                output: out.text(),
                ok: !out.failed(),
            });
            if let Some(waker) = &waker {
                waker.wake();
            }
        });
        id
    }

    fn run_brevent(&mut self, serial: &str) -> u64 {
        let id = self.push_task(format!("adb -s {serial} shell <启动 Brevent>"));
        let adb = self.adb.clone();
        let serial = serial.to_string();
        let (tx, waker) = (self.tx.clone(), self.waker.clone());
        thread::spawn(move || {
            let out = adb.start_brevent(&serial);
            let _ = tx.send(Msg::Done {
                id,
                output: out.text(),
                ok: !out.failed(),
            });
            if let Some(waker) = &waker {
                waker.wake();
            }
        });
        id
    }

    fn run_tcpip(&mut self, serial: &str) -> u64 {
        let display = format!("adb -s {serial} tcpip 5555");
        self.run_adb(
            display,
            vec![
                "-s".to_string(),
                serial.to_string(),
                "tcpip".to_string(),
                "5555".to_string(),
            ],
            Duration::from_secs(20),
        )
    }

    /// 关掉无线调试端口：`adb usb` 让 adbd 退回 USB 模式，5555 不再监听。
    ///
    /// 走独立回包（[`Msg::UsbDone`]）而不是通用 [`Msg::Done`]：成功后要立刻刷新列表并给一条
    /// toast，和「断开」「切 Wi-Fi」的反馈保持一致；失败时也直接说清是哪一步不行。
    fn run_usb(&mut self, serial: &str) -> u64 {
        let id = self.push_task(format!("adb -s {serial} usb"));
        let adb = self.adb.clone();
        let serial = serial.to_string();
        let (tx, waker) = (self.tx.clone(), self.waker.clone());
        thread::spawn(move || {
            let out = adb.usb(&serial);
            let text = out.text();
            let ok = !out.failed();
            let reason = first_line(&text, "adb usb 失败");
            let _ = tx.send(Msg::UsbDone {
                id,
                output: text,
                ok,
                reason,
            });
            if let Some(waker) = &waker {
                waker.wake();
            }
        });
        id
    }

    /// 断掉一台网络设备；断开成功后 `Msg::Done` 会自动触发设备列表刷新。
    fn disconnect_device(&mut self, serial: &str) {
        let display = format!("adb disconnect {serial}");
        self.run_adb(
            display,
            vec!["disconnect".to_string(), serial.to_string()],
            Duration::from_secs(10),
        );
    }

    /// 把设备切到 Wi-Fi：先开 5555 端口，成功后取 IP 与端口，再 connect。
    ///
    /// 顺序固定，不走「端口已开就跳过 tcpip」的近道：`tcpip` 会重启手机端 adbd，
    /// 无线设备原来那条 transport 也随之失效，所以 IP 不能再从那上面读回来 ——
    /// 无线设备的 IP 本来就在 serial 里，mDNS 设备从扫描结果里取，只有 USB 设备
    /// 才需要等 adbd 起来后跑 shell。
    fn switch_to_wifi(&mut self, device: &Device) {
        let serial = device.serial.clone();
        let id = self.push_task(format!("adb -s {serial} <切换到 Wi-Fi>"));
        // tcpip 之后还能用的线索，进线程前先算好：
        //   - serial 就是 `ip:port` → IP 直接取 host；
        //   - serial 是 mDNS 服务名 → 从 mDNS 列表里查它现在的 `ip:port`；
        //   - USB 设备 → 都没有，等 adbd 起来后跑 shell 读。
        let known_host = match split_host_port(&serial) {
            Some((host, _)) => Some(host),
            None => mdns_address_of(&serial, &self.mdns)
                .and_then(split_host_port)
                .map(|(host, _)| host),
        };
        let adb = self.adb.clone();
        let (tx, waker) = (self.tx.clone(), self.waker.clone());
        thread::spawn(move || {
            let mut lines = Vec::new();
            // 一、开端口。失败就直接收工，别拿一条没开成端口的设备继续往下试。
            lines.push(format!("$ adb -s {serial} tcpip 5555"));
            let tcpip = adb.tcpip(&serial);
            lines.push(tcpip.text());
            if tcpip.failed() {
                let reason = first_line(&tcpip.text(), "adb tcpip 失败");
                report_wifi(&tx, &waker, id, lines, None, reason);
                return;
            }
            // 二、取 IP。
            let ip = match known_host {
                Some(host) => {
                    lines.push(format!("IP（取自设备地址）：{host}"));
                    Some(host)
                }
                None => {
                    // adbd 刚重启完可能还没起来，读不到就隔 500ms 再试，最多 5 次。
                    let mut found = None;
                    for _ in 0..5 {
                        thread::sleep(Duration::from_millis(500));
                        if let Some(ip) = adb.ip_address(&serial) {
                            found = Some(ip);
                            break;
                        }
                    }
                    match &found {
                        Some(ip) => lines.push(format!("IP：{ip}")),
                        None => {
                            lines.push("没有读到 wlan0 的 IP，确认手机和电脑在同一网络".to_string())
                        }
                    }
                    found
                }
            };
            let Some(ip) = ip else {
                let reason = "没有读到 Wi-Fi IP，确认手机已连上 Wi-Fi".to_string();
                report_wifi(&tx, &waker, id, lines, None, reason);
                return;
            };
            // 三、取端口：读不到 getprop 就按 tcpip 刚设的 5555。
            let port = adb.tcpip_port(&serial).unwrap_or(5555);
            lines.push(format!("端口：{port}"));
            let address = format!("{ip}:{port}");
            // 四、连接：adbd 重启到重新监听要几百毫秒到几秒，connect 多试几次。
            let mut last = String::new();
            let mut ok = false;
            for attempt in 0..8 {
                if attempt > 0 {
                    thread::sleep(Duration::from_millis(700));
                }
                last = adb.connect(&address).text();
                if adb::connect_succeeded(&last) {
                    ok = true;
                    break;
                }
            }
            lines.push(format!("$ adb connect {address}"));
            lines.push(last.clone());
            if ok {
                lines.push(format!("已切到 Wi-Fi：{address}"));
                report_wifi(&tx, &waker, id, lines, Some(address), String::new());
            } else {
                let reason =
                    first_line(&last, format!("连不上 {address}，确认电脑和手机在同一网段"));
                report_wifi(&tx, &waker, id, lines, None, reason);
            }
        });
    }

    fn pair_now(&mut self, host: String, code: String) {
        if host.trim().is_empty() || code.trim().is_empty() {
            self.notice("配对需要 IP:端口 和配对码", true);
            return;
        }
        let id = self.push_task(format!("adb pair {host} {code}"));
        let adb = self.adb.clone();
        let (tx, waker) = (self.tx.clone(), self.waker.clone());
        thread::spawn(move || {
            let outcome = adb.pair(&host, &code);
            let output = if outcome.serial.is_some() {
                format!("{}\n配对成功，现在可以点 Connect 连接", outcome.message)
            } else {
                outcome.message
            };
            let _ = tx.send(Msg::Done {
                id,
                output,
                ok: outcome.ok,
            });
            if let Some(waker) = &waker {
                waker.wake();
            }
        });
    }

    /// 生成一套一次性的服务名与密码，画成二维码，后台等手机扫上来。
    ///
    /// 手机扫到 `WIFI:T:ADB;S:<服务名>;P:<密码>;;` 之后会用这个服务名在局域网广播
    /// `_adb-tls-pairing._tcp`，我们在 `adb mdns services` 里按名字找回来，拿它的
    /// IP:端口跑 `adb pair`，成功后再顺着 `_adb-tls-connect._tcp` 连上去。
    fn start_qr_pairing(&mut self) {
        self.cancel_qr();
        let ticket = qr::Ticket::new();
        let Some(image) = qr::bitmap(&ticket.payload, 6) else {
            self.notice("二维码生成失败", true);
            return;
        };
        self.qr_seq += 1;
        let tag = self.qr_seq;
        let cancel = Arc::new(AtomicBool::new(false));
        self.qr = Some(QrSession {
            tag,
            started: Instant::now(),
            cancel: cancel.clone(),
        });
        // mDNS 已经知道不可用时，先把原因写在状态行上：别让用户对着二维码干等两分钟。
        let status = match &self.mdns_issue {
            Some(issue) if issue.needs_system_fix() => {
                format!("无法自动发现手机：{}", issue.summary())
            }
            _ => "等待手机扫码…".to_string(),
        };
        self.qr_view = Some(QrView {
            image,
            status,
            error: false,
            done: false,
            expires_at: Instant::now() + QR_TTL,
            expired: false,
        });
        self.qr_view_until = None;

        let adb = self.adb.clone();
        let (tx, waker) = (self.tx.clone(), self.waker.clone());
        let service = ticket.service;
        let password = ticket.password;
        thread::spawn(move || {
            let report = |status: Option<String>, done: Option<(bool, String)>| {
                let _ = tx.send(Msg::QrProgress { tag, status, done });
                if let Some(waker) = &waker {
                    waker.wake();
                }
            };

            // 一、等手机扫码后广播配对服务。手机那边扫码到点确定有几十秒延迟，
            // 这边耐心等二维码的整个有效期；但 mDNS 本身坏掉时要立刻认输，
            // 不能空转两分钟 —— 手动配对（`adb pair ip:port 码`）不走 mDNS，随时可用。
            let deadline = Instant::now() + QR_TTL;
            let mut address: Option<String> = None;
            let mut fail_streak = 0usize;
            // 正常 700ms 一次；失败后退到 2 秒，成功一次即复位。
            let mut wait;
            while Instant::now() < deadline {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                match adb.mdns() {
                    Ok(services) => {
                        fail_streak = 0;
                        wait = Duration::from_millis(700);
                        if let Some(found) = services.iter().find(|item| {
                            item.kind.contains("_adb-tls-pairing")
                                && item.instance.starts_with(&service)
                        }) {
                            address = Some(found.address.clone());
                            break;
                        }
                    }
                    Err(err) => {
                        fail_streak += 1;
                        let issue = adb.diagnose_mdns(&err).issue;
                        if qr_should_abort(fail_streak, Some(&issue)) {
                            report(
                                None,
                                Some((
                                    false,
                                    format!(
                                        "无法通过 mDNS 发现手机：{}。请点「改用配对码」，用手机无线调试页上的 IP:端口和 6 位码配对。",
                                        issue.summary()
                                    ),
                                )),
                            );
                            return;
                        }
                        wait = Duration::from_secs(2);
                    }
                }
                thread::sleep(wait);
            }
            let Some(address) = address else {
                // 过期由界面上的倒计时负责提示，这里安静退出。
                return;
            };

            // 二、配对，TLS / SPAKE2 握手交给 adb。
            report(Some(format!("发现手机 {address}，正在配对…")), None);
            let outcome = adb.pair(&address, &password);
            if !outcome.ok {
                report(None, Some((false, outcome.message)));
                return;
            }
            let ip = address
                .rsplit_once(':')
                .map(|(ip, _)| ip.to_string())
                .unwrap_or_else(|| address.clone());

            // 三、等手机把无线调试的连接端口广播出来，再 connect。
            report(Some("配对成功，正在连接…".to_string()), None);
            let deadline = Instant::now() + Duration::from_secs(20);
            let mut target: Option<String> = None;
            while Instant::now() < deadline {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                let prefix = format!("{ip}:");
                if let Ok(services) = adb.mdns() {
                    if let Some(found) = services.iter().find(|item| {
                        item.kind.contains("_adb-tls-connect") && item.address.starts_with(&prefix)
                    }) {
                        target = Some(found.address.clone());
                        break;
                    }
                }
                thread::sleep(Duration::from_millis(600));
            }

            let Some(target) = target else {
                // adb 自己的 mDNS 会自动连已配对的设备，可能列表里已经有了。
                let prefix = format!("{ip}:");
                let (devices, _, _) = adb.list_devices();
                let serial = devices
                    .iter()
                    .find(|device| device.serial.starts_with(&prefix))
                    .map(|device| device.serial.clone());
                report(
                    None,
                    Some(match serial {
                        Some(serial) => (true, format!("配对成功，已连接 {serial}")),
                        None => (
                            false,
                            "配对成功，但没等到无线调试的连接端口。看手机无线调试页上的 IP:端口，用上面的 Connect 连一次。".to_string(),
                        ),
                    }),
                );
                return;
            };

            let out = adb.connect(&target);
            let text = out.text();
            let ok = text.to_lowercase().contains("connected to");
            report(
                None,
                Some(if ok {
                    (true, format!("已配对并连接 {target}"))
                } else {
                    (false, format!("配对成功，连接失败：{text}"))
                }),
            );
        });
    }

    /// 只停后台线程，界面上的东西（[`QrView`]）留着。
    fn stop_qr_worker(&mut self) {
        if let Some(session) = self.qr.take() {
            session.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// 结束当前二维码会话并准备收起对话框：置取消位，让后台线程下一轮就退出。
    ///
    /// 画面（`qr_view`）先留着：弹窗关闭后还要淡出几帧，这几帧内容不能空。
    fn cancel_qr(&mut self) {
        self.stop_qr_worker();
        if self.qr_view.is_some() && self.qr_view_until.is_none() {
            self.qr_view_until = Some(Instant::now() + Duration::from_millis(800));
        }
    }

    fn rename_device(&mut self, serial: &str, name: &str) {
        let id = self.push_task(format!(
            "adb -s {serial} settings put global adb_tools_device_name <{name}>"
        ));
        let adb = self.adb.clone();
        let serial = serial.to_string();
        let key = self
            .connected
            .iter()
            .find(|device| device.serial == serial)
            .map(|device| device.identity_key().to_string())
            .unwrap_or_else(|| serial.clone());
        let name = name.trim().to_string();
        // None 表示清除别名。
        let target: Option<String> = (!name.is_empty()).then_some(name.clone());
        let (tx, waker) = (self.tx.clone(), self.waker.clone());
        let name_for_thread = name.clone();
        let is_clear = name_for_thread.is_empty();
        let key_for_thread = key.clone();
        thread::spawn(move || {
            let ok = if is_clear {
                adb.clear_alias(&serial)
            } else {
                adb.set_alias(&serial, &name_for_thread)
            };
            let reason = if ok {
                format!("已{}设备名", if is_clear { "清除" } else { "设置" })
            } else {
                "设备名写入失败（需要系统允许修改 global 设置）".to_string()
            };
            let _ = tx.send(Msg::RenameDone {
                id,
                ok,
                serial,
                key: key_for_thread,
                name: target,
                reason,
            });
            if let Some(waker) = &waker {
                waker.wake();
            }
        });
    }

    fn resolve_command(&self) -> Option<Resolved> {
        let raw = self.cmd.trim();
        if raw.is_empty() {
            return None;
        }
        let serial = self.selected.clone()?;
        let (first, rest) = match raw.split_once(char::is_whitespace) {
            Some((first, rest)) => (first, rest.trim()),
            None => (raw, ""),
        };
        let words = |text: &str| -> Vec<String> {
            text.split_whitespace()
                .map(|word| word.to_string())
                .collect()
        };

        let resolved = match first.to_lowercase().as_str() {
            "adb" => {
                let mut args = words(rest);
                if !args.iter().any(|arg| arg == "-s") {
                    args.insert(0, serial.clone());
                    args.insert(0, "-s".to_string());
                }
                // `adb usb`（就是当前选中的这台）交给专属动作：成功要刷新列表并给 toast，
                // 和行内「更多 → 关闭 TCP/IP」走同一条路。
                if args.len() == 3
                    && args[0] == "-s"
                    && args[1] == serial
                    && args[2].eq_ignore_ascii_case("usb")
                {
                    return Some(Resolved {
                        display: format!("adb -s {serial} usb"),
                        action: CmdAction::Usb,
                    });
                }
                Resolved {
                    display: format!("adb {}", args.join(" ")),
                    action: CmdAction::Adb(args),
                }
            }
            "shell" => {
                // `shell wm size` / `shell "dumpsys … | grep …"`：`shell` 后面的整段是给
                // 手机端 shell 的，别再拼一层 shell（以前兜底会变成 `shell shell …`）。
                let mut args = vec!["-s".to_string(), serial.clone(), "shell".to_string()];
                if !rest.is_empty() {
                    args.push(rest.to_string());
                }
                Resolved {
                    display: format!("adb {}", args.join(" ")),
                    action: CmdAction::Adb(args),
                }
            }
            "scrcpy" => {
                let extra = words(rest);
                Resolved {
                    display: format!("scrcpy -s {serial} {}", extra.join(" "))
                        .trim_end()
                        .to_string(),
                    action: CmdAction::Scrcpy(extra),
                }
            }
            "install" => {
                let path = rest.trim_matches('"').to_string();
                Resolved {
                    display: format!("adb -s {serial} install -r {path}"),
                    action: CmdAction::Install(path),
                }
            }
            "push" => {
                let path = rest.trim_matches('"').to_string();
                Resolved {
                    display: format!("adb -s {serial} push --sync {path} /sdcard/ADBTools/"),
                    action: CmdAction::Push(path),
                }
            }
            "shizuku" => Resolved {
                display: format!("启动 Shizuku（{serial}）"),
                action: CmdAction::Shizuku,
            },
            "brevent" => Resolved {
                display: format!("启动 Brevent（{serial}）"),
                action: CmdAction::Brevent,
            },
            "tcpip" => Resolved {
                display: format!("adb -s {serial} tcpip 5555"),
                action: CmdAction::Tcpip,
            },
            "usb" => Resolved {
                display: format!("adb -s {serial} usb"),
                action: CmdAction::Usb,
            },
            _ => Resolved {
                display: format!("adb -s {serial} shell {raw}"),
                action: CmdAction::Adb(vec![
                    "-s".to_string(),
                    serial.clone(),
                    "shell".to_string(),
                    raw.to_string(),
                ]),
            },
        };
        Some(resolved)
    }

    fn execute_command(&mut self) {
        if self.selected.is_none() {
            self.notice("先选一台设备", true);
            return;
        }
        let Some(resolved) = self.resolve_command() else {
            self.notice("命令是空的", true);
            return;
        };
        let serial = self.selected.clone().unwrap_or_default();
        let source = self.cmd.trim().to_string();
        let timeout = match resolved.action {
            CmdAction::Install(_) | CmdAction::Push(_) => Duration::from_secs(300),
            _ => Duration::from_secs(120),
        };
        self.run_action(resolved.action, resolved.display, serial, source, timeout);
    }

    /// 按解析好的动作真正跑一遍。`Execute` 和「重跑」都走这里，保证两边行为一致。
    ///
    /// `rerun` 载荷在这里现做：里面带着动作、设备、用户原文和超时，下一次重跑就不用
    /// 再从命令字符串猜一遍。
    fn run_action(
        &mut self,
        action: CmdAction,
        display: String,
        serial: String,
        source: String,
        timeout: Duration,
    ) {
        let rerun = Rerun {
            serial: serial.clone(),
            action: action.clone(),
            source,
            timeout,
        };
        match action {
            CmdAction::Adb(args) => {
                self.run_adb_with(display, args, timeout, Some(rerun));
            }
            CmdAction::Scrcpy(extra) => self.launch_scrcpy(&serial, extra, Some(rerun)),
            CmdAction::Install(path) => {
                if !Path::new(&path).is_file() {
                    self.notice(format!("文件不存在：{path}"), true);
                    return;
                }
                self.run_adb_with(
                    display,
                    vec![
                        "-s".to_string(),
                        serial,
                        "install".to_string(),
                        "-r".to_string(),
                        path,
                    ],
                    timeout,
                    Some(rerun),
                );
            }
            CmdAction::Push(path) => {
                if !Path::new(&path).is_file() {
                    self.notice(format!("文件不存在：{path}"), true);
                    return;
                }
                let id = self.push_task_with(display, Some(rerun));
                let adb = self.adb.clone();
                let (tx, waker) = (self.tx.clone(), self.waker.clone());
                thread::spawn(move || {
                    let out = adb.push(&serial, &path);
                    let _ = tx.send(Msg::Done {
                        id,
                        output: out.text(),
                        ok: !out.failed(),
                    });
                    if let Some(waker) = &waker {
                        waker.wake();
                    }
                });
            }
            CmdAction::Shizuku => {
                let id = self.run_shizuku(&serial);
                self.attach_rerun(id, rerun);
            }
            CmdAction::Brevent => {
                let id = self.run_brevent(&serial);
                self.attach_rerun(id, rerun);
            }
            CmdAction::Tcpip => {
                let id = self.run_tcpip(&serial);
                self.attach_rerun(id, rerun);
            }
            CmdAction::Usb => {
                let id = self.run_usb(&serial);
                self.attach_rerun(id, rerun);
            }
        }
    }

    /// 给已经入列的任务补上重跑载荷（Shizuku / Brevent / tcpip / usb 是先生成任务再拼命令的）。
    fn attach_rerun(&mut self, id: u64, rerun: Rerun) {
        if let Some(task) = self.tasks.iter_mut().find(|task| task.id == id) {
            task.rerun = Some(rerun);
        }
    }

    /// 重跑一条历史命令。设备已经不在线就直接拒绝，免得 adb 报一串难懂的错；
    /// 示例里 `version` / `devices` / `mdns` 这类不挑设备的命令没有 serial，跳过检查。
    fn rerun_task(&mut self, rerun: Rerun, display: String) {
        if !rerun.serial.is_empty() {
            let online = self
                .connected
                .iter()
                .any(|device| device.connected && device.serial == rerun.serial);
            if !online {
                self.notice(format!("{} 已断开，先连上再重跑", rerun.serial), true);
                return;
            }
        }
        self.run_action(
            rerun.action,
            display,
            rerun.serial,
            rerun.source,
            rerun.timeout,
        );
    }

    fn preview_text(&self) -> String {
        if let Some(resolved) = self.resolve_command() {
            resolved.display
        } else if self.selected.is_none() {
            "先选一台设备，再输入命令".to_string()
        } else {
            "例如 pm list packages".to_string()
        }
    }

    // ----------------------------------------------------------------- 界面

    fn apply_theme(&mut self, ui: &mut Ui<'_>) {
        if self.applied_theme != Some(self.cfg.theme) {
            let appearance = match self.cfg.theme {
                ThemeMode::System => Appearance::System,
                ThemeMode::Light => Appearance::Light,
                ThemeMode::Dark => Appearance::Dark,
            };
            ui.set_appearance(appearance);
            self.applied_theme = Some(self.cfg.theme);
        }
    }

    fn header(&mut self, ui: &mut Ui<'_>) {
        let theme = ui.theme();
        ui.row()
            .w_fill()
            .justify_between()
            .items_center()
            .children(|ui| {
                ui.row().gap(8).items_center().children(|ui| {
                    ui.icon(IconName::Smartphone).text_color(theme.accent);
                    ui.heading("ADB Tools");
                    ui.text(format!("v{VERSION}"))
                        .text_sm()
                        .text_color(theme.muted_foreground);
                    if IS_DEBUG {
                        // 两个版本同时开着时一眼看出是哪一个；Release 不加标记，界面保持原样。
                        ui.container(
                            Style::row()
                                .px(6)
                                .py(1)
                                .rounded(theme.radius_sm)
                                .border(1.0, theme.warning),
                        )
                        .children(|ui| {
                            ui.text(BUILD_TAG)
                                .text_sm()
                                .font_bold()
                                .text_color(theme.warning);
                        });
                    }
                    let online = self
                        .connected
                        .iter()
                        .filter(|device| device.connected)
                        .count();
                    ui.text(format!("{online} 台在线"))
                        .text_sm()
                        .text_color(theme.muted_foreground);
                });
                // 三块，两块之间一条竖线：更新徽标 ┆ 环境、右键菜单 ┆ About、退出。
                ui.row().gap(8).items_center().children(|ui| {
                    // 有新版本（或安装包已下好还没装）时在顶栏露一个入口：平时不占位置。
                    if let Some((label, hint)) = self.update_badge() {
                        if ui.button(label).outline().small().tooltip(hint).clicked() {
                            ui.open_dialog("about");
                        }
                        header_divider(ui);
                    }
                    // 两个带状态的入口并成一组，组内贴紧，和右边的导航类入口分开。
                    ui.row().gap(4).items_center().children(|ui| {
                        self.env_chip(ui);
                        self.shell_menu_chip(ui);
                    });
                    header_divider(ui);
                    if ui
                        .button("设置")
                        .icon(IconName::Settings)
                        .ghost()
                        .small()
                        .tooltip("应用设置（mDNS 扫描间隔、关闭行为）")
                        .clicked()
                    {
                        ui.open_dialog("settings");
                    }
                    if ui
                        .button("About")
                        .icon(IconName::Info)
                        .ghost()
                        .small()
                        .clicked()
                    {
                        ui.open_dialog("about");
                    }
                    // 退出只留图标：它不是日常操作，别和 About 抢注意力；tooltip 里说明关窗只是收进托盘。
                    if ui
                        .button("Exit")
                        .icon(IconName::Power)
                        .ghost()
                        .small()
                        .icon_only()
                        .tooltip("退出 ADB Tools（关闭窗口只是收进托盘）")
                        .clicked()
                    {
                        ui.open_dialog("exit");
                    }
                });
            });
        ui.separator();
    }

    /// 顶栏的更新入口：有新版本、或安装包已下好还没装时给 `(文案, tooltip)`，否则 `None`。
    fn update_badge(&self) -> Option<(String, &'static str)> {
        match &self.update {
            UpdateState::Available(release) => Some((
                format!("↑ v{}", release.version),
                "发现新版本，点开 About 下载安装",
            )),
            UpdateState::Ready { version, .. } => {
                Some((format!("↑ v{version}"), "安装包已就绪，点开 About 安装"))
            }
            _ => None,
        }
    }

    /// 顶栏右侧：adb / scrcpy 的就绪状态。
    ///
    /// 状态就写在这条按钮自己身上：都正常是「环境」，缺 adb 变红写「找不到 adb」、缺 scrcpy
    /// 变黄写「scrcpy 未找到」。以前这两句是塞进同一行的独立文本，行宽随状态一跳一跳，
    /// 还会把右边的 About / 退出推着走；现在只有这一条按钮会变宽。
    ///
    /// 两条完整路径在 900px 最小宽度下会把按钮挤出去，所以路径仍然只放在 tooltip 和
    /// 「环境」对话框里。按钮一直在：缺东西时更要点开重新检测。
    fn env_chip(&mut self, ui: &mut Ui<'_>) {
        let theme = ui.theme();
        // 只认 `self.adb` 真正会执行的那个路径：启动时可能解析到内置 exe，之后它被挪走
        // 但 PATH 里还有别的 adb，此时 `which` 有值不代表这台 app 调得动。反过来，
        // 解析结果就是 `adb` 这个名字时，才是真的走 PATH。
        let adb_missing = if self.adb.exe == "adb" {
            which("adb").is_none()
        } else {
            !Path::new(&self.adb.exe).is_file()
        };
        let scrcpy_missing = self.scrcpy_exe.is_none();
        let scrcpy_text = match &self.scrcpy_exe {
            Some(exe) => short_path(exe),
            None => "未找到（投屏不可用）".to_string(),
        };
        let adb_text = if adb_missing {
            "未找到".to_string()
        } else {
            short_path(&self.adb.exe)
        };
        // 检测过就把版本也带上：排查「同名不同版」时这一行最有用。
        let tip = match self.env_versions_tip() {
            Some((client, server)) => {
                let server = server
                    .map(|version| format!(" · server {version}"))
                    .unwrap_or_default();
                format!("adb {client}（{adb_text}）{server} · scrcpy: {scrcpy_text}")
            }
            None => format!("adb: {adb_text} · scrcpy: {scrcpy_text}"),
        };
        // 缺 adb 是硬故障（命令全跑不了），缺 scrcpy 只是投屏不可用：两种严重程度分开着色。
        let (icon, label, tone) = if adb_missing {
            (IconName::Alert, "找不到 adb", Some(theme.danger))
        } else if scrcpy_missing {
            (IconName::Alert, "scrcpy 未找到", Some(theme.warning))
        } else {
            (IconName::Terminal, "环境", None)
        };
        // ghost 按钮的文字色取 `theme.foreground`，所以故障态只在这个控件的作用域里把
        // foreground 换掉，就能让图标和文案一起变色，不必另外挂一个状态点。
        let clicked = match tone {
            Some(color) => {
                let mut tinted = theme;
                tinted.foreground = color;
                ui.with_theme(tinted, |ui| {
                    ui.button(label)
                        .icon(icon)
                        .ghost()
                        .small()
                        .tooltip(tip.clone())
                        .clicked()
                })
            }
            None => ui
                .button(label)
                .icon(icon)
                .ghost()
                .small()
                .tooltip(tip)
                .clicked(),
        };
        if clicked {
            ui.open_dialog("env");
            // 每次打开都重测一次：PATH 和 server 都可能在这中间变过。
            if !self.env_probing {
                self.detect_adb_env();
            }
        }
    }

    /// 顶栏 tooltip 用的版本信息：`(客户端, server)`，没检测过返回 `None`。
    fn env_versions_tip(&self) -> Option<(String, Option<String>)> {
        let report = self.env_report.as_ref()?;
        let client = report
            .active_entry()
            .and_then(|entry| entry.version.as_ref().ok())
            .map(|version| version.label())?;
        let server = match &report.server {
            adb::ServerProbe::Running(status) => status.version.clone(),
            _ => None,
        };
        Some((client, server))
    }

    /// 顶栏右侧的资源管理器右键菜单入口：图标带状态（勾 = 已注册，加号 = 没装），
    /// 点开是管理对话框。没注册不算故障，所以不跟着变色。
    fn shell_menu_chip(&mut self, ui: &mut Ui<'_>) {
        let state = self.shell_menu.get_or_insert_with(shell_menu::status);
        let installed = state.installed();
        let icon = if installed {
            IconName::Check
        } else {
            IconName::PlusCircle
        };
        let tip = if installed {
            "已注册「使用 ADBTools (Rust) 打开」，点击管理"
        } else {
            "在资源管理器右键菜单里添加「使用 ADBTools (Rust) 打开」"
        };
        if ui
            .button("右键菜单")
            .icon(icon)
            .ghost()
            .small()
            .tooltip(tip)
            .clicked()
        {
            self.shell_menu = Some(shell_menu::status());
            ui.open_dialog("shell_menu");
        }
    }

    fn left_pane(&mut self, ui: &mut Ui<'_>, width: f32) {
        let theme = ui.theme();
        // 两个输入框的 response 要留到列表画完：设备行里的「填入」按钮靠它把文字塞进去。
        let mut ip_input = None;
        let mut port_input = None;
        ui.column().w(width).h_fill().gap(8).children(|ui| {
            // 连接栏
            ui.row().w_fill().gap(6).items_center().children(|ui| {
                let input = ui
                    .text_input(&mut self.ip)
                    .placeholder("192.168.1.10 或 ip:端口")
                    .w(220)
                    .mono()
                    .clearable()
                    .response();
                if input.submitted() {
                    self.connect_from_input();
                }
                ip_input = Some(input);
                ui.text(":").text_color(theme.muted_foreground);
                port_input = Some(
                    ui.text_input(&mut self.port)
                        .placeholder("5555")
                        .w(64)
                        .mono()
                        .response(),
                );
                if ui
                    .button("Connect")
                    .primary()
                    .icon(IconName::Link)
                    .clicked()
                {
                    self.connect_from_input();
                }
                if ui
                    .button("Save")
                    .outline()
                    .tooltip("保存到历史设备")
                    .clicked()
                {
                    self.save_current_input();
                }
                if ui
                    .button("Pair")
                    .ghost()
                    .tooltip("Android 11+ 无线调试：手机扫码配对")
                    .clicked()
                {
                    self.pair_ip = self.ip.trim().to_string();
                    self.start_qr_pairing();
                    ui.open_dialog("pair_qr");
                }
            });

            // 在线设备与历史 / mDNS 共用一个滚动区：设备少时历史紧跟着走，
            // 不会被固定高度的设备区推到屏幕下半截去。
            let online: Vec<Device> = self.connected.clone();
            let history = self.history_view();
            let mdns = self.mdns_view();
            ui.container(Style::column().w_fill().h(Sizing::Grow(5.0)))
                .children(|ui| {
                    ui.scroll().fill().children(|ui| {
                        ui.column().w_fill().gap(2).children(|ui| {
                            ui.row()
                                .w_fill()
                                .justify_between()
                                .items_center()
                                .children(|ui| {
                                    ui.text(format!("Devices（{}）", online.len()))
                                        .font_semibold();
                                    ui.row().gap(6).items_center().children(|ui| {
                                        let last_label = self
                                            .last_devices_refreshed
                                            .map(|since| ago_label(since));
                                        let status = if self.refreshing {
                                            Some("刷新中…".to_string())
                                        } else {
                                            last_label.map(|label| format!("上次刷新 {label}"))
                                        };
                                        // 在线设备是本地 adb 列表：再加一个固定时钟读数，
                                        // 上次刷新具体到时分秒，避免「X 分钟前」看不出哪一帧。
                                        let stamp =
                                            self.last_devices_refreshed_at.as_ref().cloned();
                                        if let Some(status) = status {
                                            ui.text(status)
                                                .text_sm()
                                                .text_color(theme.muted_foreground)
                                                .truncate();
                                        }
                                        if let Some(stamp) = stamp {
                                            ui.text(stamp)
                                                .text_sm()
                                                .text_color(theme.muted_foreground);
                                        }
                                        // 当前自动刷新间隔：独立小标签，跟 mDNS 标题口径一致。
                                        // 自动刷新关闭时标签保留置灰，避免误以为仍在按间隔轮询。
                                        let devices_interval_color =
                                            if self.cfg.devices_auto_refresh {
                                                theme.muted_foreground
                                            } else {
                                                theme.muted_foreground.alpha(
                                                    theme.muted_foreground.a
                                                        * theme.disabled_opacity,
                                                )
                                            };
                                        ui.text(format!(
                                            "每 {}",
                                            mdns_interval_label(self.cfg.devices_interval_secs)
                                        ))
                                        .text_sm()
                                        .text_color(devices_interval_color);
                                        if ui
                                            .checkbox(
                                                &mut self.cfg.devices_auto_refresh,
                                                "自动刷新",
                                            )
                                            .changed()
                                        {
                                            store::save(&self.cfg);
                                            // 重新开启时按当前时刻重排下一次轮询，避免放开开关立刻补跑一轮。
                                            self.last_refresh = Instant::now();
                                        }
                                        if ui
                                            .button("")
                                            .ghost()
                                            .small()
                                            .icon(IconName::Refresh)
                                            .icon_only()
                                            .tooltip("立即刷新")
                                            .clicked()
                                        {
                                            self.refresh(true);
                                        }
                                    });
                                });
                            if online.is_empty() {
                                ui.text(
                                    "没有发现设备。检查 USB 调试，或用上面的 Connect 连无线设备。",
                                )
                                .text_sm()
                                .text_color(theme.muted_foreground);
                            }
                            for device in &online {
                                self.device_row(ui, device);
                            }

                            ui.separator();
                            // 局域网自动发现的设备单独一块，右上角刷新只影响这一块。
                            ui.row()
                                .w_fill()
                                .justify_between()
                                .items_center()
                                .children(|ui| {
                                    ui.text(format!("Local（mDNS）（{}）", mdns.len()))
                                        .font_semibold();
                                    ui.row().gap(6).items_center().children(|ui| {
                                        // 状态文字统一以「上次刷新 X 前」打头：这一行要
                                        // truncate，放前面才不会被先截掉，也一眼看出列表多旧。
                                        let ago = self.mdns_refreshed_at.map(ago_label);
                                        let ago_text = if self.scanning {
                                            Some(match &ago {
                                                Some(ago) => format!("扫描中… · 上次 {ago}"),
                                                None => "扫描中…".to_string(),
                                            })
                                        } else {
                                            ago.map(|label| format!("上次 {label}"))
                                        };
                                        // 发现汇总（或失败原因）单独放最后，不跟距今一起被截断。
                                        let summary = if let Some(note) = &self.mdns_note {
                                            Some(note.clone())
                                        } else if self.mdns_scanned {
                                            // 数字按过滤后的列表算：连上的设备不再占一行，
                                            // 这里跟着变 0，不会和标题里的条数打架。
                                            let found = mdns.len();
                                            // 探活没过的单列个数：条目还留着（标注不隐藏），
                                            // 但先在标题里说清有几条可能是旧地址。
                                            let dead = mdns
                                                .iter()
                                                .filter(|device| {
                                                    self.mdns_alive.get(&device.serial)
                                                        == Some(&false)
                                                })
                                                .count();
                                            Some(if dead > 0 {
                                                format!("发现 {found} 台 · {dead} 个未响应")
                                            } else {
                                                format!("发现 {found} 台")
                                            })
                                        } else {
                                            None
                                        };
                                        if let Some(text) = ago_text {
                                            ui.text(text)
                                                .text_sm()
                                                .text_color(theme.muted_foreground)
                                                .truncate();
                                        }
                                        // 固定时钟读数：在「X 前」后面补一个 HH:MM:SS，看出是哪一帧。
                                        if let Some(stamp) = &self.mdns_refreshed_at_clock {
                                            ui.text(stamp.as_str())
                                                .text_sm()
                                                .text_color(theme.muted_foreground);
                                        }
                                        // 当前自动扫描间隔：独立小标签，不跟状态文字一起被截断。
                                        // 自动扫描关闭时标签保留置灰，避免误以为仍在按间隔轮询。
                                        let mdns_interval_color = if self.cfg.mdns_auto_refresh {
                                            theme.muted_foreground
                                        } else {
                                            theme.muted_foreground.alpha(
                                                theme.muted_foreground.a * theme.disabled_opacity,
                                            )
                                        };
                                        ui.text(format!(
                                            "每 {}",
                                            mdns_interval_label(self.cfg.mdns_interval_secs)
                                        ))
                                        .text_sm()
                                        .text_color(mdns_interval_color);
                                        if let Some(summary) = summary {
                                            ui.text(summary)
                                                .text_sm()
                                                .text_color(theme.muted_foreground);
                                        }
                                        if self.mdns_issue.is_some()
                                            && ui
                                                .button("排查")
                                                .ghost()
                                                .small()
                                                .tooltip("看 mDNS 不可用的原因")
                                                .clicked()
                                        {
                                            ui.open_dialog("mdns_help");
                                        }
                                        if ui
                                            .checkbox(&mut self.cfg.mdns_auto_refresh, "自动扫描")
                                            .changed()
                                        {
                                            store::save(&self.cfg);
                                            // 重新开启时按当前失败状态与配置间隔重排下一次扫描。
                                            self.mdns_next_scan = Instant::now()
                                                + scan_interval(
                                                    self.mdns_fail_streak,
                                                    self.cfg.mdns_interval_secs,
                                                );
                                        }
                                        if ui
                                            .button("")
                                            .ghost()
                                            .small()
                                            .icon(IconName::Refresh)
                                            .icon_only()
                                            .tooltip("重新扫描局域网无线调试设备")
                                            .disabled(self.scanning)
                                            .clicked()
                                        {
                                            self.scan_mdns(true);
                                        }
                                    });
                                });
                            if mdns.is_empty() {
                                // 列表为空有三种原因：mDNS 坏了、真的没扫到、扫到的都连上了。
                                let hint = if self.mdns_issue.is_some() {
                                    "mDNS 不可用，点上面的「排查」看原因；也可以直接用手动配对"
                                } else if self.mdns.is_empty() {
                                    "没发现开启无线调试的设备，点右上角刷新重扫"
                                } else {
                                    "发现的设备都已经连接"
                                };
                                ui.text(hint).text_sm().text_color(theme.muted_foreground);
                            }
                            for device in &mdns {
                                self.device_row(ui, device);
                            }

                            ui.separator();
                            ui.text(format!("Previously connected（{}）", history.len()))
                                .font_semibold();
                            if !history.is_empty() {
                                ui.text("历史记录只保存地址，点 Connect 连上后才能操作")
                                    .text_sm()
                                    .text_color(theme.muted_foreground);
                            }
                            for device in &history {
                                self.device_row(ui, device);
                            }
                            if history.is_empty() {
                                ui.text("连过一次的无线设备会出现在这里")
                                    .text_sm()
                                    .text_color(theme.muted_foreground);
                            }
                        });
                    });
                });

            // 设备行点了「填入」：把 IP / 端口塞回上面两个框，光标落到 IP 末尾，
            // 改完直接 Connect。必须在这一帧做——输入框刚画过，response 还有效。
            // 只走 replace_text：输入框自己会把内容写回 self.ip / self.port，
            // 先赋值再 replace 会把整段插进去两遍。
            if let Some((ip, port)) = self.fill_pending.take() {
                if let (Some(ip_resp), Some(port_resp)) = (ip_input, port_input) {
                    let ip_len = self.ip.len();
                    let port_len = self.port.len();
                    ui.replace_text(&ip_resp, 0..ip_len, &ip);
                    ui.replace_text(&port_resp, 0..port_len, &port);
                    ui.focus(&ip_resp);
                }
            }

            self.selected_panel(ui);
        });
    }

    fn device_row(&mut self, ui: &mut Ui<'_>, device: &Device) {
        let theme = ui.theme();
        let selected = self.selected.as_deref() == Some(device.serial.as_str());
        let online = device.connected && device.state == DevState::Device;
        let background = if selected {
            theme.selection
        } else {
            theme.background.alpha(0.0)
        };
        let serial = device.serial.clone();
        let is_history = device.origin == Origin::History;
        let is_mdns = device.origin == Origin::Mdns;
        // mDNS 条目是否已有一台同机处于已连接状态。
        let mdns_linked = is_mdns && self.mdns_is_connected(device);
        // mDNS 条目的探活结论：只有「探过且没通」才标。还没探完（查不到）不标，
        // 免得刚刷新那一瞬整列闪一下警告。
        let mdns_dead = is_mdns && self.mdns_alive.get(&device.serial) == Some(&false);
        // 历史行对应的在线 transport：同机以 USB 或 mDNS 形式在线时这条地址仍列着，
        // 副标题后面标出当前是怎么连着的（同机 `ip:port` 在线时这条已被过滤掉）。
        let history_linked = is_history && self.history_link(device).is_some();
        let history_link_wireless = history_linked
            && self
                .history_link(device)
                .map(|link| adb::is_mdns_service_serial(&link.serial))
                .unwrap_or(false);
        let history_note = if !history_linked {
            None
        } else if history_link_wireless {
            Some("已连接（无线）")
        } else {
            Some("已连接（USB）")
        };
        // 只有在线设备能选中：历史记录和 mDNS 只是地址，选中了也没有可执行的操作。
        let selectable = online;
        // 行内按钮被点过就记一笔，避免「点 Scrcpy 顺手把选中取消了」。
        let acted = Cell::new(false);

        let (_, response) = ui
            .container(Style::row())
            .style(
                Style::row()
                    .w_fill()
                    .items_center()
                    .gap(8)
                    .p(6)
                    .rounded(theme.radius_sm)
                    .bg(background),
            )
            // 鼠标滑过整行高亮；已选中的行保持 selection 底色，不再叠 muted。
            .hover(|s| if selected { s } else { s.bg(theme.muted) })
            .children_with_response(|ui| {
                let icon = if device.wifi {
                    IconName::Wifi
                } else {
                    IconName::Usb
                };
                ui.icon(icon).text_color(if online {
                    theme.accent
                } else {
                    theme.muted_foreground
                });
                ui.column().w(Sizing::Grow(1.0)).gap(1).children(|ui| {
                    // mDNS 是离线发现项，没有品牌型号、也没读手机侧自定义名；第一行默认
                    // 显示 ip:port，本地缓存命中别名或历史原始名时跟在地址后面。
                    let title = if is_mdns {
                        self.mdns_display_name(device)
                    } else {
                        device.display_name()
                    };
                    ui.text(title).text_sm().font_medium().truncate();
                    let sub = if is_history {
                        format!("{} · {}", device.serial, last_seen_text(device.last_seen))
                    } else if is_mdns {
                        // 第二行带上服务实例名：mDNS 行第一行只有地址，重名服务（adb 给的
                        // ` (2)` 后缀）不写出来就分不清是哪一条。实例名原样展示，方便和
                        // `adb mdns services` 的输出对照；比较归一时才去后缀。
                        let instance = device.device.trim();
                        if instance.is_empty() {
                            "mDNS 自动发现".to_string()
                        } else {
                            format!("mDNS 自动发现 · {instance}")
                        }
                    } else if online {
                        device.serial.clone()
                    } else {
                        format!("{} · {}", device.serial, device.state.label())
                    };
                    // mDNS 条目探活没过就挂在副标题后面：标注但不隐藏，用户可能想强连，
                    // 或者刷新重扫；端口标成 warning 色，一眼能从实例名里分出来。
                    ui.row().w_fill().items_center().gap(6).children(|ui| {
                        ui.text(sub)
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .truncate();
                        if mdns_linked {
                            ui.text("已连接").text_sm().text_color(theme.accent);
                        }
                        // 历史行：同机以 USB / mDNS 形式在线时标注连接方式，
                        // 免得以为这条没连上、又或者以为它和 Devices 里那行没关系。
                        if let Some(note) = history_note {
                            ui.text(note).text_sm().text_color(theme.accent);
                        }
                        if mdns_dead {
                            ui.icon(IconName::Warning).text_color(theme.warning);
                            ui.text("端口未响应").text_sm().text_color(theme.warning);
                        }
                    });
                });

                // 右侧按钮按「无线设置 → 投屏 → 断开 → 更多」排。
                // 断开只对网络设备有意义；历史 / mDNS 行的 serial 同样带端口，要排掉。
                // 掉线（offline）的无线设备也留着断开，先断开再重连是常规操作。
                let show_disconnect = device.wifi && !is_history && !is_mdns;
                // 两个无线按钮给所有在线设备，USB 和 Wi-Fi 连着都给：Wi-Fi 连着时
                // 也可能要重开端口（adbd 重启后重新监听），或者把不稳定的 mDNS
                // 连接换成固定的 ip:5555。显示规则和 Flutter 版保持一致。
                if online {
                    if ui
                        .button("TCP/IP")
                        .ghost()
                        .small()
                        .tooltip("开启无线调试端口 5555")
                        .clicked()
                    {
                        acted.set(true);
                        self.run_tcpip(&serial);
                    }
                    if ui
                        .button("Wi-Fi")
                        .ghost()
                        .small()
                        .tooltip("重开 5555 端口并连接到当前 Wi-Fi")
                        .clicked()
                    {
                        acted.set(true);
                        self.switch_to_wifi(device);
                    }
                }
                if online
                    && ui
                        .button("Scrcpy")
                        .outline()
                        .small()
                        .icon(IconName::PlaySquare)
                        .clicked()
                {
                    acted.set(true);
                    self.launch_scrcpy(&serial, Vec::new(), None);
                }
                if show_disconnect
                    && ui
                        .button("")
                        .ghost()
                        .small()
                        .icon(IconName::Unlink)
                        .icon_only()
                        .danger()
                        .tooltip("断开连接")
                        .clicked()
                {
                    acted.set(true);
                    self.disconnect_device(&serial);
                }
                if online {
                    let more = ui
                        .button("")
                        .ghost()
                        .small()
                        .icon(IconName::PlusCircle)
                        .icon_only()
                        .tooltip("更多")
                        .response();
                    acted.set(acted.get() || more.clicked());
                    ui.popover(&more).children(|ui| {
                        if ui.menu_item("重命名设备").clicked() {
                            acted.set(true);
                            self.rename_serial = Some(serial.clone());
                            // 没有自定义名时，框里填入设备真实名，方便在它基础上改。
                            self.rename_buf = device.display_name();
                            ui.open_dialog("rename");
                            ui.close_popover();
                        }
                        if ui.menu_item("启动 Shizuku").clicked() {
                            acted.set(true);
                            self.run_shizuku(&serial);
                            ui.close_popover();
                        }
                        if ui.menu_item("启动 Brevent").clicked() {
                            acted.set(true);
                            self.run_brevent(&serial);
                            ui.close_popover();
                        }
                        // 关掉 5555：adbd 退回 USB 模式。不弹确认框，结果看 Output 区与 toast；
                        // 无线连着的设备这一下会直接掉线，是预期行为。
                        if ui.menu_item("关闭 TCP/IP").clicked() {
                            acted.set(true);
                            self.run_usb(&serial);
                            ui.close_popover();
                        }
                    });
                }
                if !online {
                    if is_history || is_mdns {
                        // 历史 / mDNS 行只有地址，给一个把 IP 和端口填回顶部输入框的入口，
                        // 想换端口或改地址接着就要用那两格。
                        if let Some((host, port)) = split_host_port(&serial) {
                            if ui
                                .button("")
                                .ghost()
                                .small()
                                .icon(IconName::ArrowUpRight)
                                .icon_only()
                                .tooltip("填入顶部输入框")
                                .clicked()
                            {
                                acted.set(true);
                                self.fill_pending = Some((host, port));
                            }
                        }
                        // 行内 Connect 照常保留：USB 在着也能直接 `adb connect ip:port`
                        // 切到无线（同机 mDNS 在线时则换成固定地址），成功后 Devices
                        // 那边收敛成 `ip:port` 一条，这条随之自动隐藏。
                        let connect_button = ui.button("Connect").outline().small();
                        let connect_button = if history_link_wireless {
                            connect_button.tooltip("同机已通过无线调试连着，点此改连这个固定地址")
                        } else if history_linked {
                            connect_button.tooltip("USB 已连接，点此走 Wi-Fi 连接该地址")
                        } else {
                            connect_button
                        };
                        if connect_button.clicked() {
                            acted.set(true);
                            self.connect_host(&serial);
                        }
                        if is_history
                            && ui
                                .button("")
                                .ghost()
                                .small()
                                .icon(IconName::Trash)
                                .icon_only()
                                .tooltip("从历史里删除")
                                .clicked()
                        {
                            acted.set(true);
                            self.remove_history(&serial);
                        }
                    } else {
                        ui.text(device.state.label())
                            .text_sm()
                            .text_color(theme.muted_foreground);
                    }
                }
            });

        // 在线（已连接）设备行右键弹出常用命令菜单：需要设备的命令以这台行设备为目标，
        // 不依赖全局选中；不需要设备的全局命令照常列出。每条给「执行」和「填入输入框」。
        // 已知限制（cpui 0.2.1）：行内普通按钮与 close_popover 都不会让右键菜单自动收起，
        // 详见 docs/features.md「设备行右键菜单关闭限制」；顶部先挂一条说明，点完需手动关。
        if online {
            ui.context_menu(&response).children(|ui| {
                // 复制放最上面：纯文本搬运、零副作用，最常用也最安全。
                // 条目按设备形态生成（见 copy_entries），取不到值的直接不出现。
                // 全是纯菜单项，选中后 chosen 会冒泡到整条菜单链，点完自动收起，
                // 不受下面「命令 + 填入」两按钮布局那个关闭限制影响。
                ui.submenu("复制").children(|ui| {
                    for entry in copy_entries(device) {
                        if ui
                            .menu_item(entry.label)
                            .tooltip(entry.value.clone())
                            .clicked()
                        {
                            ui.copy_text(&entry.value);
                            self.notice(entry.toast, false);
                        }
                    }
                });
                // 快捷操作：最常用，单独成二级菜单，全是设备操作，以这一行设备为目标；
                // 纯菜单项被选中时 cpui 会把 chosen 冒泡到整条菜单链，点完自动收起。
                ui.submenu("手机快捷操作").children(|ui| {
                    for action in phone_actions() {
                        if ui
                            .menu_item(action.name.clone())
                            .tooltip(action.args.clone())
                            .clicked()
                        {
                            self.run_phone_action(action, Some(&serial));
                        }
                    }
                });
                ui.menu_separator();
                ui.text("常用命令 · 点填入选中本机，点完需手动关闭")
                    .text_sm()
                    .text_color(theme.muted_foreground);
                for example in command_examples() {
                    ui.row()
                        .w_fill()
                        .items_center()
                        .justify_between()
                        .gap(4)
                        .children(|ui| {
                            let item = ui.menu_item(elide(&example.args, 40));
                            if item.tooltip(example.args.clone()).clicked() {
                                self.run_example_on(example, Some(&serial));
                                ui.close_popover();
                            }
                            if ui
                                .button("填入")
                                .ghost()
                                .small()
                                .tooltip("填入输入框，改完再跑")
                                .clicked()
                            {
                                self.cmd = example.args.clone();
                                self.selected = Some(serial.clone());
                                self.focus_command = true;
                                ui.close_popover();
                            }
                        });
                }
            });
        }

        // 探活没过的行给一句解释：这条多半是 mDNS 缓存里的旧地址，别让人以为设备坏了。
        if mdns_dead {
            ui.tooltip(
                &response,
                "mDNS 记的端口没响应，多半是旧地址：点右上角刷新重扫，或直接 Connect 试一次",
            );
        }

        // 可选中行给手型，其余保持箭头：从上面滑下来时手型不会残留。
        if selectable {
            if response.hovered() {
                ui.set_cursor(CursorIcon::Pointer);
            }
            // 点行内按钮不算选中操作；只有点空白/文字区才切换选中，再点一次取消。
            if response.clicked() && !acted.get() {
                self.selected = if selected { None } else { Some(serial) };
            }
        } else if response.hovered() {
            ui.set_cursor(CursorIcon::Default);
        }
    }

    fn selected_panel(&mut self, ui: &mut Ui<'_>) {
        let theme = ui.theme();
        ui.container(
            Style::column()
                .w_fill()
                .h(Sizing::Grow(4.0))
                .gap(6)
                .p(10)
                .bg(theme.surface)
                .rounded(theme.radius)
                .border(1.0, theme.border),
        )
        .children(|ui| {
            let selected = self.selected_device();
            // 安装 / 推送都要目标设备；没选中时按钮留在原位变灰，而不是整排消失。
            let has_device = selected
                .as_ref()
                .is_some_and(|device| device.connected && device.state == DevState::Device);
            // 顶行：左是当前设备，右是这台设备上的操作。没选中设备时按钮留在原位变灰。
            ui.row()
                .w_fill()
                .justify_between()
                .items_center()
                .children(|ui| {
                    match &selected {
                        Some(device) => {
                            ui.column().gap(1).children(|ui| {
                                ui.text(device.display_name()).font_semibold().truncate();
                                ui.text(format!("{} · {}", device.serial, device.state.label()))
                                    .text_sm()
                                    .text_color(theme.muted_foreground)
                                    .truncate();
                            });
                        }
                        None => {
                            ui.text("未选择设备，点上面列表里的设备行")
                                .text_sm()
                                .text_color(theme.muted_foreground);
                        }
                    }
                    // 从左到右按「加文件 → 选 APK → 推送 → 安装」排，主操作最右。
                    ui.row().gap(6).items_center().children(|ui| {
                        if ui
                            .button("Add Files")
                            .ghost()
                            .small()
                            .tooltip("只加入列表，不推送；推送点右边的 Push")
                            .clicked()
                        {
                            // 单纯加文件：不设 push_after_pick，选完只入列。
                            ui.show_file_dialog("push", FileDialog::open_files().title("选择文件"));
                        }
                        if ui
                            .button("Pick APK")
                            .outline()
                            .small()
                            .icon(IconName::FilePlus)
                            .disabled(!has_device)
                            .tooltip("选择 APK 并安装")
                            .clicked()
                        {
                            self.install_after_pick = true;
                            ui.show_file_dialog(
                                "apk",
                                FileDialog::open_files()
                                    .title("选择 APK")
                                    .filter("Android 安装包", &["apk"]),
                            );
                        }
                        if ui
                            .button("Push")
                            .outline()
                            .small()
                            .icon(IconName::Upload)
                            .disabled(!has_device)
                            .tooltip("把列表里的文件推到 /sdcard/ADBTools/")
                            .clicked()
                        {
                            self.push_files();
                        }
                        if ui
                            .button("Install")
                            .primary()
                            .small()
                            .icon(IconName::UploadLine)
                            .disabled(!has_device)
                            .tooltip("安装列表里的 APK")
                            .clicked()
                        {
                            self.install_files();
                        }
                    });
                });
            if selected.is_some() {
                ui.separator();
            }

            ui.row()
                .w_fill()
                .justify_between()
                .items_center()
                .children(|ui| {
                    ui.text(format!("Files（{}）", self.files.len()))
                        .text_sm()
                        .text_color(theme.muted_foreground);
                    if !self.files.is_empty() && ui.button("Clear").ghost().small().clicked() {
                        self.files.clear();
                    }
                });

            let hovering = ui.files_hovering();
            ui.container(
                Style::column()
                    .w_fill()
                    .h(Sizing::Grow(1.0))
                    .p(8)
                    .gap(2)
                    .bg(if hovering {
                        theme.muted
                    } else {
                        theme.background
                    })
                    .rounded(theme.radius_sm)
                    .border(1.0, if hovering { theme.accent } else { theme.border }),
            )
            .children(|ui| {
                let files = self.files.clone();
                if files.is_empty() {
                    // 空列表只有中间这块可点：四周留白只接拖放，免得想拖文件进来时
                    // 一点就弹出文件选择框。
                    ui.container(
                        Style::column()
                            .w_fill()
                            .h_fill()
                            .justify_center()
                            .items_center(),
                    )
                    .children(|ui| {
                        let (_, hint) = ui
                            .container(
                                Style::column()
                                    .items_center()
                                    .gap(4)
                                    .px(18)
                                    .py(12)
                                    .rounded(theme.radius_sm)
                                    .border(1.0, theme.border),
                            )
                            .children_with_response(|ui| {
                                ui.icon(IconName::FolderOpen)
                                    .text_color(theme.muted_foreground);
                                ui.text("点击这里添加文件")
                                    .text_sm()
                                    .text_color(theme.muted_foreground);
                                ui.text("或把 APK / 任意文件拖进这个框")
                                    .text_sm()
                                    .text_color(theme.muted_foreground);
                            });
                        if hint.hovered() {
                            ui.set_cursor(CursorIcon::Pointer);
                        }
                        if hint.clicked() {
                            ui.show_file_dialog("push", FileDialog::open_files().title("选择文件"));
                        }
                    });
                    return;
                }
                ui.scroll().fill().children(|ui| {
                    ui.column().w_fill().gap(1).children(|ui| {
                        for (index, file) in files.iter().enumerate() {
                            let name = file_name(file);
                            let full = file.display().to_string();
                            ui.row().w_fill().items_center().gap(6).children(|ui| {
                                // 名称一行、完整路径一行：路径多半比框宽，截断后靠 tooltip 兜底。
                                ui.column().w(Sizing::Grow(1.0)).children(|ui| {
                                    ui.text(&name).text_sm().font_medium().w_fill().truncate();
                                    ui.text(&full)
                                        .text_sm()
                                        .mono()
                                        .w_fill()
                                        .truncate()
                                        .text_color(theme.muted_foreground)
                                        .tooltip(full.clone());
                                });
                                if ui
                                    .button("")
                                    .ghost()
                                    .small()
                                    .icon(IconName::Trash)
                                    .icon_only()
                                    .tooltip("从列表移除")
                                    .clicked()
                                {
                                    self.files.remove(index);
                                }
                            });
                        }
                    });
                });
            });

            let dropped: Vec<PathBuf> = ui.dropped_files().to_vec();
            if !dropped.is_empty() {
                self.add_files(dropped);
            }
        });
    }

    fn right_pane(&mut self, ui: &mut Ui<'_>, width: f32) {
        let theme = ui.theme();
        ui.column().w(width).h_fill().gap(8).children(|ui| {
            ui.row()
                .w_fill()
                .justify_between()
                .items_center()
                .children(|ui| {
                    ui.text("Scrcpy Options").font_semibold();
                    if ui.segmented(&mut self.cfg.theme).small().children(|group| {
                        group.item(ThemeMode::System, "System");
                        group.item(ThemeMode::Light, "Light");
                        group.item(ThemeMode::Dark, "Dark");
                    }) {
                        store::save(&self.cfg);
                    }
                });

            ui.container(
                Style::column()
                    .w_fill()
                    .gap(6)
                    .p(10)
                    .bg(theme.surface)
                    .rounded(theme.radius)
                    .border(1.0, theme.border),
            )
            .children(|ui| {
                ui.row().w_fill().items_center().gap(8).children(|ui| {
                    ui.text("Bit rate")
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .w(60);
                    if ui
                        .select(&mut self.cfg.scrcpy.bitrate, ScrcpyOptions::BITRATES)
                        .w(120)
                        .changed()
                    {
                        store::save(&self.cfg);
                    }
                });
                ui.row().w_fill().items_center().gap(8).children(|ui| {
                    ui.text("Keyboard")
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .w(60);
                    if ui
                        .select(&mut self.cfg.scrcpy.keyboard, KeyboardMode::MODES)
                        .w(140)
                        .tooltip("--keyboard：电脑键盘输入发给手机的方式。SDK 走系统接口（默认）；UHID / AOA 模拟实体键盘，需先在手机「设置 → 系统 → 语言和输入法 → 物理键盘」配好布局，AOA 仅 USB 可用；Disabled 不发送键盘输入")
                        .changed()
                    {
                        store::save(&self.cfg);
                    }
                });
                ui.row().w_fill().gap(14).flex_wrap().children(|ui| {
                    if ui
                        .checkbox(&mut self.cfg.scrcpy.turn_screen_off, "Turn screen off")
                        .changed()
                    {
                        store::save(&self.cfg);
                    }
                    if ui
                        .checkbox(&mut self.cfg.scrcpy.show_touches, "Show touches")
                        .changed()
                    {
                        store::save(&self.cfg);
                    }
                    if ui
                        .checkbox(&mut self.cfg.scrcpy.stay_awake, "Stay awake")
                        .changed()
                    {
                        store::save(&self.cfg);
                    }
                });
            });

            ui.text("Command").font_semibold();
            ui.container(
                Style::column()
                    .w_fill()
                    .gap(6)
                    .p(10)
                    .bg(theme.surface)
                    .rounded(theme.radius)
                    .border(1.0, theme.border),
            )
            .children(|ui| {
                let hints = self.hints();
                let mut accept: Option<usize> = None;
                // 有候选时先把上/下/回车/Tab/Esc 抢过来，别让输入框和 Execute 吃掉。
                if !hints.is_empty() {
                    let last = hints.len() - 1;
                    if ui.take_key(Key::Down) {
                        self.hint_pick = (self.hint_pick + 1).min(last);
                    }
                    if ui.take_key(Key::Up) {
                        self.hint_pick = self.hint_pick.saturating_sub(1);
                    }
                    if ui.take_key(Key::Escape) {
                        self.hint_hidden = Some(self.cmd.clone());
                    }
                    if ui.take_key(Key::Enter) || ui.take_key(Key::Tab) {
                        accept = Some(self.hint_pick.min(last));
                    }
                }
                let input = ui
                    .textarea(&mut self.cmd)
                    .multiline(2)
                    .mono()
                    .w_fill()
                    .placeholder("adb shell pm list packages")
                    .response();
                if input.submitted() {
                    self.execute_command();
                }
                if std::mem::take(&mut self.focus_command) {
                    // 直接把整段替换成同样的内容，光标会跟补全一样落到末尾，可以接着往下敲。
                    let text = self.cmd.clone();
                    let range = 0..text.len();
                    ui.replace_text(&input, range, &text);
                    ui.focus(&input);
                }
                // cpui 里按 Esc 会把焦点从输入框上清掉，把它当成「收起候选」；
                // 但点候选的一瞬间也会失焦，所以延迟一点再收起，别把点击吞了。
                if input.focused() {
                    self.blur_since = None;
                } else if self.blur_since.is_none() {
                    self.blur_since = Some(Instant::now());
                }
                if !hints.is_empty() {
                    accept = accept.or_else(|| self.hint_list(ui, &hints));
                }
                if let Some(index) = accept {
                    // 走 cpui 的替换接口，光标会自动落到末尾，接着往下敲就行。
                    let text = autocomplete::apply(&self.cmd, &hints[index]);
                    let range = 0..self.cmd.len();
                    ui.replace_text(&input, range, &text);
                    // 鼠标点候选会把焦点送到窗口上，补回输入框才好接着打字。
                    ui.focus(&input);
                    self.hint_hidden = Some(text);
                    self.hint_pick = 0;
                    // 让下一帧立刻重画，候选列表跟着收起。
                    ui.request_repaint();
                }
                ui.text(self.preview_text())
                    .text_sm()
                    .mono()
                    .text_color(theme.muted_foreground)
                    .w_fill()
                    .truncate();
                ui.row()
                    .w_fill()
                    .justify_between()
                    .items_center()
                    .children(|ui| {
                        ui.row().gap(6).items_center().children(|ui| {
                            let examples = ui
                                .button("Examples")
                                .ghost()
                                .small()
                                .tooltip("常用命令，点一条直接执行")
                                .response();
                            ui.popover(&examples).children(|ui| {
                                self.examples_popup(ui);
                            });
                            let actions = ui
                                .button("Actions")
                                .ghost()
                                .small()
                                .tooltip("手机快捷操作：唤醒屏幕、返回、音量等，点一条直接执行")
                                .response();
                            ui.popover(&actions).children(|ui| {
                                self.actions_popup(ui);
                            });
                        });
                        ui.row().gap(6).items_center().children(|ui| {
                            if ui
                                .button("Show Devices")
                                .outline()
                                .small()
                                .icon(IconName::Refresh)
                                .clicked()
                            {
                                self.refresh(true);
                            }
                            if ui
                                .button("Execute")
                                .primary()
                                .small()
                                .icon(IconName::Play)
                                .disabled(self.selected.is_none())
                                .clicked()
                            {
                                self.execute_command();
                            }
                            if ui
                                .button("Clear")
                                .ghost()
                                .small()
                                .tooltip("清空输入框")
                                .disabled(self.cmd.is_empty())
                                .clicked()
                            {
                                let len = self.cmd.len();
                                ui.replace_text(&input, 0..len, "");
                                self.cmd.clear();
                                ui.focus(&input);
                            }
                        });
                    });
            });

            ui.row()
                .w_fill()
                .justify_between()
                .items_center()
                .children(|ui| {
                    ui.text(format!("Output（{}）", self.tasks.len()))
                        .font_semibold();
                    ui.row().gap(8).items_center().children(|ui| {
                        if self
                            .tasks
                            .iter()
                            .any(|task| task.status == TaskStatus::Running)
                        {
                            ui.text("运行中…")
                                .text_sm()
                                .text_color(theme.muted_foreground);
                        }
                        // 列表按时间正序（最早一条在最上面），所以「顶部」是最早，「底部」是最新。
                        if ui
                            .button("")
                            .ghost()
                            .small()
                            .icon(IconName::ArrowUp)
                            .icon_only()
                            .tooltip("滚动到顶部（最早一条）")
                            .disabled(self.tasks.is_empty())
                            .clicked()
                        {
                            self.output_jump = Some(OutputJump::Top);
                        }
                        if ui
                            .button("")
                            .ghost()
                            .small()
                            .icon(IconName::ArrowDown)
                            .icon_only()
                            .tooltip("滚到底部（最新一条）")
                            .disabled(self.tasks.is_empty())
                            .clicked()
                        {
                            self.output_jump = Some(OutputJump::Bottom);
                        }
                        if ui
                            .button("Clear")
                            .ghost()
                            .small()
                            .tooltip("清空输出列表")
                            .disabled(self.tasks.is_empty())
                            .clicked()
                        {
                            self.tasks.clear();
                        }
                    });
                });
            // 滚动区的 response 要留着给标题行那两下用：cpui 的滚动状态挂在 scroll 自己身上，
            // 外框的 response 不是同一个 id。
            let mut output_scroll = None;
            ui.container(
                Style::column()
                    .w_fill()
                    .h(Sizing::Grow(1.0))
                    .p(8)
                    .bg(theme.background)
                    .rounded(theme.radius)
                    .border(1.0, theme.border),
            )
            .children(|ui| {
                let tasks = self.tasks.clone();
                if tasks.is_empty() {
                    ui.text("命令输出会出现在这里")
                        .text_sm()
                        .text_color(theme.muted_foreground);
                }
                // 贴着底部时才跟着新内容走（像聊天/日志）：本来就停在底部的话，新任务是
                // 跟到底的；翻上去看旧结果就不打扰，等自己滚回底部再接着跟。滚动区首次
                // 出现直接落在末尾，所以打开就是最新一条。
                let (_, area) = ui
                    .scroll()
                    .fill()
                    .stick_to_end()
                    .children_with_response(|ui| {
                        // 组内紧、组间松：命令和它自己的输出还是一条（task_view 里 gap 2）。
                        // 任务之间的空白主要来自输出底部的 pb(20)（见 task_view），这里只补一小段，
                        // 合起来 28，输出再长也能一眼分出下一条命令从哪开始。
                        ui.column().w_fill().gap(8).children(|ui| {
                            for task in tasks.iter() {
                                self.task_view(ui, task);
                            }
                        });
                    });
                output_scroll = Some(area);
            });

            // 等滚动区建好当帧再跳：标题行那两个按钮点的是一头，新命令入列则是跟到底。
            // 按钮是用户当帧显式点的，优先；`output_follow` 不管走哪支都清掉，免得下一帧再拽一次。
            if let Some(area) = output_scroll {
                let follow = std::mem::take(&mut self.output_follow);
                match self.output_jump.take() {
                    Some(OutputJump::Top) => ui.set_scroll_offset(&area, 0),
                    Some(OutputJump::Bottom) => ui.scroll_to_end(&area),
                    None if follow => ui.scroll_to_end(&area),
                    None => {}
                }
            }
        });
    }

    /// 当前输入对应的补全候选；刚按过 Esc 或刚接受过候选就先不弹。
    fn hints(&mut self) -> Vec<Suggestion> {
        // 输入框没焦点（比如刚按了 Esc）就收起候选；给点缓冲，别吞掉点候选的那一下。
        if self
            .blur_since
            .is_some_and(|since| since.elapsed() > Duration::from_millis(150))
        {
            // 是 Esc 收起的：把这一份输入的候选压住，接着敲字时自然重新提示。
            if !self.cmd.is_empty() {
                self.hint_hidden = Some(self.cmd.clone());
            }
            return Vec::new();
        }
        if self.hint_hidden.as_deref() == Some(self.cmd.as_str()) {
            return Vec::new();
        }
        let packages = self
            .selected
            .as_ref()
            .and_then(|serial| self.packages.get(serial))
            .cloned()
            .unwrap_or_default();
        let hints = autocomplete::suggest(&self.cmd, &packages);
        if self.hint_pick >= hints.len() {
            self.hint_pick = 0;
        }
        hints
    }

    /// 候选列表：命令行 + 说明，最多露 6 行，可滚动、可点。返回被点中的下标。
    fn hint_list(&mut self, ui: &mut Ui<'_>, hints: &[Suggestion]) -> Option<usize> {
        let theme = ui.theme();
        let pick = self.hint_pick.min(hints.len().saturating_sub(1));
        let mut chosen = None;
        ui.container(
            Style::column()
                .w_fill()
                .gap(4)
                .p(4)
                .bg(theme.background)
                .rounded(theme.radius_sm)
                .border(1.0, theme.border),
        )
        .children(|ui| {
            let rows = hints.len().min(5) as f32;
            // 命令候选是两行（命令 + 说明），包名/权限只有一行，行高跟着收一收。
            let row_h = if hints[0].desc.is_empty() { 28.0 } else { 40.0 };
            ui.scroll().w_fill().h(rows * row_h).children(|ui| {
                ui.column().w_fill().gap(2).children(|ui| {
                    for (index, hint) in hints.iter().enumerate() {
                        let (_, response) = ui
                            .container(
                                Style::column()
                                    .w_fill()
                                    .items_start()
                                    .gap(1)
                                    .px(6)
                                    .py(4)
                                    .rounded(theme.radius_sm)
                                    .bg(if index == pick {
                                        theme.selection
                                    } else {
                                        theme.background.alpha(0.0)
                                    }),
                            )
                            .children_with_response(|ui| {
                                ui.text(&hint.text).text_sm().mono().w_fill().truncate();
                                if !hint.desc.is_empty() {
                                    ui.text(&hint.desc)
                                        .text_sm()
                                        .text_color(theme.muted_foreground)
                                        .w_fill()
                                        .truncate();
                                }
                            });
                        if response.clicked() {
                            chosen = Some(index);
                        }
                    }
                });
            });
            ui.row()
                .w_fill()
                .justify_between()
                .items_center()
                .children(|ui| {
                    ui.text(format!("{} 条 {} 候选", hints.len(), hints[0].kind.label()))
                        .text_sm()
                        .text_color(theme.muted_foreground);
                    ui.text("上下键选择 · Tab/Enter 补全 · Esc 收起")
                        .text_sm()
                        .text_color(theme.muted_foreground);
                });
        });
        chosen
    }

    fn task_view(&mut self, ui: &mut Ui<'_>, task: &CmdTask) {
        let theme = ui.theme();
        let (mark, color) = match task.status {
            TaskStatus::Running => ("›", theme.accent),
            TaskStatus::Ok => ("✓", theme.success),
            TaskStatus::Failed => ("✗", theme.danger),
        };
        let locked = task.status == TaskStatus::Running;
        let repeatable = task.rerun.is_some() && !locked;
        let mut do_copy = false;
        let mut do_copy_out = false;
        let mut do_view = false;
        let mut do_fill = false;
        let mut do_rerun = false;
        ui.column().w_fill().gap(2).children(|ui| {
            ui.row().w_fill().gap(6).items_start().children(|ui| {
                ui.text(mark).text_color(color).font_bold();
                ui.text(&task.cmd)
                    .text_sm()
                    .mono()
                    .text_color(theme.foreground)
                    .w_fill()
                    .selectable();
                // 五个操作按钮贴着命令右边，和 Flutter 版一一对应。命令已经 w_fill，
                // 按钮只占固定宽度，长命令还是照常折行。
                ui.row().gap(2).items_center().children(|ui| {
                    let why = if locked {
                        "这条命令还在跑，等它结束"
                    } else {
                        "这条不是从命令框执行的"
                    };
                    let has_output = !task.output.trim().is_empty();
                    do_copy = ui
                        .button("")
                        .ghost()
                        .small()
                        .icon(IconName::Copy)
                        .icon_only()
                        .tooltip("复制命令")
                        .clicked();
                    do_copy_out = ui
                        .button("")
                        .ghost()
                        .small()
                        .icon(IconName::Copy)
                        .icon_only()
                        .disabled(!has_output)
                        .tooltip(if has_output {
                            "复制输出"
                        } else {
                            "输出为空，没有可复制的内容"
                        })
                        .clicked();
                    do_view = ui
                        .button("")
                        .ghost()
                        .small()
                        .icon(IconName::FileText)
                        .icon_only()
                        .tooltip("查看完整输出")
                        .clicked();
                    do_fill = ui
                        .button("")
                        .ghost()
                        .small()
                        .icon(IconName::Upload)
                        .icon_only()
                        .disabled(!repeatable)
                        .tooltip(if repeatable {
                            "填入输入框，改完再执行"
                        } else {
                            why
                        })
                        .clicked();
                    do_rerun = ui
                        .button("")
                        .ghost()
                        .small()
                        .icon(IconName::Repeat)
                        .icon_only()
                        .disabled(!repeatable)
                        .tooltip(if repeatable {
                            "重新执行这条命令"
                        } else {
                            why
                        })
                        .clicked();
                });
            });
            // 命令和它自己的输出之间拉一条满宽横线，和 Flutter 版的 Divider(height: 1.0) 对齐：
            // 输出一长，一眼就能分出哪一行是命令、下面是它的输出。照 Flutter 版的做法固定在命令行
            // 下面，输出为空（还在跑、或本来没输出）也照画，每条任务的版式保持一致。
            ui.separator();
            // 输出块常驻：没输出也把底下那 20 占住，空输出（含还在跑）的任务到下一条的间距
            // 和有输出的一致（20 + 外层 gap 8 = 28），最后一条也不贴面板底边。
            ui.container(Style::column().w_fill().pb(20))
                .children(|ui| {
                    if task.output.trim().is_empty() {
                        return;
                    }
                    ui.text(&task.output)
                        .text_sm()
                        .mono()
                        .text_color(theme.muted_foreground)
                        .w_fill()
                        .selectable();
                });
        });
        if do_copy {
            ui.copy_text(&task.cmd);
            self.notice("已复制命令", false);
        }
        if do_copy_out {
            ui.copy_text(&task.output);
            self.notice("已复制输出", false);
        }
        if do_view {
            self.output_dialog = Some((task.cmd.clone(), task.output.clone()));
            ui.open_dialog("output");
        }
        if do_fill || do_rerun {
            if let Some(rerun) = task.rerun.clone() {
                if do_fill {
                    self.cmd = rerun.source.clone();
                    self.focus_command = true;
                }
                if do_rerun {
                    if is_dangerous(&task.cmd) {
                        self.pending_rerun = Some((task.cmd.clone(), rerun));
                        ui.open_dialog("rerun");
                    } else {
                        self.rerun_task(rerun, task.cmd.clone());
                    }
                }
            }
        }
    }

    fn examples_popup(&mut self, ui: &mut Ui<'_>) {
        let has_device = self.selected.is_some();
        ui.scroll().h(280).w(460).children(|ui| {
            ui.column().w_fill().gap(1).children(|ui| {
                for example in command_examples() {
                    let blocked = example.need_device && !has_device;
                    ui.row()
                        .w_fill()
                        .items_center()
                        .justify_between()
                        .gap(4)
                        .children(|ui| {
                            let run = ui
                                .button(elide(&example.args, 56))
                                .link()
                                .small()
                                .disabled(blocked)
                                .tooltip(if blocked {
                                    format!("先选一台设备\n{}", example.args)
                                } else {
                                    example.args.clone()
                                });
                            if run.clicked() {
                                self.run_example(example);
                                ui.close_popover();
                            }
                            if ui
                                .button("填入")
                                .ghost()
                                .small()
                                .tooltip("填入输入框，改完再跑")
                                .clicked()
                            {
                                self.cmd = example.args.clone();
                                self.focus_command = true;
                                ui.close_popover();
                            }
                        });
                }
            });
        });
    }

    /// 在指定设备上执行一条手机快捷操作；`target_serial` 为 `None` 时沿用当前选中设备。
    fn run_phone_action(&mut self, action: &PhoneAction, target_serial: Option<&str>) {
        // 复用示例的执行链路：构造 need_device 的 Example，补 -s、带 Rerun，
        // 输出区那条照样能「填入 / 重跑」。
        self.run_example_on(
            &Example {
                args: action.args.clone(),
                need_device: true,
            },
            target_serial,
        );
    }

    /// Actions 弹层：手机快捷操作（assets/phone_actions.json，和常用命令分开存放）。
    /// 按钮显示中文名，tooltip 给完整命令；点名称直接在选中设备上执行，行尾「填入」
    /// 把命令原文放进输入框。全部需要设备，未选中时置灰。
    fn actions_popup(&mut self, ui: &mut Ui<'_>) {
        let has_device = self.selected.is_some();
        ui.scroll().h(280).w(360).children(|ui| {
            ui.column().w_fill().gap(1).children(|ui| {
                for action in phone_actions() {
                    ui.row()
                        .w_fill()
                        .items_center()
                        .justify_between()
                        .gap(4)
                        .children(|ui| {
                            let run = ui
                                .button(action.name.clone())
                                .link()
                                .small()
                                .disabled(!has_device)
                                .tooltip(if has_device {
                                    action.args.clone()
                                } else {
                                    format!("先选一台设备\n{}", action.args)
                                });
                            if run.clicked() {
                                self.run_phone_action(action, None);
                                ui.close_popover();
                            }
                            if ui
                                .button("填入")
                                .ghost()
                                .small()
                                .tooltip("填入输入框，改完再跑")
                                .clicked()
                            {
                                self.cmd = action.args.clone();
                                self.focus_command = true;
                                ui.close_popover();
                            }
                        });
                }
            });
        });
    }

    /// 点示例直接执行，规则照 Flutter 版：去掉开头的 `adb`；`shell` 后面的整段作为一个
    /// 参数（`adb shell "dumpsys ... | grep ..."` 才是手机端要跑的东西）；只有需要设备的
    /// 命令才补 `-s <serial>`。
    ///
    /// 和命令框执行一样带上 [`Rerun`]，否则输出区那条的「填入 / 重跑」会是灰的。
    fn run_example(&mut self, example: &Example) {
        self.run_example_on(example, None);
    }

    /// 在指定设备上跑示例命令：显式传 `target_serial` 时（如从某台设备行的右键菜单）
    /// 直接以它为目标，不要求全局先选中；未传则沿用当前选中设备。
    fn run_example_on(&mut self, example: &Example, target_serial: Option<&str>) {
        let serial = if example.need_device {
            target_serial
                .map(str::to_string)
                .or_else(|| self.selected.clone())
                .unwrap_or_default()
        } else {
            String::new()
        };
        if example.need_device && serial.is_empty() {
            self.notice("先选一台设备", true);
            return;
        }
        let args = example_args(
            &example.args,
            if example.need_device {
                Some(serial.as_str())
            } else {
                None
            },
        );
        if args.is_empty() {
            return;
        }
        let display = format!("adb {}", args.join(" "));
        let timeout = Duration::from_secs(120);
        let rerun = Rerun {
            serial,
            action: CmdAction::Adb(args.clone()),
            // 回填用整行 `adb …`：示例里的 `version` / `devices` 这样再执行一次还是原命令，
            // 不会被输入框当成 `shell version` 补上 `-s`。
            source: display.clone(),
            timeout,
        };
        self.run_adb_with(display, args, timeout, Some(rerun));
    }

    fn dialogs(&mut self, ui: &mut Ui<'_>) {
        // 二维码配对。画面先克隆出来，闭包里就不借 self 了。
        let qr_view = self.qr_view.clone();
        let mdns_issue = self.mdns_issue.clone();
        let mut qr_regen = false;
        let mut qr_use_code = false;
        let mut qr_close = false;
        ui.dialog("pair_qr")
            .title("配对：扫描二维码")
            .children(|ui| {
                let theme = ui.theme();
                match &qr_view {
                    Some(view) => {
                        ui.text("手机：设置 → 开发者选项 → 无线调试 → 使用二维码配对设备")
                            .text_sm()
                            .text_color(theme.muted_foreground);
                        if view.expired {
                            ui.row().w_fill().justify_center().children(|ui| {
                                ui.text("二维码已过期")
                                    .font_semibold()
                                    .text_color(theme.warning);
                            });
                        } else {
                            ui.row().w_fill().justify_center().children(|ui| {
                                ui.image(&view.image);
                            });
                        }
                        // 状态一行，右边挂上剩余时间。
                        let left = Instant::now();
                        let remaining = view.expires_at.saturating_duration_since(left);
                        let countdown = format!(
                            "{}:{:02}",
                            remaining.as_secs() / 60,
                            remaining.as_secs() % 60
                        );
                        ui.row()
                            .w_fill()
                            .justify_between()
                            .items_center()
                            .children(|ui| {
                                ui.text(&view.status).text_sm().text_color(if view.error {
                                    theme.danger
                                } else if view.done {
                                    theme.success
                                } else if view.expired {
                                    theme.warning
                                } else {
                                    theme.muted_foreground
                                });
                                if !view.done && !view.expired {
                                    ui.text(countdown)
                                        .text_sm()
                                        .mono()
                                        .text_color(if remaining.as_secs() <= 20 {
                                            theme.danger
                                        } else {
                                            theme.muted_foreground
                                        })
                                        .tooltip("二维码剩余有效时间");
                                }
                            });
                    }
                    None => {
                        ui.text("二维码已经失效，重新生成一张")
                            .text_sm()
                            .text_color(theme.muted_foreground);
                    }
                }
                if let Some(issue) = &mdns_issue {
                    // mDNS 坏掉时扫码这条路注定等不到：把原因摆出来，主按钮直接换成手动配对。
                    ui.text(format!(
                        "mDNS 不可用（{}）：建议直接改用配对码",
                        issue.summary()
                    ))
                    .text_sm()
                    .text_color(theme.warning);
                }
                let finished = qr_view.as_ref().is_some_and(|view| view.done);
                ui.row().w_fill().gap(8).justify_end().children(|ui| {
                    if mdns_issue.is_some() {
                        if ui.button("改用配对码").primary().clicked() {
                            qr_use_code = true;
                        }
                        if ui.button("Cancel").outline().clicked() {
                            qr_close = true;
                        }
                    } else {
                        if ui.button("Cancel").outline().clicked() {
                            qr_close = true;
                        }
                        if ui.button("改用配对码").ghost().clicked() {
                            qr_use_code = true;
                        }
                    }
                    if !finished && ui.button("重新生成").outline().clicked() {
                        qr_regen = true;
                    }
                    if finished && ui.button("完成").primary().clicked() {
                        qr_close = true;
                    }
                });
            });
        if qr_regen {
            self.start_qr_pairing();
            ui.open_dialog("pair_qr");
        } else if qr_use_code {
            self.cancel_qr();
            ui.close_dialog("pair_qr");
            // 手动配对要先有手机地址：输入框空着就填上面那台，省一次复制。
            if self.pair_ip.trim().is_empty() {
                self.pair_ip = self.ip.trim().to_string();
            }
            ui.open_dialog("pair");
        } else if qr_close {
            self.cancel_qr();
            ui.close_dialog("pair_qr");
        }

        let mut pair_now = false;
        ui.dialog("pair").title("Pair with device").children(|ui| {
            let theme = ui.theme();
            ui.text("Android 11+：设置 → 无线调试 → 使用配对码配对")
                .text_sm()
                .text_color(theme.muted_foreground);
            // 这条路不经过 mDNS：Bonjour 停了、adb 的 mDNS 后端卡死，也只有它能配对成功。
            ui.text("adb pair 不走 mDNS，mDNS 不可用时用这个")
                .text_sm()
                .text_color(theme.muted_foreground);
            ui.text_input(&mut self.pair_ip)
                .placeholder("192.168.1.10:37123")
                .mono()
                .w_fill();
            ui.text_input(&mut self.pair_code)
                .placeholder("6 位配对码")
                .mono()
                .w_fill();
            ui.row().w_fill().gap(8).justify_end().children(|ui| {
                if ui.button("Cancel").outline().clicked() {
                    ui.close_dialog("pair");
                }
                if ui.button("Pair").primary().clicked() {
                    pair_now = true;
                    ui.close_dialog("pair");
                }
            });
        });
        if pair_now {
            let host = self.pair_ip.clone();
            let code = self.pair_code.clone();
            self.pair_now(host, code);
        }

        // mDNS 排查：只读展示诊断结果，命令让用户自己复制执行。
        let diag = self.mdns_diag.clone();
        let mut copy_mdns_cmds = false;
        let mut ask_restart = false;
        ui.dialog("mdns_help").title("mDNS 排查").children(|ui| {
            let theme = ui.theme();
            match &diag {
                Some(diag) => {
                    ui.text(format!("结论：{}", diag.issue.summary()))
                        .text_sm()
                        .text_color(theme.warning);
                    ui.text(format!(
                        "后端 {} · mdns_enabled {} · Bonjour {}",
                        diag.status.mdns_backend.as_deref().unwrap_or("未知"),
                        match diag.status.mdns_enabled {
                            Some(true) => "true",
                            Some(false) => "false",
                            None => "未知",
                        },
                        diag.bonjour.label()
                    ))
                    .text_sm()
                    .mono()
                    .text_color(theme.muted_foreground);
                }
                None => {
                    ui.text("还没抓到诊断信息：先点一次刷新，再回来看这里")
                        .text_sm()
                        .text_color(theme.muted_foreground);
                }
            }
            ui.text("下面几行需要你自己在终端里执行（程序不会替你改系统服务）")
                .text_sm()
                .text_color(theme.muted_foreground);
            ui.text(MDNS_HELP_COMMANDS)
                .text_sm()
                .mono()
                .w_fill()
                .selectable();
            let restart_helps = diag
                .as_ref()
                .map(|diag| !diag.issue.needs_system_fix())
                .unwrap_or(true);
            ui.row().w_fill().gap(8).justify_end().children(|ui| {
                if ui.button("关闭").outline().clicked() {
                    ui.close_dialog("mdns_help");
                }
                if ui.button("复制命令").ghost().icon(IconName::Copy).clicked() {
                    copy_mdns_cmds = true;
                }
                if ui
                    .button("重启 adb server")
                    .primary()
                    .disabled(!restart_helps)
                    .tooltip(if restart_helps {
                        "会断开当前无线连接，重连一次即可"
                    } else {
                        "这类原因重启 server 也没用，先按上面的命令处理"
                    })
                    .clicked()
                {
                    ask_restart = true;
                }
            });
        });
        if copy_mdns_cmds {
            ui.copy_text(MDNS_HELP_COMMANDS);
            self.notice("已复制排查命令", false);
        }
        if ask_restart {
            ui.open_dialog("mdns_restart");
        }

        let mut restart_now = false;
        ui.dialog("mdns_restart")
            .title("重启 adb server？")
            .children(|ui| {
                let theme = ui.theme();
                ui.text("会断开当前所有无线连接，重新 connect 一次即可。mDNS 后端是 server 里的单例，只有重建 server 才会重连。")
                    .text_sm()
                    .text_color(theme.muted_foreground);
                ui.row().w_fill().gap(8).justify_end().children(|ui| {
                    if ui.button("Cancel").outline().clicked() {
                        ui.close_dialog("mdns_restart");
                    }
                    if ui.button("重启").primary().clicked() {
                        restart_now = true;
                        ui.close_dialog("mdns_restart");
                    }
                });
            });
        if restart_now {
            self.restart_adb_server();
        }

        let mut rename_now = false;
        ui.dialog("rename").title("Rename device").children(|ui| {
            let theme = ui.theme();
            // 常驻说明：名字写在手机 global 设置里，换电脑也能读回来；下方同时显示当前设备名。
            ui.text("名字写在手机的 global 设置里，换电脑也能读回来")
                .text_sm()
                .text_color(theme.muted_foreground);
            // 常驻展示原始设备名（品牌 + 型号 / serial），不跟随别名。
            let current = self
                .connected
                .iter()
                .find(|device| Some(&device.serial) == self.rename_serial.as_ref())
                .or_else(|| {
                    self.cfg
                        .history
                        .iter()
                        .find(|device| Some(&device.serial) == self.rename_serial.as_ref())
                })
                .map(|device| device.real_name())
                .unwrap_or_else(|| "未选择设备".to_string());
            ui.text_input(&mut self.rename_buf)
                .placeholder("例如 主力机")
                .w_fill()
                .autofocus();
            ui.text(format!("原始设备：{current}"))
                .text_sm()
                .text_color(theme.muted_foreground);
            ui.row().w_fill().gap(8).justify_end().children(|ui| {
                if ui.button("Cancel").outline().clicked() {
                    ui.close_dialog("rename");
                }
                if ui.button("Save").primary().clicked() {
                    rename_now = true;
                    ui.close_dialog("rename");
                }
            });
        });
        if rename_now {
            if let Some(serial) = self.rename_serial.clone() {
                let name = self.rename_buf.clone();
                self.rename_device(&serial, &name);
            }
        }

        // 「查看完整输出」：内容在关闭后仍然留着，等淡出动画走完（同 `qr_view`）。
        let output_view = self.output_dialog.clone();
        let mut copy_cmd = false;
        let mut copy_out = false;
        ui.dialog("output").title("完整输出").children(|ui| {
            let theme = ui.theme();
            match &output_view {
                Some((cmd, output)) => {
                    ui.text(cmd.clone()).text_sm().mono().w_fill().selectable();
                    ui.separator();
                    let body = if output.trim().is_empty() {
                        "(no output)"
                    } else {
                        output.as_str()
                    };
                    ui.scroll().w(560).h(340).children(|ui| {
                        ui.text(body)
                            .text_sm()
                            .mono()
                            .text_color(theme.muted_foreground)
                            .w_fill()
                            .selectable();
                    });
                }
                None => {
                    ui.text("没有内容")
                        .text_sm()
                        .text_color(theme.muted_foreground);
                }
            }
            let has_cmd = output_view.is_some();
            let has_output = output_view
                .as_ref()
                .map(|(_, out)| !out.trim().is_empty())
                .unwrap_or(false);
            ui.row().w_fill().justify_between().children(|ui| {
                ui.row().gap(8).items_center().children(|ui| {
                    copy_cmd = ui
                        .button("复制命令")
                        .ghost()
                        .icon(IconName::Copy)
                        .disabled(!has_cmd)
                        .clicked();
                    copy_out = ui
                        .button("复制输出")
                        .ghost()
                        .icon(IconName::Copy)
                        .disabled(!has_output)
                        .clicked();
                });
                if ui.button("Close").outline().clicked() {
                    ui.close_dialog("output");
                }
            });
        });
        if let Some((cmd, output)) = &output_view {
            if copy_cmd {
                ui.copy_text(cmd);
                self.notice("已复制命令", false);
            }
            if copy_out && !output.trim().is_empty() {
                ui.copy_text(output.as_str());
                self.notice("已复制输出", false);
            }
        }

        // 高危命令重跑前确认。
        let pending = self.pending_rerun.clone();
        let mut run_now = false;
        let mut cancel_now = false;
        ui.dialog("rerun")
            .title("重新执行这条命令？")
            .children(|ui| {
                let theme = ui.theme();
                match &pending {
                    Some((cmd, _)) => {
                        ui.text(cmd.clone()).text_sm().mono().w_fill().selectable();
                        ui.text(
                            "这条命令会改动设备上的东西（装包 / 推文件 / 卸载 / 清数据 / 删除）",
                        )
                        .text_sm()
                        .text_color(theme.muted_foreground);
                    }
                    None => {
                        ui.text("这条命令已经不在了")
                            .text_sm()
                            .text_color(theme.muted_foreground);
                    }
                }
                ui.row().w_fill().gap(8).justify_end().children(|ui| {
                    if ui.button("Cancel").outline().clicked() {
                        cancel_now = true;
                    }
                    if ui.button("Run").primary().clicked() {
                        run_now = true;
                    }
                });
            });
        if cancel_now {
            self.pending_rerun = None;
            ui.close_dialog("rerun");
        }
        if run_now {
            if let Some((display, rerun)) = self.pending_rerun.take() {
                self.rerun_task(rerun, display);
            }
            ui.close_dialog("rerun");
        }

        let menu = shell_menu::current();
        let menu_exe = shell_menu::exe_path();
        let menu_state = self
            .shell_menu
            .clone()
            .unwrap_or(shell_menu::State::Missing);
        // 菜单名称展示注册表里的真值——老版本装过的文案可能和当前 build 不一样，界面照实显示。
        let registered_label = menu_state.label().map(str::to_string);
        let menu_label = registered_label
            .clone()
            .unwrap_or_else(|| menu.label.to_string());
        let mut menu_install = false;
        let mut menu_remove = false;
        ui.dialog("shell_menu").title("右键菜单").children(|ui| {
            let theme = ui.theme();
            ui.text("在资源管理器里右键任意文件，多一项「使用 ADBTools (Rust) 打开」")
                .text_sm()
                .text_color(theme.muted_foreground);
            for (label, value) in [
                ("当前构建", menu.mode.to_string()),
                ("菜单名称", menu_label.clone()),
                ("作用范围", "所有文件 (*)".to_string()),
            ] {
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.text(label)
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .w(64);
                    ui.text(value).text_sm().mono();
                });
            }
            if let Some(registered) = &registered_label {
                if registered.as_str() != menu.label {
                    ui.text(format!(
                        "注册表里写的是「{registered}」，和当前版本不一样，点下面的「更新」刷新"
                    ))
                    .text_sm()
                    .text_color(theme.warning);
                }
            }
            // 路径太长，对话框一行放不下：标签自己一行，值另起一行铺满宽度折行显示，
            // 既不截断也能选中复制。
            for (label, value) in [("EXE 路径", menu_exe.clone()), ("注册表", menu.reg_path())]
            {
                ui.text(label).text_sm().text_color(theme.muted_foreground);
                ui.text(value).text_sm().mono().w_fill().selectable();
            }
            let stale = menu_state.stale(&menu_exe);
            if menu_state.installed() {
                let (text, color) = if stale {
                    ("⚠ 已注册的路径和当前 EXE 不一致，建议更新", theme.warning)
                } else {
                    ("✓ 右键菜单已正确注册", theme.success)
                };
                ui.text(text).text_sm().text_color(color);
                if let shell_menu::State::Installed {
                    path: Some(path), ..
                } = &menu_state
                {
                    if stale {
                        ui.text("已注册的 EXE")
                            .text_sm()
                            .text_color(theme.muted_foreground);
                        ui.text(path.clone())
                            .text_sm()
                            .mono()
                            .w_fill()
                            .selectable()
                            .text_color(theme.muted_foreground);
                    }
                }
            } else {
                ui.text("右键菜单还没注册，点下面的「安装」添加").text_sm();
            }
            ui.row().w_fill().gap(8).justify_end().children(|ui| {
                if ui.button("Close").outline().clicked() {
                    ui.close_dialog("shell_menu");
                }
                if menu_state.installed() {
                    if ui
                        .button(if stale { "更新" } else { "重新注册" })
                        .outline()
                        .clicked()
                    {
                        menu_install = true;
                        ui.close_dialog("shell_menu");
                    }
                    if ui.button("移除").danger().clicked() {
                        menu_remove = true;
                        ui.close_dialog("shell_menu");
                    }
                } else if ui.button("安装").primary().clicked() {
                    menu_install = true;
                    ui.close_dialog("shell_menu");
                }
            });
        });
        if menu_install {
            let result = shell_menu::install();
            self.shell_menu = Some(shell_menu::status());
            let error = result.is_err();
            self.notice(
                match &result {
                    Ok(()) => "右键菜单已安装".to_string(),
                    Err(reason) => format!("安装失败：{reason}"),
                },
                error,
            );
        }
        if menu_remove {
            let result = shell_menu::uninstall();
            self.shell_menu = Some(shell_menu::status());
            let error = result.is_err();
            self.notice(
                match &result {
                    Ok(()) => "右键菜单已移除".to_string(),
                    Err(reason) => format!("移除失败：{reason}"),
                },
                error,
            );
        }

        // 顶栏「环境」按钮点开的：adb 环境检测（版本 / 来源 / 切换）、scrcpy 路径。
        let adb_exe = self.adb.exe.clone();
        let scrcpy_exe = self.scrcpy_exe.clone();
        let report = self.env_report.clone();
        let probing = self.env_probing;
        // 单选的值就是候选路径，空串代表「自动」。配置里写的路径已经被删掉时回落到「自动」，
        // 免得界面上选中一条根本用不上的路径；只有用户真的点了圆点才切换（认 changed）。
        let configured = self.cfg.adb_path.trim().to_string();
        let mut chosen = if configured.is_empty() || Path::new(&configured).is_file() {
            configured
        } else {
            String::new()
        };
        let mut env_redetect = false;
        let mut env_switch: Option<String> = None;
        let mut env_reveal: Option<String> = None;
        ui.dialog("env").title("环境").children(|ui| {
            let theme = ui.theme();

            // ———— adb 环境检测 ————
            ui.row().w_fill().items_center().justify_between().children(|ui| {
                ui.text("adb 环境检测").font_medium();
                if probing {
                    ui.row().gap(6).items_center().children(|ui| {
                        ui.spinner();
                        ui.text("检测中…")
                            .text_sm()
                            .text_color(theme.muted_foreground);
                    });
                }
            });

            // 当前使用：哪条路径、跑出来什么版本。
            let active_version = report
                .as_ref()
                .and_then(|report| report.active_entry())
                .map(|entry| entry.version.clone());
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                ui.text("当前使用")
                    .text_sm()
                    .text_color(theme.muted_foreground);
                match &active_version {
                    Some(Ok(version)) => {
                        ui.text(version.label())
                            .text_sm()
                            .font_medium()
                            .text_color(theme.success);
                    }
                    Some(Err(err)) => {
                        ui.text(format!("无法运行：{err}"))
                            .text_sm()
                            .text_color(theme.danger);
                    }
                    None => {
                        ui.text(if probing { "正在读版本…" } else { "版本未知" })
                            .text_sm()
                            .text_color(theme.muted_foreground);
                    }
                }
            });
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                ui.text(adb_exe.clone())
                    .text_sm()
                    .mono()
                    .w_fill()
                    .selectable();
                if Path::new(&adb_exe).is_file()
                    && ui
                        .button("")
                        .ghost()
                        .small()
                        .icon(IconName::FolderOpen)
                        .icon_only()
                        .tooltip("在文件夹中打开")
                        .clicked()
                {
                    env_reveal = Some(adb_exe.clone());
                }
            });
            if adb_exe.eq_ignore_ascii_case("adb") {
                ui.text("PATH 里也没有 adb，设备相关功能不可用")
                    .text_sm()
                    .text_color(theme.danger);
            }

            // 正在运行的 server：端口通不通、版本、mDNS 后端。
            let endpoint = report.as_ref().map(|report| report.endpoint_label());
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                ui.text("adb server")
                    .text_sm()
                    .text_color(theme.muted_foreground);
                match (report.as_ref().map(|report| &report.server), &endpoint) {
                    (Some(adb::ServerProbe::Running(status)), Some(endpoint)) => {
                        let version = status.version.as_deref().unwrap_or("未知");
                        ui.text(format!("运行中 · 版本 {version} · {endpoint}"))
                            .text_sm()
                            .text_color(theme.success);
                    }
                    (Some(adb::ServerProbe::NotRunning), Some(endpoint)) => {
                        ui.text(format!("未运行（{endpoint}；下一条 adb 命令会自动启动）"))
                            .text_sm()
                            .text_color(theme.muted_foreground);
                    }
                    (Some(adb::ServerProbe::Failed(err)), Some(endpoint)) => {
                        ui.text(format!("{endpoint} 通着，但查不到版本：{err}"))
                            .text_sm()
                            .text_color(theme.warning);
                    }
                    (Some(_), None) | (None, _) => {
                        ui.text(if probing { "正在查询…" } else { "未知" })
                            .text_sm()
                            .text_color(theme.muted_foreground);
                    }
                }
            });
            if let Some(report) = &report {
                if let adb::ServerProbe::Running(status) = &report.server {
                    // server 自己报的 exe 路径：排查「换过 adb 但 server 还是老的」最直接。
                    if let Some(exe) = &status.executable {
                        ui.row().w_fill().gap(8).items_center().children(|ui| {
                            ui.text(format!("server 程序 {exe}"))
                                .text_sm()
                                .mono()
                                .w_fill()
                                .selectable()
                                .text_color(theme.muted_foreground);
                            if Path::new(exe).is_file()
                                && ui
                                    .button("")
                                    .ghost()
                                    .small()
                                    .icon(IconName::FolderOpen)
                                    .icon_only()
                                    .tooltip("在文件夹中打开")
                                    .clicked()
                            {
                                env_reveal = Some(exe.clone());
                            }
                        });
                    }
                    let backend = status.mdns_backend.as_deref().unwrap_or("未知");
                    let usb = status.usb_backend.as_deref().unwrap_or("未知");
                    let enabled = match status.mdns_enabled {
                        Some(true) => "true",
                        Some(false) => "false",
                        None => "未知",
                    };
                    ui.text(format!(
                        "USB 后端 {usb} · mDNS 后端 {backend} · mdns_enabled {enabled}"
                    ))
                    .text_sm()
                    .mono()
                    .text_color(theme.muted_foreground);
                    let client = report
                        .active_entry()
                        .and_then(|entry| entry.version.as_ref().ok());
                    if let (Some(client), Some(server)) = (client, &status.version) {
                        // 35 起的 server 报构建版本（`35.0.2`），更老的报协议版本（`1.0.41`），两种都比一遍。
                        let same_build = client
                            .build
                            .as_deref()
                            .map(|build| build.split('-').next() == Some(server.as_str()))
                            .unwrap_or(false);
                        if !same_build && &client.protocol != server {
                            ui.text(format!(
                                "当前客户端 {} 和 server {server} 不是同一个版本，下一条命令会重启 server（无线连接会断，重连一次即可）",
                                client.label()
                            ))
                            .text_sm()
                            .text_color(theme.warning);
                        }
                    }
                }
            }

            ui.separator();
            ui.text("检测到的 adb（点一个就切换执行命令用的）")
                .text_sm()
                .text_color(theme.muted_foreground);
            match &report {
                Some(report) => {
                    ui.scroll().w_fill().h(150).children(|ui| {
                        // 右侧留出滚动条的位置：条悬停时最宽 10px + 两侧各 2px，
                        // 不留的话每行末尾的文件夹按钮会被滚动条盖住点不到。
                        ui.column().w_fill().gap(6).pr(14).children(|ui| {
                            // 「自动」：tool.adb 留空，按原来的查找顺序解析。
                            ui.row().w_fill().gap(8).children(|ui| {
                                if ui.radio(&mut chosen, String::new(), "").changed() {
                                    env_switch = Some(String::new());
                                }
                                ui.column().w_fill().gap(1).children(|ui| {
                                    ui.text("自动（随包 → 工程目录 → PATH）").text_sm();
                                    ui.text("留空 tool.adb，按原查找顺序解析")
                                        .text_sm()
                                        .text_color(theme.muted_foreground);
                                });
                            });
                            for entry in &report.candidates {
                                let key = entry.path.clone();
                                let ok = entry.version.is_ok();
                                let mut detail = match &entry.version {
                                    Ok(version) => format!(
                                        "{} · {}",
                                        version.short(),
                                        entry.origins.join(" · ")
                                    ),
                                    Err(err) => format!("无法运行：{err}"),
                                };
                                if entry.active {
                                    detail.push_str(" · 当前使用");
                                }
                                let color = if ok {
                                    theme.muted_foreground
                                } else {
                                    theme.danger
                                };
                                ui.row().w_fill().gap(8).items_center().children(|ui| {
                                    if ui
                                        .radio(&mut chosen, key.clone(), "")
                                        .disabled(!ok)
                                        .tooltip(key.clone())
                                        .changed()
                                    {
                                        env_switch = Some(key.clone());
                                    }
                                    ui.column().w_fill().gap(1).children(|ui| {
                                        ui.text(key.clone())
                                            .text_sm()
                                            .mono()
                                            .w_fill()
                                            .selectable();
                                        ui.text(detail.clone()).text_sm().text_color(color);
                                    });
                                    if Path::new(&key).is_file()
                                        && ui
                                            .button("")
                                            .ghost()
                                            .small()
                                            .icon(IconName::FolderOpen)
                                            .icon_only()
                                            .tooltip("在文件夹中打开")
                                            .clicked()
                                    {
                                        env_reveal = Some(key.clone());
                                    }
                                });
                            }
                        });
                    });
                }
                None => {
                    ui.text(if probing {
                        "正在扫描 PATH 里的 adb…"
                    } else {
                        "还没有检测结果，点下面的「重新检测」"
                    })
                    .text_sm()
                    .text_color(theme.muted_foreground);
                }
            }

            ui.separator();
            ui.text("scrcpy（投屏用）")
                .text_sm()
                .text_color(theme.muted_foreground);
            match &scrcpy_exe {
                Some(exe) => {
                    ui.row().w_fill().gap(8).items_center().children(|ui| {
                        ui.text(exe.clone())
                            .text_sm()
                            .mono()
                            .w_fill()
                            .selectable();
                        if Path::new(exe).is_file()
                            && ui
                                .button("")
                                .ghost()
                                .small()
                                .icon(IconName::FolderOpen)
                                .icon_only()
                                .tooltip("在文件夹中打开")
                                .clicked()
                        {
                            env_reveal = Some(exe.clone());
                        }
                    });
                }
                None => {
                    ui.text("未找到，投屏不可用")
                        .text_sm()
                        .text_color(theme.warning);
                }
            }
            ui.row().w_fill().gap(8).justify_end().children(|ui| {
                if ui.button("Close").outline().clicked() {
                    ui.close_dialog("env");
                }
                if ui.button("重新检测").primary().clicked() {
                    env_redetect = true;
                }
            });
        });
        if env_redetect {
            self.adb = Adb::new(
                resolve_tool(&self.cfg.adb_path, "adb", "platform-tools", "adb.exe")
                    .unwrap_or_else(|| "adb".to_string()),
            );
            self.scrcpy_exe = resolve_tool(&self.cfg.scrcpy_path, "scrcpy", "scrcpy", "scrcpy.exe");
            self.shell_menu = Some(shell_menu::status());
            self.detect_adb_env();
            self.notice("已重新检测 adb / scrcpy", false);
        }
        if let Some(key) = env_switch {
            self.use_adb(&key);
        }
        if let Some(path) = env_reveal {
            if let Err(err) = update::reveal(Path::new(&path)) {
                self.notice(err, true);
            }
        }

        // ———— 设置：mDNS 扫描间隔、关闭按钮行为 ————
        ui.dialog("settings").title("设置").children(|ui| {
            let theme = ui.theme();
            ui.text("mDNS 自动发现").font_medium();
            ui.row().w_fill().items_center().gap(8).children(|ui| {
                ui.text("扫描间隔")
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .w(60);
                if ui
                    .select(&mut self.cfg.mdns_interval_secs, MDNS_INTERVAL_OPTIONS)
                    .w(120)
                    .changed()
                {
                    store::save(&self.cfg);
                    // 新间隔立即生效：把下一次自动扫描按当前失败状态重排，不等旧间隔跑完。
                    self.mdns_next_scan = Instant::now()
                        + scan_interval(self.mdns_fail_streak, self.cfg.mdns_interval_secs);
                }
                if ui
                    .checkbox(&mut self.cfg.mdns_auto_refresh, "自动扫描")
                    .changed()
                {
                    store::save(&self.cfg);
                    if self.cfg.mdns_auto_refresh {
                        self.mdns_next_scan = Instant::now()
                            + scan_interval(self.mdns_fail_streak, self.cfg.mdns_interval_secs);
                    }
                }
            });
            ui.text("连续失败两次后会临时退避到 5 分钟；手动刷新不受间隔限制")
                .text_sm()
                .text_color(theme.muted_foreground);

            ui.separator();

            // 在线设备列表自动刷新间隔。
            ui.text("在线设备").font_medium();
            ui.row().w_fill().items_center().gap(8).children(|ui| {
                ui.text("刷新间隔")
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .w(60);
                if ui
                    .select(
                        &mut self.cfg.devices_interval_secs,
                        DEVICES_INTERVAL_OPTIONS,
                    )
                    .w(120)
                    .changed()
                {
                    store::save(&self.cfg);
                    // 新间隔立即生效：把下一次自动刷新按当前时刻重排，不等旧间隔跑完。
                    self.last_refresh = Instant::now();
                }
                if ui
                    .checkbox(&mut self.cfg.devices_auto_refresh, "自动刷新")
                    .changed()
                {
                    store::save(&self.cfg);
                    if self.cfg.devices_auto_refresh {
                        self.last_refresh = Instant::now();
                    }
                }
            });
            ui.text("手动点刷新按钮可立即获取最新状态")
                .text_sm()
                .text_color(theme.muted_foreground);

            ui.separator();

            // 关闭按钮的行为：藏到托盘还是直接退出。
            ui.text("关闭窗口").font_medium();
            let mut close_to_tray = self.cfg.close_to_tray;
            if ui
                .checkbox(&mut close_to_tray, "点关闭按钮时隐藏到托盘")
                .changed()
            {
                self.cfg.close_to_tray = close_to_tray;
                store::save(&self.cfg);
            }
            ui.text("托盘图标上左键唤回窗口，右键可以真正退出")
                .text_sm()
                .text_color(theme.muted_foreground);

            ui.row().w_fill().justify_end().children(|ui| {
                if ui.button("Close").primary().clicked() {
                    ui.close_dialog("settings");
                }
            });
        });

        // 更新区：状态先克隆出来，闭包里就不借 self 了（同 qr_view / output_dialog）。
        let update_state = self.update.clone();
        let last_check = self.cfg.update_check_ms;
        let edition_label = self.edition.label();
        let is_setup = self.edition == Edition::Setup;
        let mut auto_check = self.cfg.check_updates;
        let mut auto_check_changed = false;
        let mut auto_install = self.cfg.auto_install_update;
        let mut auto_install_changed = false;
        let mut do_check = false;
        let mut do_download = false;
        let mut do_cancel = false;
        let mut do_install = false;
        let mut do_page = false;
        let mut do_reveal = false;

        ui.dialog("about").title("ADB Tools").children(|ui| {
            let theme = ui.theme();
            ui.text(format!(
                "版本 v{VERSION} · {BUILD_TAG} 构建 · {edition_label}"
            ))
            .font_medium();
            // 排查「右键菜单打开的文件到底进了哪个进程」时，端口和 exe 路径比版本号有用。
            let exe = std::env::current_exe()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|_| "未知".to_string());
            ui.text(format!("单实例端口 {} · {exe}", crate::instance::port()))
                .text_sm()
                .text_color(theme.muted_foreground);

            ui.separator();
            // 标题行：左边「更新」，右边是当前状态和那个状态下的操作。
            ui.row()
                .w_fill()
                .items_center()
                .justify_between()
                .children(|ui| {
                    ui.text("更新").font_medium();
                    match &update_state {
                        UpdateState::Idle => {
                            if ui.button("检查更新").outline().small().clicked() {
                                do_check = true;
                            }
                        }
                        UpdateState::Checking => {
                            ui.row().gap(6).items_center().children(|ui| {
                                ui.spinner();
                                ui.text("正在检查…")
                                    .text_sm()
                                    .text_color(theme.muted_foreground);
                            });
                        }
                        UpdateState::Latest { version } => {
                            ui.row().gap(8).items_center().children(|ui| {
                                ui.text(format!("已是最新（v{version}）"))
                                    .text_sm()
                                    .text_color(theme.success);
                                if ui.button("再查一次").link().small().clicked() {
                                    do_check = true;
                                }
                            });
                        }
                        UpdateState::Available(release) => {
                            ui.text(format!("有新版本 v{}", release.version))
                                .text_sm()
                                .text_color(theme.accent);
                        }
                        UpdateState::Downloading { done, total, auto, .. } => {
                            let percent = if *total > 0 {
                                (*done as f64 / *total as f64 * 100.0).round() as u32
                            } else {
                                0
                            };
                            let label = if *auto { "自动更新中" } else { "下载中" };
                            ui.text(format!("{label} {percent}%"))
                                .text_sm()
                                .text_color(theme.muted_foreground);
                        }
                        UpdateState::Ready { version, .. } => {
                            ui.text(format!("v{version} 已就绪"))
                                .text_sm()
                                .text_color(theme.success);
                        }
                        UpdateState::Failed(_) => {
                            if ui.button("重试").outline().small().clicked() {
                                do_check = true;
                            }
                        }
                    }
                });

            // 状态细节：发现新版本才展开说明和按钮，其余状态只留一行字。
            match &update_state {
                UpdateState::Available(release) => {
                    ui.text(format!(
                        "当前 v{VERSION}，最新 v{}（{} 发布）",
                        release.version, release.published
                    ))
                    .text_sm()
                    .text_color(theme.muted_foreground);
                    if !release.notes.trim().is_empty() {
                        // 高度压得比较小：对话框本身已经很长，再高就被窗口裁掉了。
                        ui.scroll().w(520).h(96).children(|ui| {
                            ui.text(release.notes.trim())
                                .text_sm()
                                .text_color(theme.muted_foreground)
                                .w_fill()
                                .selectable();
                        });
                    }
                    ui.row()
                        .w_fill()
                        .gap(8)
                        .justify_end()
                        .items_center()
                        .children(|ui| {
                            if ui.button("Release 页面").outline().clicked() {
                                do_page = true;
                            }
                            match &release.setup {
                                Some(asset) => {
                                    if ui
                                        .button(format!("下载并安装 v{}", release.version))
                                        .primary()
                                        .clicked()
                                    {
                                        do_download = true;
                                    }
                                    if asset.size > 0 {
                                        ui.text(update::human_size(asset.size))
                                            .text_sm()
                                            .text_color(theme.muted_foreground);
                                    }
                                }
                                None => {
                                    ui.text("这个版本没有 setup.exe")
                                        .text_sm()
                                        .text_color(theme.warning);
                                }
                            }
                        });
                }
                UpdateState::Downloading { done, total, auto, .. } => {
                    let fraction = if *total > 0 {
                        *done as f64 / *total as f64
                    } else {
                        0.0
                    };
                    ui.progress(fraction).w_fill();
                    if *auto {
                        ui.text("自动更新：下载并校验完成后会静默安装并重启新版（会弹一次 UAC 提权框）")
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .w_fill();
                    }
                    ui.row()
                        .w_fill()
                        .justify_between()
                        .items_center()
                        .children(|ui| {
                            ui.text(format!(
                                "{} / {}",
                                update::human_size(*done),
                                update::human_size(*total)
                            ))
                            .text_sm()
                            .text_color(theme.muted_foreground);
                            if ui.button("取消").link().small().clicked() {
                                do_cancel = true;
                            }
                        });
                }
                UpdateState::Ready { path, version } => {
                    ui.text(format!("v{version} 安装包已下载并通过 SHA256 校验"))
                        .text_sm()
                        .text_color(theme.success);
                    ui.text(short_path(&path.display().to_string()))
                        .text_sm()
                        .mono()
                        .text_color(theme.muted_foreground)
                        .w_fill();
                    ui.row().w_fill().gap(8).justify_end().children(|ui| {
                        if ui.button("打开所在文件夹").outline().clicked() {
                            do_reveal = true;
                        }
                        if ui.button("退出并安装").primary().clicked() {
                            do_install = true;
                        }
                    });
                    ui.text("安装向导起来后本程序会退出，否则安装包替换不了 exe")
                        .text_sm()
                        .text_color(theme.muted_foreground);
                }
                UpdateState::Failed(err) => {
                    ui.text(format!("上次检查失败：{err}"))
                        .text_sm()
                        .text_color(theme.danger)
                        .w_fill();
                }
                _ => {}
            }

            // 开关放在更新区里，旁边写清上次查的时间，免得用户以为程序在偷偷联网。
            if ui
                .checkbox(&mut auto_check, "启动时自动检查更新（每天最多一次）")
                .changed()
            {
                auto_check_changed = true;
            }
            if is_setup {
                if ui
                    .checkbox(
                        &mut auto_install,
                        "自动下载并安装更新（静默安装，会弹一次 UAC）",
                    )
                    .changed()
                {
                    auto_install_changed = true;
                }
            } else {
                ui.text("便携版不支持自动安装，有新版本时仍可下载 setup 安装包手动更新")
                    .text_sm()
                    .text_color(theme.muted_foreground);
            }
            let last = if last_check > 0 {
                format!("上次检查：{}", last_seen_text(last_check))
            } else {
                "还没检查过".to_string()
            };
            ui.text(format!("{last} · 查询走 GitHub API 的 latest Release"))
                .text_sm()
                .text_color(theme.muted_foreground);

            ui.separator();
            ui.text("Rust + CPUI 重写，功能对齐 Flutter 版 adbtools：")
                .text_sm()
                .text_color(theme.muted_foreground);
            // 一段多行文本，而不是六行各自成段：行距更紧，对话框不会顶到窗口外面。
            ui.text(
                [
                    "· 设备列表：USB / 无线 / mDNS / 历史设备",
                    "· adb connect、无线调试配对、一键切 Wi-Fi",
                    "· scrcpy 投屏（码率、关屏、触控、常亮、键盘模式）",
                    "· APK 安装、文件推送到 /sdcard/ADBTools/",
                    "· 命令控制台、常用命令、输出记录",
                    "· Shizuku / Brevent 启动，设备重命名",
                ]
                .join("\n"),
            )
            .text_sm();
            ui.row().w_fill().justify_end().children(|ui| {
                if ui.button("Close").primary().clicked() {
                    ui.close_dialog("about");
                }
            });
        });

        if auto_check_changed {
            self.cfg.check_updates = auto_check;
            store::save(&self.cfg);
        }
        if auto_install_changed {
            self.cfg.auto_install_update = auto_install;
            store::save(&self.cfg);
            // 刚打开开关时已经有待安装的新版本：立刻开始自动下载安装。
            if auto_install {
                if let UpdateState::Available(release) = &self.update {
                    let release = (**release).clone();
                    self.begin_auto_update(&release);
                }
            }
        }
        if do_check {
            self.check_update(true);
        }
        if do_download {
            // 只认 setup.exe：zip 是绿色版，拉起来当安装器用会打开压缩包，不是更新。
            let pending = match &self.update {
                UpdateState::Available(release) => {
                    release.setup.clone().map(|asset| (release.clone(), asset))
                }
                _ => None,
            };
            if let Some((release, asset)) = pending {
                self.start_update_download(release, asset, false);
            }
        }
        if do_cancel {
            self.cancel_update_download();
        }
        if do_page {
            let page = match &self.update {
                UpdateState::Available(release) => Some(release.page.clone()),
                _ => None,
            };
            if let Some(page) = page {
                if let Err(err) = update::open_url(&page) {
                    self.notice(err, true);
                }
            }
        }
        if do_reveal {
            let path = match &self.update {
                UpdateState::Ready { path, .. } => Some(path.clone()),
                _ => None,
            };
            if let Some(path) = path {
                if let Err(err) = update::reveal(&path) {
                    self.notice(err, true);
                }
            }
        }
        if do_install {
            if let UpdateState::Ready { path, version } = self.update.clone() {
                self.install_update(&path, &version, false);
            }
        }

        if ui
            .alert_dialog("exit", "退出 ADB Tools？")
            .description("正在运行的 scrcpy 窗口会一起关闭。")
            .confirm("退出")
            .cancel("取消")
            .confirmed()
        {
            ui.quit();
        }
    }
}

impl App for AdbTools {
    /// 托盘事件、藏窗口、真退出都在这里办：窗口藏起来以后不再出帧，`ui()` 收不到东西。
    fn update(&mut self, app: &mut AppControl<'_>) {
        if !self.tray_started {
            self.tray_started = true;
            tray::start(self.tray_tx.clone(), Some(app.waker()));
        }
        for event in self.tray.try_iter() {
            match event {
                tray::Event::Open => {
                    app.focus_window(Window::MAIN);
                    // 藏着的这段时间没有帧，设备列表和 mDNS 都停在老状态上。
                    self.refresh_due = true;
                    self.last_refresh = Instant::now() - Duration::from_secs(60);
                    self.mdns_next_scan = Instant::now() - Duration::from_secs(60);
                }
                tray::Event::Quit => self.quit_pending = true,
            }
        }
        if std::mem::take(&mut self.hide_pending) {
            app.hide_window(Window::MAIN);
        }
        if std::mem::take(&mut self.quit_pending) {
            app.quit();
        } else if app.windows().is_empty() {
            app.quit();
        }
    }

    fn close_requested(&mut self, window: Window) -> bool {
        if window != Window::MAIN || !self.cfg.close_to_tray || self.quit_pending {
            return true;
        }
        // 拦下关闭，改成藏到托盘。返回 false 之后不保证还有下一帧，
        // 所以得自己 wake 一下，让 `update` 去 hide_window。
        self.hide_pending = true;
        if let Some(waker) = &self.waker {
            waker.wake();
        }
        false
    }

    fn ui(&mut self, ui: &mut Ui<'_>) {
        self.apply_theme(ui);
        crate::titlebar::sync(ui.theme().is_dark());
        self.pump();
        self.tick(ui);

        // 两栏按权重分配可用宽度（左 6 : 右 4）：先扣掉外层内边距和两栏间距，
        // 再按权重切，左栏取剩余。不再是「右栏按窗口宽算、左栏手算 32 的残差」，
        // 所以全屏放大时两栏等比变宽，也不会因为保底钳制而把右栏挤出窗口。
        let (window_width, window_height) = ui.window_size();
        let avail = window_width - PANE_PAD * 2.0 - PANE_GAP;
        // 先按权重取，再保证左栏不低于 LEFT_MIN（此时右栏让位），最后兜住右栏自身窄限。
        // 用 min().max() 而不是 clamp()：avail 极端小时上下界会颠倒，clamp 会 panic。
        let right_width = (avail * RIGHT_WEIGHT).min(avail - LEFT_MIN).max(RIGHT_MIN);
        let left_width = avail - right_width;

        ui.column()
            .w(window_width)
            .h(window_height)
            .p(PANE_PAD)
            .gap(8)
            .children(|ui| {
                self.header(ui);
                ui.row()
                    .w_fill()
                    .h(Sizing::Grow(1.0))
                    .gap(PANE_GAP)
                    .children(|ui| {
                        self.left_pane(ui, left_width);
                        self.right_pane(ui, right_width);
                    });
            });

        self.dialogs(ui);

        // 文件选择框的结果
        let apk_pick: Option<Vec<PathBuf>> =
            ui.file_dialog_result("apk").map(|paths| paths.to_vec());
        if let Some(paths) = apk_pick {
            self.add_files(paths);
            if self.install_after_pick {
                self.install_after_pick = false;
                self.install_files();
            }
        }
        let push_pick: Option<Vec<PathBuf>> =
            ui.file_dialog_result("push").map(|paths| paths.to_vec());
        if let Some(paths) = push_pick {
            // 只入列，推送要用户再点 Push。
            self.add_files(paths);
        }

        if let Some((text, error)) = self.toast.take() {
            if error {
                ui.toast(text).danger();
            } else {
                ui.toast(text).success();
            }
        }
    }
}

/// `history_view` 的实现，抽成自由函数方便单测。
///
/// 历史里只列 `ip:port` 条目；只有当同一台机器已经有一条**无线 `ip:port`** 在线
/// transport 时才隐藏——那时 Devices 里那行和这条完全一样，再列一遍只是重复。
/// 同机以 USB 串号或 mDNS 服务名在线时这条地址照旧列出来（用户要能在插着线的
/// 时候看到它、一键 `Connect` 切无线），行内标注连接方式由 [`AdbTools::history_link`] 给。
fn visible_history(history: &[Device], connected: &[Device]) -> Vec<Device> {
    let mut list: Vec<Device> = history
        .iter()
        // 兜底：历史只列网络地址，USB 串号之类的脏条目不上屏。
        .filter(|saved| is_network_serial(&saved.serial))
        .filter(|saved| {
            !connected.iter().any(|device| {
                device.connected && is_network_serial(&device.serial) && device.is_same(saved)
            })
        })
        .cloned()
        .collect();
    list.sort_by_key(|device| -device.last_seen);
    list
}

/// `merge_history` 的实现，抽成自由函数方便单测。
///
/// 历史只收网络设备（`ip:port`）：USB 连着的设备、mDNS 服务名都不落盘，USB 在线的
/// 同一台机器也不会去覆写已有的历史条目——serial / wifi / last_seen 一概不动，
/// 免得插一下线就把某个 Wi-Fi 地址改写成串号、或者把这条顶到列表最前。
fn merge_history_into(cfg: &mut Config, connected: &[Device]) -> bool {
    let now = now_ms();
    let mut changed = false;
    let online: Vec<Device> = connected
        .iter()
        .filter(|device| device.connected && is_network_serial(&device.serial))
        .cloned()
        .collect();

    for device in &online {
        if let Some(index) = cfg.history.iter().position(|saved| saved.is_same(device)) {
            let saved = &mut cfg.history[index];
            if saved.serial != device.serial
                || saved.hardware_id != device.hardware_id
                || saved.brand != device.brand
                || saved.market_name != device.market_name
                || saved.model != device.model
            {
                changed = true;
            }
            saved.serial = device.serial.clone();
            if device.hardware_id.is_some() {
                saved.hardware_id = device.hardware_id.clone();
            }
            saved.product = device.product.clone();
            saved.model = device.model.clone();
            saved.device = device.device.clone();
            saved.brand = device.brand.clone();
            saved.market_name = device.market_name.clone();
            saved.custom_name = device.custom_name.clone();
            saved.wifi = true;
            saved.last_seen = now;
            saved.connected = false;
            saved.state = DevState::Offline;
            saved.origin = Origin::History;
        } else {
            cfg.history.push(Device {
                connected: false,
                state: DevState::Offline,
                origin: Origin::History,
                last_seen: now,
                ..device.clone()
            });
            changed = true;
        }
    }

    // 同一台机器留下最近的一条；顺手清掉老版本写进来的 USB 串号 / mDNS 条目。
    let mut seen: Vec<String> = Vec::new();
    let mut deduped: Vec<Device> = Vec::with_capacity(cfg.history.len());
    let mut history = cfg.history.clone();
    history.sort_by_key(|device| -device.last_seen);
    for device in history {
        if !is_network_serial(&device.serial) {
            changed = true;
            continue;
        }
        let key = device.identity_key().to_string();
        if seen.contains(&key) {
            changed = true;
            continue;
        }
        seen.push(key);
        deduped.push(device);
    }
    cfg.history = deduped;

    // 设备上的自定义名字同步到本地缓存（USB 在线的设备也同步，在 USB 上改的名照样进缓存）。
    for device in connected
        .iter()
        .filter(|device| device.connected && !adb::is_mdns_service_serial(&device.serial))
    {
        if let Some(name) = device.custom_name.as_deref() {
            if cfg.alias_of(device) != Some(name) {
                cfg.set_alias(device.identity_key(), Some(name));
                changed = true;
            }
        }
    }

    changed
}

fn spawn_reader<R: std::io::Read + Send + 'static>(
    pipe: R,
    id: u64,
    tx: Sender<Msg>,
    waker: Option<Waker>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        for line in BufReader::new(pipe).lines().map_while(Result::ok) {
            if tx.send(Msg::Line { id, line }).is_err() {
                break;
            }
            if let Some(waker) = &waker {
                waker.wake();
            }
        }
    })
}

/// `192.168.1.7:5555` → `192.168.1.7`，用来判断 mDNS 条目和已连设备是不是同一台。
fn host_of(serial: &str) -> String {
    serial
        .rsplit_once(':')
        .map(|(host, _)| host.to_string())
        .unwrap_or_else(|| serial.to_string())
}

/// `adb-xxxx-xxxx._adb-tls-connect._tcp` → `adb-xxxx-xxxx`（mDNS 实例名）。
fn mdns_instance_of(serial: &str) -> Option<&str> {
    serial
        .split_once("._adb-tls-")
        .map(|(instance, _)| instance)
}

/// `adb-…… (2)._adb-tls-connect._tcp` → 同一条 mDNS 服务的 `ip:port`。
///
/// 比对用实例名：传输的 serial 和 `adb mdns services` 的第一列可能各带一份重名后缀，
/// 两边都先去掉再比（和 `mdns_already_connected` 一个口径）。
fn mdns_address_of<'a>(serial: &str, mdns: &'a [Device]) -> Option<&'a str> {
    let instance = adb::strip_dup_suffix(mdns_instance_of(serial)?);
    mdns.iter()
        .find(|service| {
            let name = service.device.trim();
            !name.is_empty() && adb::strip_dup_suffix(name) == instance
        })
        .map(|service| service.serial.as_str())
}

/// 自动 mDNS 扫描的间隔：按配置的正常间隔跑；连续失败两次说明后端坏了，
/// 退到 5 分钟，别在坏环境里每十几秒白卡 6 秒。
fn scan_interval(fail_streak: u32, normal_secs: u32) -> Duration {
    if fail_streak >= 2 {
        Duration::from_secs(300)
    } else {
        Duration::from_secs(normal_secs as u64)
    }
}

/// 间隔的口语化展示：整分钟显示「N 分钟」，其余显示「N 秒」。
fn mdns_interval_label(secs: u32) -> String {
    if secs % 60 == 0 {
        format!("{} 分钟", secs / 60)
    } else {
        format!("{} 秒", secs)
    }
}

/// 上一次刷新距今的口语化展示：<1 分钟说「x 秒前」，≥1 分钟说「x 分钟前」。
fn ago_label(since: Instant) -> String {
    let elapsed = since.elapsed();
    let secs = elapsed.as_secs();
    if secs < 60 {
        format!("{} 秒前", secs)
    } else if secs < 3600 {
        format!("{} 分钟前", secs / 60)
    } else {
        format!("{} 小时前", secs / 3600)
    }
}

/// 设置对话框里可选的 mDNS 扫描间隔（秒 → 展示文案）。
const MDNS_INTERVAL_OPTIONS: &[(u32, &str)] = &[
    (10, "10 秒"),
    (15, "15 秒"),
    (30, "30 秒"),
    (60, "1 分钟"),
    (120, "2 分钟"),
    (300, "5 分钟"),
];

/// 设置对话框里可选的在线设备刷新间隔（秒 → 展示文案）。
const DEVICES_INTERVAL_OPTIONS: &[(u32, &str)] = &[
    (10, "10 秒"),
    (15, "15 秒"),
    (30, "30 秒"),
    (60, "1 分钟"),
    (120, "2 分钟"),
    (300, "5 分钟"),
];

/// 二维码配对要不要提前放弃。
///
/// Bonjour 类 / 被关掉这类原因是硬故障：第一次失败就没有继续等的意义，
/// 直接让用户走手动配对；超时之类可能是偶发，给到第三次再放弃。
fn qr_should_abort(fail_streak: usize, issue: Option<&adb::MdnsIssue>) -> bool {
    match issue {
        Some(issue) if issue.needs_system_fix() => fail_streak >= 1,
        _ => fail_streak >= 3,
    }
}

/// `adb mdns services` 的结果 → 列表里的「发现但未连接」行。
///
/// 只留能直接 connect 的服务类型（`_adb-tls-connect._tcp` 无线调试、老式
/// `_adb._tcp` 的 `:5555`），配对端口连不上要排除；同一地址只留一条。
fn mdns_devices(services: Vec<adb::MdnsService>) -> Vec<Device> {
    let mut seen: Vec<String> = Vec::new();
    services
        .into_iter()
        .filter(|service| adb::is_connect_service(&service.kind))
        .filter(|service| {
            if seen.contains(&service.address) {
                false
            } else {
                seen.push(service.address.clone());
                true
            }
        })
        .map(|service| Device {
            serial: service.address.clone(),
            wifi: true,
            origin: Origin::Mdns,
            state: DevState::Offline,
            // 实例名留着：靠它认出「无线调试连着、serial 是 mDNS 名字」的行。
            device: service.instance.clone(),
            // 离线发现项不发 shell enrich，但实例名 `adb-<id>[-随机后缀]` 里就内嵌了
            // 设备 ID，取出来填到 hardware_id，让 mDNS 行能按硬件身份命中缓存别名与历史。
            // 注意：_adb._tcp 与 tls-connect 两条服务各自独立成行，不在这里跨类型归并。
            hardware_id: mdns_instance_id(&service.instance),
            ..Default::default()
        })
        .collect()
}

/// 从 mDNS 实例名里提取设备 ID：
/// - `adb-4898d106` → `4898d106`（老式 `_adb._tcp`）
/// - `adb-4898d106-6o5tOo` → `4898d106`（无线调试，丢掉随机后缀）
/// - `adb-4898d106-6o5tOo (2)` → `4898d106`（先去重名序号再切）
///
/// 取不到合法段（没有 `adb-` 前缀、ID 为空）时返回 None，不硬塞一个 serial 当身份。
fn mdns_instance_id(instance: &str) -> Option<String> {
    let trimmed = adb::strip_dup_suffix(instance.trim()).to_string();
    let rest = trimmed.strip_prefix("adb-")?;
    let id = rest.split('-').next()?;
    let id = id.trim();
    if id.is_empty() {
        None
    } else {
        Some(id.to_string())
    }
}

/// 这条 mDNS 发现是不是已经连着了：连着的那台可能是 ip:port，也可能是 mDNS 名字（无线调试）。
fn mdns_already_connected(service: &Device, connected: &[Device]) -> bool {
    let host = host_of(&service.serial);
    connected.iter().any(|device| {
        host_of(&device.serial) == host
            || mdns_instance_of(&device.serial).is_some_and(|name| {
                // 手机侧 mDNS 重名时实例名会挂 ` (2)`，传输和发现的服务可能各带一份；
                // 比较前先归一，否则已经连着的那台会在 mDNS 区再列一行。
                adb::strip_dup_suffix(name) == adb::strip_dup_suffix(&service.device)
            })
    })
}

/// 同一台手机在「无线调试」和「手动 Connect」下会各占一条 transport：一条 serial 是
/// mDNS 名字，一条是 ip:port。用 `ro.serialno` 认出重复后丢掉 mDNS 那条 —— ip:port
/// 能重连、也能写进历史记录。硬件号读不到时不猜，宁可多列一条，也不把两台同型号手机并掉。
fn dedupe_mdns_transports(devices: &mut Vec<Device>) {
    let direct: Vec<String> = devices
        .iter()
        .filter(|device| device.connected && !adb::is_mdns_service_serial(&device.serial))
        .filter_map(|device| device.hardware_id.clone())
        .collect();
    if direct.is_empty() {
        return;
    }
    devices.retain(|device| {
        !adb::is_mdns_service_serial(&device.serial)
            || device
                .hardware_id
                .as_ref()
                .map_or(true, |id| !direct.contains(id))
    });
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

fn short_path(path: &str) -> String {
    let parts: Vec<&str> = path.split(['\\', '/']).filter(|p| !p.is_empty()).collect();
    if parts.len() > 2 {
        format!("…\\{}", parts[parts.len() - 2..].join("\\"))
    } else {
        path.to_string()
    }
}

/// 顶栏里分组用的竖线：1×14，颜色取主题边框，和 24 高的 `small` 按钮居中对齐。
fn header_divider(ui: &mut Ui<'_>) {
    let theme = ui.theme();
    ui.container(Style::default().w(1).h(14).bg(theme.border))
        .children(|_| {});
}

fn last_seen_text(ms: i64) -> String {
    let seconds = ((now_ms() - ms).max(0) / 1000) as u64;
    match seconds {
        0..=59 => "刚刚".to_string(),
        60..=3599 => format!("{} 分钟前", seconds / 60),
        3600..=86_399 => format!("{} 小时前", seconds / 3600),
        _ => format!("{} 天前", seconds / 86_400),
    }
}

/// 当前本地时钟 `HH:MM:SS`。只取时分秒：程序长期不关，跨天也不影响判断「新不新」。
///
/// 为了一个时间戳不值得引 `chrono`，直接问 Win32；项目里其它模块也是就地声明 extern。
fn clock_hms() -> String {
    #[repr(C)]
    struct SystemTime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLocalTime(time: *mut SystemTime);
    }

    let mut time = SystemTime {
        year: 0,
        month: 0,
        day_of_week: 0,
        day: 0,
        hour: 0,
        minute: 0,
        second: 0,
        milliseconds: 0,
    };
    // SAFETY: GetLocalTime 只往这一个栈上结构体里写，不保留指针。
    unsafe { GetLocalTime(&mut time) };
    hms_text(time.hour, time.minute, time.second)
}

/// 补零成固定宽度：`9:05:03` 写成 `09:05:03`。抽出来才测得了（Win32 调用本身没法断言）。
fn hms_text(hour: u16, minute: u16, second: u16) -> String {
    format!("{hour:02}:{minute:02}:{second:02}")
}

/// 内置的常用命令（来自 assets/command_examples.json，和 Flutter 版同一份文件）。
fn command_examples() -> &'static Vec<Example> {
    static EXAMPLES: OnceLock<Vec<Example>> = OnceLock::new();
    EXAMPLES.get_or_init(|| {
        let mut list = Vec::new();
        let mut pending: Option<String> = None;
        for line in include_str!("../assets/command_examples.json").lines() {
            let line = line.trim();
            if let Some(rest) = line.strip_prefix("\"args\"") {
                let rest = rest.trim_start();
                let Some(rest) = rest.strip_prefix(':') else {
                    continue;
                };
                let rest = rest.trim_start();
                let Some(rest) = rest.strip_prefix('"') else {
                    continue;
                };
                let Some(end) = rest.find('"') else {
                    continue;
                };
                pending = Some(json_unescape(&rest[..end]));
            } else if let Some(rest) = line.strip_prefix("\"needDevice\"") {
                let rest = rest.trim_start();
                let Some(rest) = rest.strip_prefix(':') else {
                    continue;
                };
                let need_device = rest.trim_start().starts_with("true");
                if let Some(args) = pending.take() {
                    list.push(Example { args, need_device });
                }
            }
        }
        list
    })
}

/// 右键菜单「复制」二级菜单里的一条：`label` 是菜单短名，`value` 是真正进剪贴板的内容，
/// `toast` 是复制后的提示文案（`ip:port` 这种带符号的名字要单独写，拼接会连在一起）。
struct CopyEntry {
    label: &'static str,
    toast: &'static str,
    value: String,
}

/// 一台设备能复制的东西，按设备实际形态决定，取不到值的那条直接不出现（不留空条目让人
/// 点了复制回一串空）。
///
/// 顺序按顺手程度排：设备名 → 地址（无线 `ip:port` / USB `序列号` 二选一，同一个 serial
/// 不重复出两遍）→ 设备 ID → 设备型号。设备型号只在这台设备有自定义别名时才出，否则它
/// 和设备名一模一样。
fn copy_entries(device: &Device) -> Vec<CopyEntry> {
    let mut entries = vec![CopyEntry {
        label: "设备名",
        toast: "已复制设备名",
        value: device.display_name(),
    }];

    // 无线设备的 serial 本身就是 `ip:port`，原样复制；USB 设备复制串号。两边是同一个
    // 字段，按形态只出其中一条，不重复。
    if split_host_port(&device.serial).is_some() {
        entries.push(CopyEntry {
            label: "ip:port",
            toast: "已复制 ip:port",
            value: device.serial.clone(),
        });
    } else {
        entries.push(CopyEntry {
            label: "序列号",
            toast: "已复制序列号",
            value: device.serial.clone(),
        });
    }

    if let Some(id) = device.hardware_id.as_deref().map(str::trim) {
        if !id.is_empty() {
            entries.push(CopyEntry {
                label: "设备 ID",
                toast: "已复制设备 ID",
                value: id.to_string(),
            });
        }
    }

    let alias = device.custom_name.as_deref().map(str::trim);
    if alias.is_some_and(|name| !name.is_empty()) {
        entries.push(CopyEntry {
            label: "设备型号",
            toast: "已复制设备型号",
            value: device.real_name(),
        });
    }

    entries
}

/// 手机快捷操作（来自 assets/phone_actions.json）。和常用命令分开存放：这里全是操作
/// 手机的命令，字段只有中文名 `name` 和命令 `args`（顺序固定 name → args），一律需要设备。
/// 解析方式与 command_examples 一致：逐行找字段，不引 JSON 库。
fn phone_actions() -> &'static Vec<PhoneAction> {
    static ACTIONS: OnceLock<Vec<PhoneAction>> = OnceLock::new();
    ACTIONS.get_or_init(|| {
        let mut list = Vec::new();
        let mut pending: Option<String> = None;
        for line in include_str!("../assets/phone_actions.json").lines() {
            let line = line.trim();
            if let Some(name) = json_line_string(line, "\"name\"") {
                pending = Some(name);
            } else if let Some(args) = json_line_string(line, "\"args\"") {
                if let Some(name) = pending.take() {
                    list.push(PhoneAction { name, args });
                }
            }
        }
        list
    })
}

/// 从单独一行的 `"key": "value"` 里取出反转义后的字符串值；不是这个字段或格式不对返回
/// `None`。与 command_examples 的行解析约定一致：值里不出现转义引号。
fn json_line_string(line: &str, key: &str) -> Option<String> {
    let rest = line.strip_prefix(key)?.trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(json_unescape(&rest[..end]))
}

/// JSON 字符串的反转义。示例里有 `sed -E 's/.../\\1/'` 这种带反斜杠的，原版 jsonDecode
/// 会解成单个 `\`，这边也得一样，否则 sed 替换出来的内容多一层反斜杠。
fn json_unescape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('"') => out.push('"'),
            Some('\\') => out.push('\\'),
            Some('/') => out.push('/'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// 重跑前要先确认的高危命令：装包、推文件、卸载、清数据、删文件。
///
/// `rm` 按参数边界算，别把路径里的 `rm`（比如 `/sdcard/rm-test`）当成删除。
fn is_dangerous(cmd: &str) -> bool {
    const WORDS: [&str; 4] = ["install", "push", "uninstall", "pm clear"];
    let lower = cmd.to_lowercase();
    WORDS.iter().any(|word| lower.contains(word))
        || lower.split_whitespace().any(|word| word == "rm")
}

/// 切 Wi-Fi 后台线程收尾：把整段输出写进 Output 区任务，顺手带回 toast 要用的东西。
///
/// 成功时 `address` 是 `ip:port`，失败时 `reason` 是「卡在哪一步」的一句话
/// （取输出第一行，没内容才用兜底文案），界面上直接弹右上角 toast。
fn report_wifi(
    tx: &Sender<Msg>,
    waker: &Option<Waker>,
    id: u64,
    lines: Vec<String>,
    address: Option<String>,
    reason: String,
) {
    let ok = address.is_some();
    let _ = tx.send(Msg::WifiDone {
        id,
        output: lines.join("\n"),
        ok,
        address,
        reason,
    });
    if let Some(waker) = waker {
        waker.wake();
    }
}

/// 一段 adb 输出里最能代表结果的一句话：第一行非空内容，整段为空才用兜底文案。
fn first_line(text: &str, fallback: impl Into<String>) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| fallback.into())
}

/// 太长的命令在列表里截一下，尾巴用 `…`，完整内容靠 tooltip。
fn elide(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut short: String = text.chars().take(max.saturating_sub(1)).collect();
    short.push('…');
    short
}

/// 把一条示例拼成 adb 的参数列表。`serial` 为 `Some` 时补 `-s <serial>`（只给需要设备的
/// 命令传），`shell` 后面的整段作为一个参数，其余按空白切分。
fn example_args(text: &str, serial: Option<&str>) -> Vec<String> {
    let mut text = text.trim();
    if let Some(rest) = text
        .strip_prefix("adb ")
        .or_else(|| text.strip_prefix("ADB "))
    {
        text = rest.trim();
    }
    if text.is_empty() {
        return Vec::new();
    }
    let mut args: Vec<String> = Vec::new();
    if let Some(serial) = serial {
        args.push("-s".to_string());
        args.push(serial.to_string());
    }
    match text.split_once(char::is_whitespace) {
        Some((head, rest)) if head.eq_ignore_ascii_case("shell") => {
            args.push("shell".to_string());
            let rest = rest.trim();
            if !rest.is_empty() {
                args.push(rest.to_string());
            }
        }
        _ => args.extend(text.split_whitespace().map(str::to_string)),
    }
    args
}

/// 找可执行文件：显式路径 > 程序目录 > 工程目录 > PATH。
///
/// `subdir` / `exe` 是随包工具在 tools\ 下的相对位置，例如 ("scrcpy", "scrcpy.exe")。
/// 每个根目录试两种布局，顺序按「新的优先」：
///
///   <root>\tools\scrcpy\scrcpy.exe   标准布局：绿色版 zip、修过 SetOutPath 的 setup.exe
///   <root>\scrcpy\scrcpy.exe         1.0.3 及以前的 setup.exe 把 tools\ 铺平在了 bin\ 下
///
/// 老的第二种布局只是兼容，留给已经装坏的那批安装目录，重装之后走不到这里。
fn resolve_tool(explicit: &str, name: &str, subdir: &str, exe: &str) -> Option<String> {
    let explicit = explicit.trim();
    if !explicit.is_empty() && Path::new(explicit).is_file() {
        return Some(explicit.to_string());
    }

    let mut roots: Vec<PathBuf> = Vec::new();
    if let Ok(exe_path) = std::env::current_exe() {
        if let Some(dir) = exe_path.parent() {
            roots.push(dir.to_path_buf());
        }
    }
    roots.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")));
    if let Ok(cwd) = std::env::current_dir() {
        roots.push(cwd);
    }
    for root in roots {
        for candidate in [
            root.join("tools").join(subdir).join(exe),
            root.join(subdir).join(exe),
        ] {
            if candidate.is_file() {
                return Some(candidate.display().to_string());
            }
        }
    }
    which(name)
}

fn which(name: &str) -> Option<String> {
    // PATH 扫描只有一份实现（环境检测要列出全部，这里只要第一个）。
    adb::find_in_path(name)
        .first()
        .map(|path| path.display().to_string())
}

#[allow(dead_code)]
fn out_text(out: &Out) -> String {
    out.text()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 标题右侧的刷新时间要固定宽度，个位数不补零会看着跳来跳去。
    #[test]
    fn clock_text_pads_to_column_width() {
        assert_eq!(hms_text(9, 5, 3), "09:05:03");
        assert_eq!(hms_text(14, 5, 32), "14:05:32");
        assert_eq!(hms_text(23, 59, 59), "23:59:59");
    }

    /// 上次刷新距今：秒级 / 分钟级 / 小时级三档换算。
    #[test]
    fn ago_label_units() {
        let now = Instant::now();
        assert_eq!(ago_label(now), "0 秒前");
        assert_eq!(ago_label(now - Duration::from_secs(45)), "45 秒前");
        assert_eq!(ago_label(now - Duration::from_secs(90)), "1 分钟前");
        assert_eq!(
            ago_label(now - Duration::from_secs(3 * 60 + 40)),
            "3 分钟前"
        );
        assert_eq!(ago_label(now - Duration::from_secs(3600)), "1 小时前");
    }

    /// 连败两次才退到 5 分钟：单次失败多半是偶发（手机刚好在断开重连）。
    #[test]
    fn scan_backs_off_after_two_failures() {
        assert_eq!(scan_interval(0, 30), Duration::from_secs(30));
        assert_eq!(scan_interval(1, 30), Duration::from_secs(30));
        assert_eq!(scan_interval(2, 30), Duration::from_secs(300));
        assert_eq!(scan_interval(5, 30), Duration::from_secs(300));
        // 配置的正常间隔要生效；退避阈值不受配置值影响。
        assert_eq!(scan_interval(0, 60), Duration::from_secs(60));
        assert_eq!(scan_interval(1, 15), Duration::from_secs(15));
        assert_eq!(scan_interval(2, 15), Duration::from_secs(300));
    }

    /// Bonjour 类硬故障第一次失败就该放弃扫码，别让用户等满 2 分钟；
    /// 偶发超时给到第三次。
    #[test]
    fn qr_aborts_early_only_on_hard_failures() {
        assert!(qr_should_abort(1, Some(&adb::MdnsIssue::BonjourStopped)));
        assert!(qr_should_abort(1, Some(&adb::MdnsIssue::DisabledByEnv)));
        assert!(!qr_should_abort(1, Some(&adb::MdnsIssue::Timeout)));
        assert!(!qr_should_abort(2, Some(&adb::MdnsIssue::Timeout)));
        assert!(qr_should_abort(3, Some(&adb::MdnsIssue::Timeout)));
        assert!(!qr_should_abort(1, None));
        assert!(qr_should_abort(3, None));
    }

    #[test]
    fn split_host_port_only_accepts_real_addresses() {
        assert_eq!(
            split_host_port("192.168.1.117:38007"),
            Some(("192.168.1.117".to_string(), "38007".to_string()))
        );
        // 没有端口：USB 设备的 serial 不该出现「填入」按钮。
        assert_eq!(split_host_port("4898d106"), None);
        // 端口不是数字、或者为 0 / 超出范围，都不认。
        assert_eq!(split_host_port("192.168.1.117:abc"), None);
        assert_eq!(split_host_port("192.168.1.117:0"), None);
        assert_eq!(split_host_port("192.168.1.117:70000"), None);
        assert_eq!(split_host_port("192.168.1.117:"), None);
        assert_eq!(split_host_port(":5555"), None);
    }

    /// 只有 `ip:port` 才算网络地址；USB 串号、模拟器串号、mDNS 服务名都不算，
    /// 这些都不该进历史列表。
    #[test]
    fn is_network_serial_only_accepts_ip_port() {
        assert!(is_network_serial("192.168.1.122:5555"));
        assert!(is_network_serial("192.168.1.122:38007"));
        assert!(!is_network_serial("bb0c022c"));
        assert!(!is_network_serial("d76a415d"));
        assert!(!is_network_serial("emulator-5554"));
        assert!(!is_network_serial("adb-bb0c022c._adb-tcp._tcp"));
        assert!(!is_network_serial("192.168.1.122:abc"));
        assert!(!is_network_serial("192.168.1.122:0"));
        assert!(!is_network_serial(":5555"));
    }

    fn online_device(serial: &str, hardware_id: &str, wifi: bool) -> Device {
        Device {
            serial: serial.to_string(),
            hardware_id: Some(hardware_id.to_string()),
            wifi,
            connected: true,
            ..Default::default()
        }
    }

    fn history_device(serial: &str, hardware_id: &str, last_seen: i64) -> Device {
        Device {
            serial: serial.to_string(),
            hardware_id: Some(hardware_id.to_string()),
            wifi: true,
            last_seen,
            origin: Origin::History,
            ..Default::default()
        }
    }

    /// USB 设备 + 自定义别名：设备名取别名，序列号就是串号，另外还有设备 ID 和设备型号。
    #[test]
    fn copy_entries_usb_device_with_alias() {
        let device = Device {
            serial: "bb0c022c".to_string(),
            hardware_id: Some("bb0c022c".to_string()),
            brand: "Xiaomi".to_string(),
            market_name: "12".to_string(),
            custom_name: Some("测试机".to_string()),
            ..Default::default()
        };
        let entries = copy_entries(&device);
        let labels: Vec<&str> = entries.iter().map(|entry| entry.label).collect();
        assert_eq!(labels, ["设备名", "序列号", "设备 ID", "设备型号"]);
        assert_eq!(entries[0].value, "测试机");
        assert_eq!(entries[1].value, "bb0c022c");
        assert_eq!(entries[2].value, "bb0c022c");
        // 设备型号给的是「品牌 · 型号」，补上别名之后仍能看出这是台什么机器。
        assert_eq!(entries[3].value, "Xiaomi · 12");
    }

    /// 无线设备：复制 `ip:port` 而不是序列号，两者是同一个 serial，不能出两遍。
    #[test]
    fn copy_entries_wireless_device_uses_ip_port() {
        let device = online_device("192.168.1.117:38007", "d76a415d", true);
        let entries = copy_entries(&device);
        let labels: Vec<&str> = entries.iter().map(|entry| entry.label).collect();
        assert_eq!(labels, ["设备名", "ip:port", "设备 ID"]);
        assert_eq!(entries[1].value, "192.168.1.117:38007");
        assert_eq!(entries[2].value, "d76a415d");
    }

    /// 没有自定义别名时设备型号和设备名一模一样，不该多出重复的一条。
    #[test]
    fn copy_entries_skip_model_without_alias() {
        let device = Device {
            serial: "4898d106".to_string(),
            brand: "Xiaomi".to_string(),
            market_name: "12".to_string(),
            ..Default::default()
        };
        let entries = copy_entries(&device);
        let labels: Vec<&str> = entries.iter().map(|entry| entry.label).collect();
        assert_eq!(labels, ["设备名", "序列号"]);
        assert_eq!(entries[0].value, "Xiaomi · 12");
    }

    /// 读不到硬件号（`hardware_id` 为 None 或空串）时不出现设备 ID 条目。
    #[test]
    fn copy_entries_skip_empty_hardware_id() {
        let mut device = online_device("bb0c022c", "bb0c022c", false);
        device.hardware_id = None;
        let labels: Vec<&str> = copy_entries(&device)
            .iter()
            .map(|entry| entry.label)
            .collect();
        assert_eq!(labels, ["设备名", "序列号"]);

        device.hardware_id = Some("  ".to_string());
        let labels: Vec<&str> = copy_entries(&device)
            .iter()
            .map(|entry| entry.label)
            .collect();
        assert_eq!(labels, ["设备名", "序列号"]);
    }

    /// USB 连接过的设备不落盘：第一次插线不该在历史里多出一条串号。
    #[test]
    fn merge_history_skips_usb_devices() {
        let mut cfg = Config::default();
        let changed = merge_history_into(&mut cfg, &[online_device("bb0c022c", "bb0c022c", false)]);
        assert!(!changed);
        assert!(cfg.history.is_empty(), "USB 设备不该写进历史");
    }

    /// 同一台手机的 Wi-Fi 历史地址不被 USB 串号覆写，也不被顶到列表最前。
    #[test]
    fn merge_history_keeps_address_when_same_phone_on_usb() {
        let mut cfg = Config::default();
        cfg.history.push(Device {
            serial: "192.168.1.122:5555".to_string(),
            hardware_id: Some("bb0c022c".to_string()),
            wifi: true,
            last_seen: 111,
            origin: Origin::History,
            ..Default::default()
        });
        let changed = merge_history_into(&mut cfg, &[online_device("bb0c022c", "bb0c022c", false)]);
        assert!(!changed);
        assert_eq!(cfg.history.len(), 1);
        assert_eq!(cfg.history[0].serial, "192.168.1.122:5555");
        assert!(cfg.history[0].wifi);
        assert_eq!(
            cfg.history[0].last_seen, 111,
            "USB 插一下不算这个地址又被连过"
        );
    }

    /// 老版本写进历史的 USB 串号条目，刷新一遍就被清掉。
    #[test]
    fn merge_history_drops_legacy_usb_rows() {
        let mut cfg = Config::default();
        cfg.history.push(Device {
            serial: "d76a415d".to_string(),
            hardware_id: Some("d76a415d".to_string()),
            wifi: false,
            last_seen: 5,
            origin: Origin::History,
            ..Default::default()
        });
        let changed = merge_history_into(&mut cfg, &[]);
        assert!(changed);
        assert!(cfg.history.is_empty(), "USB 串号条目要清掉");
    }

    /// 同机走 Wi-Fi 连上时照旧更新地址与时间。
    #[test]
    fn merge_history_updates_wifi_address() {
        let mut cfg = Config::default();
        cfg.history.push(Device {
            serial: "192.168.1.122:5555".to_string(),
            hardware_id: Some("bb0c022c".to_string()),
            wifi: true,
            last_seen: 111,
            origin: Origin::History,
            ..Default::default()
        });
        let changed = merge_history_into(
            &mut cfg,
            &[online_device("192.168.1.122:38007", "bb0c022c", true)],
        );
        assert!(changed);
        assert_eq!(cfg.history.len(), 1);
        assert_eq!(cfg.history[0].serial, "192.168.1.122:38007");
        assert!(cfg.history[0].last_seen > 111);
    }

    /// 别名同步不受「只收网络设备」影响：USB 上改的设备名照样进缓存。
    #[test]
    fn merge_history_syncs_alias_from_usb_device() {
        let mut cfg = Config::default();
        let mut device = online_device("bb0c022c", "bb0c022c", false);
        device.custom_name = Some("主力机".to_string());
        let changed = merge_history_into(&mut cfg, &[device]);
        assert!(changed);
        assert!(cfg.history.is_empty());
        assert_eq!(
            cfg.aliases,
            vec![("bb0c022c".to_string(), "主力机".to_string())]
        );
    }

    /// 同一台机器两条历史（不同端口）时只留最近那条。
    #[test]
    fn merge_history_dedupes_by_identity() {
        let mut cfg = Config::default();
        for (serial, last_seen) in [("192.168.1.122:5555", 100), ("192.168.1.122:38007", 200)] {
            cfg.history.push(Device {
                serial: serial.to_string(),
                hardware_id: Some("bb0c022c".to_string()),
                wifi: true,
                last_seen,
                origin: Origin::History,
                ..Default::default()
            });
        }
        let changed = merge_history_into(&mut cfg, &[]);
        assert!(changed);
        assert_eq!(cfg.history.len(), 1);
        assert_eq!(cfg.history[0].serial, "192.168.1.122:38007");
    }

    /// 同一台手机插着 USB 时，它的 Wi-Fi 历史地址仍要列出来（可以一键切无线）。
    #[test]
    fn visible_history_keeps_address_when_same_phone_on_usb() {
        let history = [history_device("192.168.1.122:5555", "bb0c022c", 111)];
        let connected = [
            online_device("bb0c022c", "bb0c022c", false),
            // 别的机器插着 USB，不影响这条。
            online_device("d76a415d", "d76a415d", false),
        ];
        let rows = visible_history(&history, &connected);
        assert_eq!(rows.len(), 1, "USB 在线不该把历史行吃掉");
        assert_eq!(rows[0].serial, "192.168.1.122:5555");
        assert!(rows[0].wifi);
        assert_eq!(rows[0].last_seen, 111);
    }

    /// 同一台手机以 mDNS 服务名连着时，历史里的固定地址同样保留（换端口/换地址的入口）。
    #[test]
    fn visible_history_keeps_address_when_same_phone_on_mdns() {
        let history = [history_device("192.168.1.122:5555", "bb0c022c", 111)];
        let connected = [online_device(
            "adb-bb0c022c-Pj0nX2._adb-tls-connect._tcp",
            "bb0c022c",
            true,
        )];
        let rows = visible_history(&history, &connected);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].serial, "192.168.1.122:5555");
    }

    /// 同一台手机已经有 `ip:port` 在线时，这条历史和 Devices 里那行完全重复，隐藏。
    #[test]
    fn visible_history_hides_address_when_same_phone_on_wireless() {
        let history = [
            history_device("192.168.1.122:5555", "bb0c022c", 111),
            history_device("192.168.1.118:5555", "d76a415d", 222),
        ];
        let connected = [online_device("192.168.1.122:38007", "bb0c022c", true)];
        let rows = visible_history(&history, &connected);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].serial, "192.168.1.118:5555", "只隐藏同一个身份那条");
    }

    /// 历史里混进来的 USB 串号条目照样不上屏（老版本遗留）。
    #[test]
    fn visible_history_drops_non_network_rows() {
        let history = [
            history_device("bb0c022c", "bb0c022c", 111),
            history_device("192.168.1.118:5555", "d76a415d", 222),
        ];
        let rows = visible_history(&history, &[]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].serial, "192.168.1.118:5555");
        assert_eq!(rows[0].last_seen, 222, "按最近连接时间倒序");
    }

    #[test]
    fn examples_match_the_json() {
        let list = command_examples();
        assert_eq!(
            list.len(),
            20,
            "示例条数要和 assets/command_examples.json 一致"
        );
        assert_eq!(list[0].args, "version");
        assert!(!list[0].need_device);
        assert_eq!(list[5].args, "shell wm size");
        assert!(list[5].need_device);
        assert_eq!(
            list[8].args,
            "shell settings get global adb_allowed_connection_time"
        );
        assert!(list[8].need_device);
        assert_eq!(
            list[9].args,
            "shell settings put global adb_allowed_connection_time 0"
        );
        assert!(list[9].need_device);
        assert_eq!(
            list.iter().filter(|example| !example.need_device).count(),
            5,
            "version / devices / devices -l / mdns check / mdns services"
        );
    }

    #[test]
    fn phone_actions_match_the_json() {
        let list = phone_actions();
        assert_eq!(
            list.len(),
            12,
            "快捷操作条数要和 assets/phone_actions.json 一致"
        );
        assert!(
            list.iter()
                .all(|action| !action.name.is_empty() && action.args.starts_with("shell ")),
            "每条都要有中文名，且都是 shell 设备命令"
        );
        assert_eq!(list[0].name, "唤醒屏幕");
        assert_eq!(list[0].args, "shell input keyevent 224");
        assert_eq!(list[11].name, "取消屏幕常亮");
        assert_eq!(list[11].args, "shell svc power stayon false");
    }

    #[test]
    fn phone_action_args_target_the_device() {
        // 快捷操作复用示例执行链路：keyevent 整段作为一个参数留给手机端，补 -s。
        let wake = &phone_actions()[0];
        assert_eq!(
            example_args(&wake.args, Some("bb0c022c")),
            vec!["-s", "bb0c022c", "shell", "input keyevent 224"]
        );
    }

    #[test]
    fn json_unescape_keeps_sed_backslashes() {
        let list = command_examples();
        let sed = list
            .iter()
            .find(|example| example.args.contains("sed -E"))
            .expect("示例里应有一条 sed 命令");
        assert!(
            sed.args.contains("/\\1/'"),
            "反斜杠要解成单个：{}",
            sed.args
        );
    }

    #[test]
    fn example_args_follow_the_flutter_rules() {
        // 需要设备：补 -s，shell 后面整段当一个参数。
        assert_eq!(
            example_args("shell wm size", Some("cd26c0b")),
            vec!["-s", "cd26c0b", "shell", "wm size"]
        );
        // 不需要设备：不补 -s，按空白切分。
        assert_eq!(example_args("devices -l", None), vec!["devices", "-l"]);
        // 带管道和引号的一段原样留给手机端 shell，别在本地拆开。
        let long =
            "shell dumpsys activity activities | grep -E 'ResumedActivity|topResumedActivity'";
        assert_eq!(
            example_args(long, Some("s1")),
            vec![
                "-s",
                "s1",
                "shell",
                "dumpsys activity activities | grep -E 'ResumedActivity|topResumedActivity'"
            ]
        );
        // 手写带 adb 前缀的写法也要能跑。
        assert_eq!(example_args("adb version", None), vec!["version"]);
    }

    /// 真机实测的 `adb mdns services` 输出（本机 37.0.3 原样）：
    /// 除了三行无线调试，还有一行 `adb-bb0c022c _adb._tcp 192.168.1.116:5555`。
    /// 原来按 `_adb-tls-connect` 过滤，这一行被整条丢掉，界面上那台 5555 设备不显示。
    #[test]
    fn mdns_list_keeps_legacy_5555_service() {
        let service = |instance: &str, kind: &str, address: &str| adb::MdnsService {
            kind: kind.to_string(),
            address: address.to_string(),
            instance: instance.to_string(),
        };
        let list = mdns_devices(vec![
            service(
                "adb-bb0c022c-Pj0nX2",
                "_adb-tls-connect._tcp",
                "192.168.1.116:39339",
            ),
            service(
                "adb-4898d106-6o5tOo",
                "_adb-tls-connect._tcp",
                "192.168.1.117:38455",
            ),
            service(
                "adb-4898d106-6o5tOo (2)",
                "_adb-tls-connect._tcp",
                "192.168.1.117:42175",
            ),
            service("adb-bb0c022c", "_adb._tcp", "192.168.1.116:5555"),
            // 配对端口不是设备，不能进列表。
            service(
                "adb-bb0c022c",
                "_adb-tls-pairing._tcp",
                "192.168.1.116:41234",
            ),
        ]);
        let serials: Vec<&str> = list.iter().map(|device| device.serial.as_str()).collect();
        assert_eq!(
            serials,
            vec![
                "192.168.1.116:39339",
                "192.168.1.117:38455",
                "192.168.1.117:42175",
                "192.168.1.116:5555",
            ]
        );
        let legacy = list
            .iter()
            .find(|device| device.serial == "192.168.1.116:5555")
            .expect("老式 _adb._tcp 行要留下来");
        assert_eq!(legacy.device, "adb-bb0c022c", "实例名要留，副标题照着显示");
        assert_eq!(
            legacy.hardware_id,
            Some("bb0c022c".to_string()),
            "老式服务从实例名提取设备 ID"
        );
        assert!(legacy.wifi);
        assert_eq!(legacy.origin, Origin::Mdns);

        let tls = list
            .iter()
            .find(|device| device.serial == "192.168.1.117:38455")
            .expect("无线调试服务行要留下来");
        assert_eq!(
            tls.hardware_id,
            Some("4898d106".to_string()),
            "无线调试服务丢掉随机后缀后取第一段 ID"
        );
        let tls_dup = list
            .iter()
            .find(|device| device.serial == "192.168.1.117:42175")
            .expect("重名 (2) 行也要留下来");
        assert_eq!(
            tls_dup.hardware_id,
            Some("4898d106".to_string()),
            "去重名序号后再提取 ID"
        );
    }

    #[test]
    fn mdns_instance_id_parses_all_name_shapes() {
        assert_eq!(
            mdns_instance_id("adb-4898d106"),
            Some("4898d106".to_string())
        );
        assert_eq!(
            mdns_instance_id("adb-4898d106-6o5tOo"),
            Some("4898d106".to_string())
        );
        assert_eq!(
            mdns_instance_id("adb-4898d106-6o5tOo (2)"),
            Some("4898d106".to_string())
        );
        // 没有 adb- 前缀、或 ID 段为空时不硬塞身份。
        assert_eq!(mdns_instance_id("studio-ab12cd34"), None);
        assert_eq!(mdns_instance_id("adb-"), None);
    }

    #[test]
    fn dedupes_mdns_transport_of_the_same_handset() {
        let handset = |serial: &str| Device {
            serial: serial.to_string(),
            hardware_id: Some("bb0c022c".to_string()),
            connected: true,
            wifi: true,
            ..Default::default()
        };
        let mut devices = vec![
            handset("192.168.1.116:41363"),
            handset("adb-bb0c022c-Pj0nX2._adb-tls-connect._tcp"),
        ];
        dedupe_mdns_transports(&mut devices);
        assert_eq!(devices.len(), 1, "同一台手机只留 ip:port 那条");
        assert_eq!(devices[0].serial, "192.168.1.116:41363");
    }

    #[test]
    fn keeps_mdns_transport_when_it_is_the_only_one() {
        let mut devices = vec![Device {
            serial: "adb-bb0c022c-Pj0nX2._adb-tls-connect._tcp".to_string(),
            hardware_id: Some("bb0c022c".to_string()),
            connected: true,
            wifi: true,
            ..Default::default()
        }];
        dedupe_mdns_transports(&mut devices);
        assert_eq!(devices.len(), 1, "只靠无线调试连着时不能被去重掉");
    }

    #[test]
    fn keeps_same_model_phones_without_hardware_id() {
        // 硬件号读不到时宁可多一条，也不把两台同型号手机并成一台。
        let mut devices = vec![
            Device {
                serial: "192.168.1.116:41363".to_string(),
                model: "22021211RC".to_string(),
                connected: true,
                wifi: true,
                ..Default::default()
            },
            Device {
                serial: "adb-xxxxxxxx-Pj0nX2._adb-tls-connect._tcp".to_string(),
                model: "22021211RC".to_string(),
                connected: true,
                wifi: true,
                ..Default::default()
            },
        ];
        dedupe_mdns_transports(&mut devices);
        assert_eq!(devices.len(), 2);
    }

    #[test]
    fn mdns_row_is_hidden_once_the_same_phone_is_connected() {
        let connected = vec![Device {
            serial: "adb-bb0c022c-Pj0nX2._adb-tls-connect._tcp".to_string(),
            connected: true,
            wifi: true,
            ..Default::default()
        }];
        let same = Device {
            serial: "192.168.1.116:41363".to_string(),
            device: "adb-bb0c022c-Pj0nX2".to_string(),
            origin: Origin::Mdns,
            ..Default::default()
        };
        assert!(mdns_already_connected(&same, &connected));

        // 别的实例（另一台手机）还是要照常列出来。
        let other = Device {
            serial: "192.168.1.117:38455".to_string(),
            device: "adb-4898d106-6o5tOo".to_string(),
            origin: Origin::Mdns,
            ..Default::default()
        };
        assert!(!mdns_already_connected(&other, &connected));
    }

    /// 手机侧 mDNS 重名时，传输的 serial 和发现的服务名会各带 ` (2)`：一边有一边没有时
    /// 也要认成同一台，否则连着的那台会在 mDNS 区多列一行。
    #[test]
    fn mdns_row_matches_across_dup_suffix() {
        let connected = vec![Device {
            serial: "adb-bb0c022c-Pj0nX2 (2)._adb-tls-connect._tcp".to_string(),
            connected: true,
            wifi: true,
            ..Default::default()
        }];
        let service = Device {
            serial: "192.168.1.116:41363".to_string(),
            device: "adb-bb0c022c-Pj0nX2".to_string(),
            origin: Origin::Mdns,
            ..Default::default()
        };
        assert!(mdns_already_connected(&service, &connected));

        let suffixed = Device {
            device: "adb-bb0c022c-Pj0nX2 (2)".to_string(),
            ..service.clone()
        };
        assert!(mdns_already_connected(&suffixed, &connected));
    }
}

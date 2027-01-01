//! 数据模型：设备、命令任务、界面配置。

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// `adb devices` 里设备的状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DevState {
    /// `device`：已授权、可用。
    Device,
    /// `offline` / `no device`
    #[default]
    Offline,
    /// `unauthorized`：手机上还没点允许。
    Unauthorized,
    /// 其它未识别状态。
    Other,
}

impl DevState {
    pub fn parse(text: &str) -> Self {
        match text {
            "device" => Self::Device,
            "offline" | "no" => Self::Offline,
            "unauthorized" => Self::Unauthorized,
            _ => Self::Other,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Device => "device",
            Self::Offline => "offline",
            Self::Unauthorized => "unauthorized",
            Self::Other => "unknown",
        }
    }
}

/// 设备条目的来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Origin {
    /// `adb devices` 列出来的。
    #[default]
    Connected,
    /// 局域网 mDNS 扫描发现的。
    Mdns,
    /// 本地保存的历史设备。
    History,
}

/// 一台设备（也在历史记录里复用）。
#[derive(Debug, Clone, Default)]
pub struct Device {
    pub serial: String,
    pub state: DevState,
    pub product: String,
    pub model: String,
    pub device: String,
    pub transport_id: String,
    pub brand: String,
    pub market_name: String,
    /// 设备的稳定标识（ro.serialno / ro.boot.serialno / android_id）。
    pub hardware_id: Option<String>,
    /// 用户在设置里给设备起的名字（存在手机上）。
    pub custom_name: Option<String>,
    /// 最近一次连接的时间戳（毫秒）。
    pub last_seen: i64,
    /// 是否为网络设备（serial 里带端口）。
    pub wifi: bool,
    /// 当前是否真的连上了。
    pub connected: bool,
    pub origin: Origin,
}

impl Device {
    /// 身份标识：优先硬件 ID，退化到 serial。
    pub fn identity_key(&self) -> &str {
        match self.hardware_id.as_deref() {
            Some(id) if !id.is_empty() => id,
            _ => &self.serial,
        }
    }

    /// 两台设备是否指同一台机器。
    pub fn is_same(&self, other: &Device) -> bool {
        match (self.hardware_id.as_deref(), other.hardware_id.as_deref()) {
            (Some(a), Some(b)) if !a.is_empty() && !b.is_empty() => a == b,
            _ => self.serial == other.serial,
        }
    }

    /// 设备真实名字，例如 “Xiaomi · 12” 或 “OnePlus · 9”。
    pub fn real_name(&self) -> String {
        let brand = meaningful(&self.brand);
        let market = meaningful(&self.market_name);
        let model = meaningful(&self.model);

        match market {
            Some(market) if Some(market) != model || brand.is_some() => Some(match brand {
                Some(brand) => format!("{brand} · {market}"),
                None => market.to_string(),
            }),
            _ => match model {
                Some(model) => Some(match brand {
                    Some(brand) => format!("{brand} · {model}"),
                    None => model.to_string(),
                }),
                None => meaningful(&self.product).map(capitalize),
            },
        }
        .unwrap_or_else(|| self.serial.clone())
    }

    /// 界面上显示的名字：自定义名 > 真实名字 > serial。
    pub fn display_name(&self) -> String {
        match self.custom_name.as_deref().map(str::trim) {
            Some(name) if !name.is_empty() => name.to_string(),
            _ => self.real_name(),
        }
    }
}

fn meaningful(value: &str) -> Option<&str> {
    let value = value.trim();
    if value.is_empty()
        || value.eq_ignore_ascii_case("unknown")
        || value.eq_ignore_ascii_case("null")
    {
        None
    } else {
        Some(value)
    }
}

fn capitalize(value: &str) -> String {
    let mut chars = value.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// `ip:port` 拆成两段，给「填入顶部输入框」用。端口不是纯数字、或者没端口就不拆
/// （USB 设备的 serial、`emulator-5554` 这种都落到这里，按钮也就不出现）。
pub fn split_host_port(serial: &str) -> Option<(String, String)> {
    let (host, port) = serial.rsplit_once(':')?;
    if host.trim().is_empty() || port.is_empty() {
        return None;
    }
    if !port.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    match port.parse::<u32>() {
        Ok(number) if (1..=65535).contains(&number) => Some((host.to_string(), port.to_string())),
        _ => None,
    }
}

/// 能不能进历史：只有 `ip:port` 这种网络地址才算。USB 串号（`bb0c022c`）、
/// `emulator-5554` 和 mDNS 服务名（`adb-xxx._adb-tcp._tcp`）都不算。
pub fn is_network_serial(serial: &str) -> bool {
    split_host_port(serial).is_some()
}

/// 一条命令记录（右侧控制台的输出单元）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskStatus {
    Running,
    Ok,
    Failed,
}

#[derive(Debug, Clone)]
pub struct CmdTask {
    pub id: u64,
    pub cmd: String,
    pub output: String,
    pub status: TaskStatus,
    /// 只有从命令框执行出来的任务才带这个：有它才允许「填入输入框」和「重跑」。
    /// 刷新设备、改名、配对这类内部任务没有，界面上两个按钮置灰。
    pub rerun: Option<Rerun>,
}

/// 命令框里一条命令解析后的动作。
#[derive(Debug, Clone)]
pub enum CmdAction {
    Adb(Vec<String>),
    Scrcpy(Vec<String>),
    Install(String),
    Push(String),
    Shizuku,
    Brevent,
    Tcpip,
    /// 关闭无线调试端口（`adb usb`），adbd 退回 USB 模式。
    Usb,
}

/// 让一条已执行的命令能原样再来一遍。
///
/// 存的是解析好的 [`CmdAction`] 而不是命令字符串：字符串再解析一遍会把 `scrcpy -s x` 解释成
/// 又一层 `-s`，`push` 也会掉进普通 adb 分支。`source` 是用户当初敲的原文，回填用。
#[derive(Debug, Clone)]
pub struct Rerun {
    pub serial: String,
    pub action: CmdAction,
    pub source: String,
    /// 原本这条命令的超时：install / push 给 300 秒，其余 120 秒。
    pub timeout: Duration,
}

/// scrcpy `--keyboard` 的取值（v5.0.1 文档：disabled / sdk / uhid / aoa）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KeyboardMode {
    /// `sdk`：走 Android 系统接口发按键事件，scrcpy 的默认值。
    #[default]
    Sdk,
    /// `uhid`：用设备内核 UHID 模块模拟实体 HID 键盘。
    Uhid,
    /// `aoa`：用 AOAv2 协议模拟实体键盘，仅 USB 可用。
    Aoa,
    /// `disabled`：不发送键盘输入。
    Disabled,
}

impl KeyboardMode {
    /// 下拉里的四档，标签是界面上显示的文字。
    pub const MODES: &'static [(KeyboardMode, &'static str)] = &[
        (Self::Sdk, "SDK (default)"),
        (Self::Uhid, "UHID"),
        (Self::Aoa, "AOA"),
        (Self::Disabled, "Disabled"),
    ];

    /// 写进 `settings.ini` 的值，也是 `--keyboard=<mode>` 的参数。
    pub fn key(self) -> &'static str {
        match self {
            Self::Sdk => "sdk",
            Self::Uhid => "uhid",
            Self::Aoa => "aoa",
            Self::Disabled => "disabled",
        }
    }

    pub fn parse(text: &str) -> Self {
        match text.trim().to_ascii_lowercase().as_str() {
            "uhid" => Self::Uhid,
            "aoa" => Self::Aoa,
            "disabled" => Self::Disabled,
            _ => Self::Sdk,
        }
    }
}

/// scrcpy 的几项开关、码率和键盘输入方式。
#[derive(Debug, Clone, Copy)]
pub struct ScrcpyOptions {
    pub bitrate: u32,
    pub turn_screen_off: bool,
    pub show_touches: bool,
    pub stay_awake: bool,
    /// 对应 `--keyboard`；默认 `Sdk` 时 scrcpy 不加这个参数。
    pub keyboard: KeyboardMode,
}

impl Default for ScrcpyOptions {
    fn default() -> Self {
        Self {
            bitrate: 8,
            turn_screen_off: true,
            show_touches: true,
            stay_awake: true,
            keyboard: KeyboardMode::Sdk,
        }
    }
}

impl ScrcpyOptions {
    pub const BITRATES: &'static [(u32, &'static str)] = &[
        (1, "1 Mbps"),
        (2, "2 Mbps"),
        (4, "4 Mbps"),
        (8, "8 Mbps"),
        (16, "16 Mbps"),
        (32, "32 Mbps"),
        (64, "64 Mbps"),
        (128, "128 Mbps"),
    ];
}

/// 界面主题。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemeMode {
    pub fn key(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    pub fn parse(text: &str) -> Self {
        match text {
            "light" => Self::Light,
            "dark" => Self::Dark,
            _ => Self::System,
        }
    }
}

/// 整个应用的配置，落盘在 `%APPDATA%\adbtools-rust\settings.ini`。
#[derive(Debug, Clone)]
pub struct Config {
    pub theme: ThemeMode,
    pub history: Vec<Device>,
    /// 设备硬件 ID 与自定义名字的缓存，避免每次刷新都去手机里读。
    pub aliases: Vec<(String, String)>,
    pub scrcpy: ScrcpyOptions,
    /// 手动指定的 adb 路径（留空自动查找）。
    pub adb_path: String,
    /// 手动指定的 scrcpy 路径（留空自动查找）。
    pub scrcpy_path: String,
    /// 点窗口的关闭按钮时藏到托盘，而不是真退出。
    pub close_to_tray: bool,
    /// 启动时去 GitHub 查一次新版本。
    pub check_updates: bool,
    /// 上次查询更新的时间（毫秒），用来把自动检查节流到每天一次。
    pub update_check_ms: i64,
    /// setup 安装版发现新版本后自动下载并静默安装（便携版不生效）。
    pub auto_install_update: bool,
    /// mDNS 自动扫描的正常间隔（秒）；连续失败两次后会临时退避到 5 分钟。
    pub mdns_interval_secs: u32,
    /// 在线设备列表自动刷新的间隔（秒）。
    pub devices_interval_secs: u32,
    /// 是否按 `mdns_interval_secs` 自动扫描局域网 mDNS 设备；关闭后只能手动刷新。
    pub mdns_auto_refresh: bool,
    /// 是否按 `devices_interval_secs` 自动刷新在线设备列表；关闭后只能手动刷新。
    pub devices_auto_refresh: bool,
}

/// mDNS 正常扫描间隔的合法范围：下限避免频繁卡 6 秒超时，上限不超过 5 分钟。
pub const MDNS_INTERVAL_MIN: u32 = 10;
pub const MDNS_INTERVAL_MAX: u32 = 300;
pub const MDNS_INTERVAL_DEFAULT: u32 = 30;

/// 在线设备自动刷新间隔的合法范围：下限避免频繁拉起 adb，上限不超过 5 分钟。
pub const DEVICES_INTERVAL_MIN: u32 = 5;
pub const DEVICES_INTERVAL_MAX: u32 = 300;
pub const DEVICES_INTERVAL_DEFAULT: u32 = 30;

impl Default for Config {
    fn default() -> Self {
        Self {
            theme: ThemeMode::System,
            history: Vec::new(),
            aliases: Vec::new(),
            scrcpy: ScrcpyOptions::default(),
            adb_path: String::new(),
            scrcpy_path: String::new(),
            close_to_tray: true,
            check_updates: true,
            update_check_ms: 0,
            auto_install_update: true,
            mdns_interval_secs: MDNS_INTERVAL_DEFAULT,
            devices_interval_secs: DEVICES_INTERVAL_DEFAULT,
            mdns_auto_refresh: true,
            devices_auto_refresh: true,
        }
    }
}

impl Config {
    pub fn alias_of(&self, device: &Device) -> Option<&str> {
        let key = device.identity_key();
        self.aliases
            .iter()
            .find(|(k, _)| k == key || k == &device.serial)
            .map(|(_, v)| v.as_str())
    }

    pub fn set_alias(&mut self, key: &str, name: Option<&str>) {
        self.aliases.retain(|(k, _)| k != key);
        if let Some(name) = name {
            let name = name.trim();
            if !name.is_empty() {
                self.aliases.push((key.to_string(), name.to_string()));
            }
        }
    }
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

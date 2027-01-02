//! 配置读写：一个简单、可读、没有外部依赖的 ini 风格文件。

use std::fs;
use std::path::PathBuf;

use crate::model::{
    is_network_serial, now_ms, Config, DevState, Device, KeyboardMode, Origin, ScrcpyOptions,
    ThemeMode, DEVICES_INTERVAL_DEFAULT, DEVICES_INTERVAL_MAX, DEVICES_INTERVAL_MIN,
    MDNS_INTERVAL_DEFAULT, MDNS_INTERVAL_MAX, MDNS_INTERVAL_MIN,
};

const FILE_NAME: &str = "settings.ini";

pub fn config_path() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("adbtools-rust").join(FILE_NAME)
}

pub fn load() -> Config {
    let path = config_path();
    match fs::read_to_string(&path) {
        Ok(text) => {
            let config = parse(&text);
            // 老版本把 USB 串号也写进过历史，读的时候会被丢掉；顺手把干净内容写回去，
            // 免得脏条目一直留在文件里等下次别的改动才被清掉。
            if count_device_lines(&text) > config.history.len() {
                save(&config);
            }
            config
        }
        Err(_) => Config::default(),
    }
}

/// 配置文本里 `device=` 的条数，用来判断读进来时有没有丢条目。
fn count_device_lines(text: &str) -> usize {
    text.lines()
        .filter(|line| line.trim_end_matches('\r').starts_with("device="))
        .count()
}

pub fn save(config: &Config) {
    let path = config_path();
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let text = serialize(config);
    // 先写临时文件再替换，避免写到一半崩溃留下坏配置。
    let tmp = path.with_extension("tmp");
    if fs::write(&tmp, text).is_ok() {
        let _ = fs::rename(&tmp, &path);
    }
}

fn serialize(config: &Config) -> String {
    let mut out = String::new();
    out.push_str("# adbtools-rust settings\n");
    out.push_str(&format!("theme={}\n", config.theme.key()));
    out.push_str(&format!("scrcpy.bitrate={}\n", config.scrcpy.bitrate));
    out.push_str(&format!(
        "scrcpy.turnScreenOff={}\n",
        config.scrcpy.turn_screen_off as u8
    ));
    out.push_str(&format!(
        "scrcpy.showTouches={}\n",
        config.scrcpy.show_touches as u8
    ));
    out.push_str(&format!(
        "scrcpy.stayAwake={}\n",
        config.scrcpy.stay_awake as u8
    ));
    out.push_str(&format!(
        "scrcpy.keyboard={}\n",
        config.scrcpy.keyboard.key()
    ));
    out.push_str(&format!(
        "window.closeToTray={}\n",
        config.close_to_tray as u8
    ));
    out.push_str(&format!(
        "update.autoCheck={}\n",
        config.check_updates as u8
    ));
    out.push_str(&format!(
        "update.autoInstall={}\n",
        config.auto_install_update as u8
    ));
    if config.update_check_ms > 0 {
        out.push_str(&format!("update.lastCheck={}\n", config.update_check_ms));
    }
    out.push_str(&format!(
        "mdns.intervalSecs={}\n",
        config.mdns_interval_secs
    ));
    out.push_str(&format!(
        "devices.intervalSecs={}\n",
        config.devices_interval_secs
    ));
    out.push_str(&format!(
        "mdns.autoRefresh={}\n",
        config.mdns_auto_refresh as u8
    ));
    out.push_str(&format!(
        "devices.autoRefresh={}\n",
        config.devices_auto_refresh as u8
    ));
    if !config.adb_path.trim().is_empty() {
        out.push_str(&format!("tool.adb={}\n", escape(&config.adb_path)));
    }
    if !config.scrcpy_path.trim().is_empty() {
        out.push_str(&format!("tool.scrcpy={}\n", escape(&config.scrcpy_path)));
    }
    for (key, name) in &config.aliases {
        out.push_str(&format!("alias={}\t{}\n", escape(key), escape(name)));
    }
    for device in &config.history {
        out.push_str(&format!(
            "device={}\n",
            [
                escape(&device.serial),
                escape(device.hardware_id.as_deref().unwrap_or("")),
                escape(&device.product),
                escape(&device.model),
                escape(&device.device),
                escape(&device.brand),
                escape(&device.market_name),
                device.last_seen.to_string(),
            ]
            .join("\t")
        ));
    }
    out
}

fn parse(text: &str) -> Config {
    let mut config = Config::default();
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key {
            "theme" => config.theme = ThemeMode::parse(value),
            "scrcpy.bitrate" => {
                if let Ok(bitrate) = value.trim().parse::<u32>() {
                    config.scrcpy.bitrate = bitrate.max(1);
                }
            }
            "scrcpy.turnScreenOff" => config.scrcpy.turn_screen_off = value.trim() == "1",
            "scrcpy.showTouches" => config.scrcpy.show_touches = value.trim() == "1",
            "scrcpy.stayAwake" => config.scrcpy.stay_awake = value.trim() == "1",
            "scrcpy.keyboard" => config.scrcpy.keyboard = KeyboardMode::parse(value),
            "window.closeToTray" => config.close_to_tray = value.trim() == "1",
            "update.autoCheck" => config.check_updates = value.trim() == "1",
            "update.autoInstall" => config.auto_install_update = value.trim() != "0",
            "update.lastCheck" => config.update_check_ms = value.trim().parse().unwrap_or(0),
            "mdns.intervalSecs" => {
                config.mdns_interval_secs = value
                    .trim()
                    .parse::<u32>()
                    .unwrap_or(MDNS_INTERVAL_DEFAULT)
                    .clamp(MDNS_INTERVAL_MIN, MDNS_INTERVAL_MAX);
            }
            "devices.intervalSecs" => {
                config.devices_interval_secs = value
                    .trim()
                    .parse::<u32>()
                    .unwrap_or(DEVICES_INTERVAL_DEFAULT)
                    .clamp(DEVICES_INTERVAL_MIN, DEVICES_INTERVAL_MAX);
            }
            "mdns.autoRefresh" => config.mdns_auto_refresh = value.trim() != "0",
            "devices.autoRefresh" => config.devices_auto_refresh = value.trim() != "0",
            "tool.adb" => config.adb_path = unescape(value),
            "tool.scrcpy" => config.scrcpy_path = unescape(value),
            "alias" => {
                let mut parts = value.splitn(2, '\t');
                let key = parts.next().map(unescape).unwrap_or_default();
                let name = parts.next().map(unescape).unwrap_or_default();
                if !key.is_empty() && !name.is_empty() {
                    config.aliases.push((key, name));
                }
            }
            "device" => {
                let fields: Vec<String> = value.split('\t').map(unescape).collect();
                if fields.len() < 8 || fields[0].is_empty() {
                    continue;
                }
                // 历史只收网络地址：老版本把 USB 串号（`d76a415d` 这种）也写进来过，
                // 读的时候直接丢掉，下次保存就顺手清干净了。
                if !is_network_serial(&fields[0]) {
                    continue;
                }
                config.history.push(Device {
                    serial: fields[0].clone(),
                    hardware_id: (!fields[1].is_empty()).then(|| fields[1].clone()),
                    product: fields[2].clone(),
                    model: fields[3].clone(),
                    device: fields[4].clone(),
                    brand: fields[5].clone(),
                    market_name: fields[6].clone(),
                    last_seen: fields[7].parse().unwrap_or_else(|_| now_ms()),
                    wifi: true,
                    connected: false,
                    state: DevState::Offline,
                    origin: Origin::History,
                    transport_id: String::new(),
                    custom_name: None,
                });
            }
            _ => {}
        }
    }
    config.scrcpy = ScrcpyOptions {
        bitrate: config.scrcpy.bitrate.clamp(1, 512),
        ..config.scrcpy
    };
    config.mdns_interval_secs = config
        .mdns_interval_secs
        .clamp(MDNS_INTERVAL_MIN, MDNS_INTERVAL_MAX);
    config.devices_interval_secs = config
        .devices_interval_secs
        .clamp(DEVICES_INTERVAL_MIN, DEVICES_INTERVAL_MAX);
    config
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '%' => out.push_str("%25"),
            '\t' => out.push_str("%09"),
            '\n' => out.push_str("%0A"),
            '\r' => out.push_str("%0D"),
            other => out.push(other),
        }
    }
    out
}

fn unescape(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        // 用 `get` 取那两位十六进制：手写的 `%` 后面直接跟中文（`D:\100%纯净版\adb.exe`）
        // 时，按字节切片会落在字符中间，`&text[i + 1..i + 3]` 直接 panic（启动即崩）。
        // 落在字符边界外就当成普通字符，原样保留。
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Some(hex) = text.get(i + 1..i + 3) {
                if let Ok(byte) = u8::from_str_radix(hex, 16) {
                    out.push(byte as char);
                    i += 3;
                    continue;
                }
            }
        }
        let ch = text[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 历史只收网络地址：USB 串号行（老版本写进去的）读的时候直接丢掉。
    #[test]
    fn parse_drops_usb_history_rows() {
        let text = [
            "device=192.168.1.122:5555\tbb0c022c\tmunch\t22021211RC\tmunch\tRedmi\tRedmi K40S\t1798609882780",
            "device=d76a415d\td76a415d\tdipper\tMI 8\tdipper\tXiaomi\t\t1798609882780",
        ]
        .join("\n");
        let config = parse(&text);
        assert_eq!(config.history.len(), 1);
        assert_eq!(config.history[0].serial, "192.168.1.122:5555");
        assert!(config.history[0].wifi);
        assert_eq!(
            config.history[0].hardware_id.as_deref(),
            Some("bb0c022c"),
            "网络地址条目的硬件 ID 要保留，靠它和在线设备对上"
        );
    }

    /// 读配置时条目被丢掉（USB 串号行）就靠这个行数差看出来，好把干净内容写回去。
    #[test]
    fn device_line_count_detects_dropped_rows() {
        let text = [
            "# adbtools-rust settings",
            "device=192.168.1.122:5555\tbb0c022c\tmunch\t22021211RC\tmunch\tRedmi\tRedmi K40S\t1",
            "device=d76a415d\td76a415d\tdipper\tMI 8\tdipper\tXiaomi\t\t2",
            "alias=bb0c022c\t主力机",
        ]
        .join("\n");
        assert_eq!(count_device_lines(&text), 2);
        assert_eq!(parse(&text).history.len(), 1);
        assert_eq!(count_device_lines(""), 0);
    }

    /// `update.autoInstall` 默认开启；关掉再读回来保持不变；老配置缺这一行时按默认开启。
    #[test]
    fn auto_install_update_round_trips() {
        let mut config = Config::default();
        assert!(config.auto_install_update);
        assert!(serialize(&config).contains("update.autoInstall=1\n"));

        config.auto_install_update = false;
        let text = serialize(&config);
        assert!(text.contains("update.autoInstall=0\n"));
        assert!(!parse(&text).auto_install_update);

        // 老配置文件没有这一行：保持默认开启，和升级前行为一致。
        assert!(parse("update.autoCheck=1\n").auto_install_update);
    }

    /// 写回去再读回来，历史条目不该丢字段。
    #[test]
    fn history_round_trips() {
        let mut config = Config::default();
        config.history.push(Device {
            serial: "192.168.1.118:5555".to_string(),
            hardware_id: Some("android_id:5db13f506b3d2d1b".to_string()),
            product: "a53x".to_string(),
            model: "SM-A536E".to_string(),
            device: "a53x".to_string(),
            brand: "Samsung".to_string(),
            market_name: String::new(),
            last_seen: 1798427516651,
            wifi: true,
            origin: Origin::History,
            ..Default::default()
        });
        let text = serialize(&config);
        let back = parse(&text);
        assert_eq!(back.history.len(), 1);
        assert_eq!(back.history[0].serial, "192.168.1.118:5555");
        assert_eq!(
            back.history[0].hardware_id.as_deref(),
            Some("android_id:5db13f506b3d2d1b")
        );
        assert_eq!(back.history[0].last_seen, 1798427516651);
    }

    /// 默认配置写出 `scrcpy.keyboard=sdk`；各档写进去再读回来不变，未知值回落 sdk。
    #[test]
    fn keyboard_mode_round_trips() {
        let mut config = Config::default();
        assert!(serialize(&config).contains("scrcpy.keyboard=sdk\n"));

        for (mode, key) in [
            (KeyboardMode::Uhid, "uhid"),
            (KeyboardMode::Aoa, "aoa"),
            (KeyboardMode::Disabled, "disabled"),
            (KeyboardMode::Sdk, "sdk"),
        ] {
            config.scrcpy.keyboard = mode;
            let text = serialize(&config);
            assert!(text.contains(&format!("scrcpy.keyboard={key}\n")), "{text}");
            assert_eq!(parse(&text).scrcpy.keyboard, mode);
        }

        assert_eq!(
            parse("scrcpy.keyboard=foo\n").scrcpy.keyboard,
            KeyboardMode::Sdk
        );
        // 老配置文件没有这一行：保持默认的 sdk，行为和升级前一致。
        assert_eq!(
            parse("scrcpy.bitrate=8\n").scrcpy.keyboard,
            KeyboardMode::Sdk
        );
    }

    /// 写出去的转义必须能原样读回来：`%` 自己也要靠 `%25` 才能穿过 ini。
    #[test]
    fn escapes_round_trip() {
        let raw = "D:\\100%\\工具\\adb.exe\tx\ny";
        assert_eq!(unescape(&escape(raw)), raw);
    }

    /// 手写的配置里 `%` 后面直接跟多字节字符时，按字节切两位十六进制会落在字符中间。
    /// 这里以前会 panic，而它跑在启动读配置的路径上：整个程序再也起不来。
    #[test]
    fn percent_before_multibyte_char_does_not_panic() {
        let text = "D:\\100%纯净版\\scrcpy.exe";
        assert_eq!(unescape(text), text);
    }

    /// 走一遍真正的入口：`parse` 是 `load` 处理 settings.ini 的地方。
    #[test]
    fn parse_keeps_path_with_percent_before_chinese() {
        let config = parse("tool.scrcpy=D:\\100%纯净版\\scrcpy.exe\n");
        assert_eq!(config.scrcpy_path, "D:\\100%纯净版\\scrcpy.exe");
    }
}

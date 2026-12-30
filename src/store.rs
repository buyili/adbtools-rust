//! 配置读写：一个简单、可读、没有外部依赖的 ini 风格文件。

use std::fs;
use std::path::PathBuf;

use crate::model::{
    now_ms, Config, DevState, Device, Origin, ScrcpyOptions, ThemeMode, DEVICES_INTERVAL_DEFAULT,
    DEVICES_INTERVAL_MAX, DEVICES_INTERVAL_MIN, MDNS_INTERVAL_DEFAULT, MDNS_INTERVAL_MAX,
    MDNS_INTERVAL_MIN,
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
        Ok(text) => parse(&text),
        Err(_) => Config::default(),
    }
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
        "window.closeToTray={}\n",
        config.close_to_tray as u8
    ));
    out.push_str(&format!(
        "update.autoCheck={}\n",
        config.check_updates as u8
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
            "window.closeToTray" => config.close_to_tray = value.trim() == "1",
            "update.autoCheck" => config.check_updates = value.trim() == "1",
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
                config.history.push(Device {
                    serial: fields[0].clone(),
                    hardware_id: (!fields[1].is_empty()).then(|| fields[1].clone()),
                    product: fields[2].clone(),
                    model: fields[3].clone(),
                    device: fields[4].clone(),
                    brand: fields[5].clone(),
                    market_name: fields[6].clone(),
                    last_seen: fields[7].parse().unwrap_or_else(|_| now_ms()),
                    wifi: fields[0].contains(':'),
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

    /// 写出去的转义必须能原样读回来：`%` 自己也要靠 `%25` 才能穿过 ini。
    #[test]
    fn escapes_round_trip() {
        let raw = "D:\\100%\\工具\\adb.exe\tx\ny";
        assert_eq!(unescape(&escape(raw)), raw);
    }

    /// 手写的配置里 `%` 后面直接跟多字节字符时，按字节切两位十六进制会落在字符中间。
    /// 以前这里会 panic，而它跑在启动读配置的路径上：整个程序再也起不来。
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

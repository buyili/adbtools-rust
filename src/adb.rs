//! adb 命令行封装：设备发现、连接、配对、安装、推送，以及一些设备侧快捷操作。

use std::io::Read;
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use crate::model::{DevState, Device};

#[derive(Debug, Default, Clone)]
pub struct Out {
    pub stdout: String,
    pub stderr: String,
    pub ok: bool,
}

impl Out {
    /// 把 stdout 和 stderr 合并成一段给人看的文本。
    pub fn text(&self) -> String {
        let mut text = String::new();
        if !self.stdout.trim().is_empty() {
            text.push_str(self.stdout.trim_end());
        }
        if !self.stderr.trim().is_empty() {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(self.stderr.trim_end());
        }
        text
    }

    /// 既看退出码，也看输出里有没有明显的失败关键字。
    pub fn failed(&self) -> bool {
        if !self.ok {
            return true;
        }
        let text = self.text().to_lowercase();
        ["error:", "exception", "failure [", "failed to", "cannot "]
            .iter()
            .any(|marker| text.contains(marker))
    }
}

pub struct Adb {
    pub exe: String,
}

impl Clone for Adb {
    fn clone(&self) -> Self {
        Self {
            exe: self.exe.clone(),
        }
    }
}

impl Adb {
    pub fn new(exe: impl Into<String>) -> Self {
        Self { exe: exe.into() }
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.exe);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // CREATE_NO_WINDOW：不要弹出黑框。
            command.creation_flags(0x0800_0000);
        }
        command
    }

    pub fn run(&self, args: &[&str]) -> Out {
        let spawned = self
            .command()
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        match spawned {
            Err(err) => Out {
                stderr: format!("无法启动 {}：{err}", self.exe),
                ..Default::default()
            },
            Ok(child) => match child.wait_with_output() {
                Ok(output) => Out {
                    stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                    stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
                    ok: output.status.success(),
                },
                Err(err) => Out {
                    stderr: format!("读取 adb 输出失败：{err}"),
                    ..Default::default()
                },
            },
        }
    }

    /// 带超时的运行：配对、mDNS 这类可能挂住的命令用。
    pub fn run_timeout(&self, args: &[&str], timeout: Duration) -> Out {
        let spawned = self
            .command()
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let mut child = match spawned {
            Err(err) => {
                return Out {
                    stderr: format!("无法启动 {}：{err}", self.exe),
                    ..Default::default()
                }
            }
            Ok(child) => child,
        };

        let start = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) => {
                    if start.elapsed() >= timeout {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Out {
                            stderr: "命令超时".to_string(),
                            ..Default::default()
                        };
                    }
                    sleep(Duration::from_millis(60));
                }
                Err(err) => {
                    return Out {
                        stderr: format!("等待 adb 失败：{err}"),
                        ..Default::default()
                    }
                }
            }
        }

        let mut stdout = String::new();
        let mut stderr = String::new();
        if let Some(mut pipe) = child.stdout.take() {
            let _ = pipe.read_to_string(&mut stdout);
        }
        if let Some(mut pipe) = child.stderr.take() {
            let _ = pipe.read_to_string(&mut stderr);
        }
        let ok = child.wait().map(|status| status.success()).unwrap_or(false);
        Out { stdout, stderr, ok }
    }

    /// 在指定设备上跑一段 shell 脚本。
    pub fn shell(&self, serial: &str, script: &str) -> Out {
        self.run(&["-s", serial, "shell", script])
    }

    /// 设备上已安装的包名，给命令补全用。
    pub fn packages(&self, serial: &str) -> Vec<String> {
        let out = self.run_timeout(
            &["-s", serial, "shell", "pm", "list", "packages"],
            Duration::from_secs(20),
        );
        let mut list: Vec<String> = out
            .stdout
            .lines()
            .filter_map(|line| line.trim().strip_prefix("package:"))
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty())
            .collect();
        list.sort();
        list.dedup();
        list
    }

    /// `adb devices -l`，返回设备列表和原始输出。
    pub fn list_devices(&self) -> (Vec<Device>, String) {
        let out = self.run(&["devices", "-l"]);
        let mut devices = Vec::new();
        for line in out.stdout.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with("List of") || line.starts_with('*') {
                continue;
            }
            let mut parts = line.split_whitespace();
            let (Some(serial), Some(state)) = (parts.next(), parts.next()) else {
                continue;
            };
            // mDNS 的配对服务不是设备。
            if is_mdns_service_serial(serial) {
                continue;
            }
            let mut device = Device {
                serial: serial.to_string(),
                state: DevState::parse(state),
                wifi: serial.contains(':'),
                connected: state == "device",
                ..Default::default()
            };
            for pair in parts {
                let Some((key, value)) = pair.split_once(':') else {
                    continue;
                };
                match key {
                    "product" => device.product = value.to_string(),
                    "model" => device.model = value.to_string(),
                    "device" => device.device = value.to_string(),
                    "transport_id" => device.transport_id = value.to_string(),
                    _ => {}
                }
            }
            devices.push(device);
        }
        (devices, out.text())
    }

    /// 一次 shell 往返把品牌、型号、硬件 ID、别名都读回来。
    pub fn enrich(&self, device: &mut Device) {
        const SCRIPT: &str = "getprop ro.product.brand; \
getprop ro.product.marketname; \
getprop ro.product.model; \
getprop ro.serialno; \
getprop ro.boot.serialno; \
settings get global adb_tools_device_name; \
settings get secure android_id";
        let out = self.shell(&device.serial, SCRIPT);
        if !out.ok {
            return;
        }
        let mut lines: Vec<String> = out.stdout.lines().map(|l| l.trim().to_string()).collect();
        while lines.len() < 7 {
            lines.push(String::new());
        }

        if let Some(brand) = clean(&lines[0]) {
            device.brand = brand;
        }
        if let Some(market) = clean(&lines[1]) {
            device.market_name = market;
        }
        if let Some(model) = clean(&lines[2]) {
            device.model = model;
        }

        let serialno = clean(&lines[3]);
        let bootno = clean(&lines[4]);
        let android_id = clean(&lines[6]).map(|id| format!("android_id:{id}"));
        device.hardware_id = serialno.or(bootno).or(android_id);

        if let Some(name) = decode_alias(&lines[5]) {
            device.custom_name = Some(name);
        }
    }

    pub fn connect(&self, host: &str) -> Out {
        self.run_timeout(&["connect", host], Duration::from_secs(20))
    }

    pub fn pair(&self, host: &str, code: &str) -> PairOutcome {
        let out = self.run_timeout(&["pair", host, code], Duration::from_secs(30));
        let text = out.text();
        let ok = text.to_lowercase().contains("successfully paired");
        let serial = text.find("guid=adb-").and_then(|start| {
            let rest = &text[start + "guid=adb-".len()..];
            rest.split('-').next().map(|s| s.to_string())
        });
        PairOutcome {
            ok,
            message: text,
            serial,
        }
    }

    /// `adb mdns services`，发现局域网里开了无线调试的设备。
    pub fn mdns(&self) -> Result<Vec<MdnsService>, String> {
        let out = self.run_timeout(&["mdns", "services"], Duration::from_secs(6));
        let text = out.text();
        let services: Vec<MdnsService> = out.stdout.lines().filter_map(parse_mdns_line).collect();
        if services.is_empty() && !text.contains("List of discovered mdns services") {
            if text.is_empty() {
                return Err("mDNS 未返回结果".to_string());
            }
            return Err(text);
        }
        Ok(services)
    }

    pub fn install(&self, serial: &str, apk: &str) -> Out {
        self.run_timeout(
            &["-s", serial, "install", "-r", apk],
            Duration::from_secs(300),
        )
    }

    pub fn push(&self, serial: &str, file: &str) -> Out {
        let name = std::path::Path::new(file)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(file);
        let target = format!("/sdcard/ADBTools/{name}");
        self.run_timeout(
            &["-s", serial, "push", "--sync", file, &target],
            Duration::from_secs(600),
        )
    }

    /// 打开无线调试端口。
    pub fn tcpip(&self, serial: &str) -> Out {
        self.run(&["-s", serial, "tcpip", "5555"])
    }

    /// 设备上已经开启的 adb 网络端口。
    /// 设备的 Wi-Fi 地址。
    pub fn ip_address(&self, serial: &str) -> Option<String> {
        let out = self.shell(serial, "ip addr show wlan0");
        let text = out.stdout;
        let start = text.find("inet ")? + "inet ".len();
        let rest = &text[start..];
        let end = rest
            .find(|c: char| c == '/' || c.is_whitespace())
            .unwrap_or(rest.len());
        let ip = rest[..end].trim();
        (!ip.is_empty() && ip.contains('.')).then(|| ip.to_string())
    }

    /// 启动 Shizuku（按版本选择 start.sh 还是 libshizuku.so）。
    pub fn start_shizuku(&self, serial: &str) -> Out {
        let dump = self.shell(serial, "dumpsys package moe.shizuku.privileged.api");
        let text = dump.text();
        if text.contains("Unable to find package") || text.contains("unknown package") {
            return Out {
                stderr: "设备上没有安装 Shizuku".to_string(),
                ..Default::default()
            };
        }

        let version = text
            .split("versionCode=")
            .nth(1)
            .and_then(|rest| {
                let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                digits.parse::<u32>().ok()
            })
            .unwrap_or(0);

        if version < 1086 {
            self.shell(
                serial,
                "sh /storage/emulated/0/Android/data/moe.shizuku.privileged.api/start.sh",
            )
        } else {
            let lib_dir = text
                .split("legacyNativeLibraryDir=")
                .nth(1)
                .and_then(|rest| rest.split_whitespace().next())
                .unwrap_or("");
            let abi = text
                .split("primaryCpuAbi=")
                .nth(1)
                .and_then(|rest| rest.split_whitespace().next())
                .unwrap_or("arm64-v8a");
            if lib_dir.is_empty() || lib_dir == "null" {
                return Out {
                    stderr: "没有找到 Shizuku 的原生库目录".to_string(),
                    ..Default::default()
                };
            }
            self.shell(serial, &format!("sh {lib_dir}/{abi}/libshizuku.so"))
        }
    }

    /// 启动 Brevent。
    pub fn start_brevent(&self, serial: &str) -> Out {
        self.shell(serial, "sh /data/data/me.piebridge.brevent/brevent.sh")
    }

    /// 把自定义名字写到手机里（base64 编码，避免空格和中文在 shell 里出问题）。
    pub fn set_alias(&self, serial: &str, name: &str) -> bool {
        let encoded = format!("b64:{}", base64_encode(name.trim().as_bytes()));
        let out = self.shell(
            serial,
            &format!("settings put global adb_tools_device_name {encoded}"),
        );
        !out.failed()
    }

    pub fn clear_alias(&self, serial: &str) -> bool {
        let out = self.shell(
            serial,
            "settings delete global adb_tools_device_name",
        );
        !out.failed()
    }
}

pub struct PairOutcome {
    pub ok: bool,
    pub message: String,
    pub serial: Option<String>,
}

#[derive(Debug, Clone)]
pub struct MdnsService {
    pub kind: String,
    pub address: String,
    /// mDNS 实例名，例如 `studio-ab12cd34` 或 `adb-bb0c022c-Pj0nX2`。
    pub instance: String,
}

/// `adb-xxxx-xxxx._adb-tls-connect._tcp` 这种是服务名，不是设备序号。
pub fn is_mdns_service_serial(serial: &str) -> bool {
    serial.contains("_adb-tls-") || serial.contains("._tcp")
}

/// 解析 `adb mdns services` 的一行：实例名、服务类型、地址。
///
/// adb 的输出是 TAB 分隔的三列。同名服务有多条记录时，adb 会给实例名加 ` (2)` 这类
/// 后缀，此时整行用空白一切就多出一列、前三列全部错位 —— 之前因此把带后缀的行（常常
/// 正是新开的那个端口）整行丢掉，只留下旧端口的死地址。所以这里先按 TAB 切，
/// 切不出来再退回空白切分并跳过 `(2)`。
fn parse_mdns_line(line: &str) -> Option<MdnsService> {
    let tabbed: Vec<&str> = line
        .split('\t')
        .map(str::trim)
        .filter(|field| !field.is_empty())
        .collect();
    let (instance, kind, address) = if tabbed.len() >= 3 {
        (tabbed[0], tabbed[1], tabbed[2])
    } else {
        let mut parts = line.split_whitespace().filter(|token| !is_dup_suffix(token));
        (parts.next()?, parts.next()?, parts.next()?)
    };
    if !address.contains(':') {
        return None;
    }
    if address.starts_with("0.0.0.0") || address.starts_with("127.0.0.1") {
        return None;
    }
    Some(MdnsService {
        kind: kind.to_string(),
        address: address.to_string(),
        instance: instance.to_string(),
    })
}

/// `(2)` 这种是 adb 给重名服务加的序号，不是一列数据。
fn is_dup_suffix(token: &str) -> bool {
    let Some(inner) = token
        .strip_prefix('(')
        .and_then(|rest| rest.strip_suffix(')'))
    else {
        return false;
    };
    !inner.is_empty() && inner.chars().all(|ch| ch.is_ascii_digit())
}

fn clean(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty()
        || value.eq_ignore_ascii_case("null")
        || value.eq_ignore_ascii_case("unknown")
    {
        None
    } else {
        Some(value.to_string())
    }
}

fn decode_alias(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() || raw.eq_ignore_ascii_case("null") {
        return None;
    }
    if let Some(encoded) = raw.strip_prefix("b64:") {
        let bytes = base64_decode(encoded)?;
        return String::from_utf8(bytes).ok().filter(|s| !s.trim().is_empty());
    }
    Some(raw.to_string())
}

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

pub fn base64_encode(data: &[u8]) -> String {
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(BASE64[(n >> 18) as usize & 63] as char);
        out.push(BASE64[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(BASE64[(n >> 6) as usize & 63] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(BASE64[n as usize & 63] as char);
        } else {
            out.push('=');
        }
    }
    out
}

pub fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let mut bits = 0u32;
    let mut count = 0;
    let mut out = Vec::new();
    for ch in text.bytes() {
        let value = match ch {
            b'A'..=b'Z' => ch - b'A',
            b'a'..=b'z' => ch - b'a' + 26,
            b'0'..=b'9' => ch - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            b'=' | b'\n' | b'\r' | b' ' => continue,
            _ => return None,
        } as u32;
        bits = (bits << 6) | value;
        count += 1;
        if count == 4 {
            out.push((bits >> 16) as u8);
            out.push((bits >> 8) as u8);
            out.push(bits as u8);
            bits = 0;
            count = 0;
        }
    }
    match count {
        2 => out.push((bits >> 4) as u8),
        3 => {
            out.push((bits >> 10) as u8);
            out.push((bits >> 2) as u8);
        }
        _ => {}
    }
    Some(out)
}

#[cfg(test)]
mod mdns_tests {
    use super::parse_mdns_line;

    #[test]
    fn parses_tab_separated_row() {
        let service =
            parse_mdns_line("adb-4898d106-6o5tOo\t_adb-tls-connect._tcp\t192.168.1.117:39173")
                .expect("TAB 分隔的正常行要解析出来");
        assert_eq!(service.instance, "adb-4898d106-6o5tOo");
        assert_eq!(service.kind, "_adb-tls-connect._tcp");
        assert_eq!(service.address, "192.168.1.117:39173");
    }

    /// 真机实测：活着的是 39173，它只出现在带 ` (2)` 后缀的行里；旧代码把这类行丢了，
    /// 只剩 37129 这个连不上的死端口。
    #[test]
    fn keeps_row_with_duplicate_suffix() {
        let service =
            parse_mdns_line("adb-4898d106-6o5tOo (2)\t_adb-tls-connect._tcp\t192.168.1.117:39173")
                .expect("带 (2) 后缀的行不能丢");
        assert_eq!(service.kind, "_adb-tls-connect._tcp");
        assert_eq!(service.address, "192.168.1.117:39173");
    }

    #[test]
    fn falls_back_to_whitespace_without_suffix() {
        let service =
            parse_mdns_line("adb-4898d106-6o5tOo (2) _adb-tls-connect._tcp 192.168.1.117:39173")
                .expect("空格分隔也要兼容");
        assert_eq!(service.instance, "adb-4898d106-6o5tOo");
        assert_eq!(service.address, "192.168.1.117:39173");
    }

    #[test]
    fn skips_header_and_unusable_rows() {
        assert!(parse_mdns_line("List of discovered mdns services").is_none());
        assert!(parse_mdns_line("adb-1\t_adb-tls-connect._tcp\t(no address)").is_none());
        assert!(parse_mdns_line("adb-1\t_adb-tls-connect._tcp\t0.0.0.0:5555").is_none());
        assert!(parse_mdns_line("adb-1\t_adb-tls-connect._tcp\t127.0.0.1:5555").is_none());
        assert!(parse_mdns_line("").is_none());
    }
}

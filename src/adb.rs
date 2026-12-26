//! adb 命令行封装：设备发现、连接、配对、安装、推送，以及一些设备侧快捷操作。

use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::thread::{self, sleep};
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

    /// 失败只认退出码，外加一类明确的 `error:` 前缀行。
    ///
    /// 关键字宽扫不住了：`dumpsys` / `logcat` 的正常输出里天然带
    /// `java.lang.Exception`、`cannot ...` 这些字样，整段扫描会把成功命令判成失败。
    pub fn failed(&self) -> bool {
        if !self.ok {
            return true;
        }
        [&self.stdout, &self.stderr]
            .iter()
            .any(|stream| stream.lines().any(has_error_prefix))
    }
}

/// 一行算不算明确的失败行：可带 `adb:` 前缀，但正文必须以 `error:` 开头。
fn has_error_prefix(line: &str) -> bool {
    let lowered = line.trim().to_ascii_lowercase();
    let rest = lowered
        .strip_prefix("adb:")
        .unwrap_or(lowered.as_str())
        .trim_start();
    rest.starts_with("error:")
}

/// adb 三类「server 没起来 / 起来了就死 / 握手读不到 OKAY」的瞬时故障文案。
///
/// 出现这些字样时 server 往往只是刚崩过一次，再跑一次就好；不是命令本身有问题。
const TRANSIENT: [&str; 3] = [
    "could not read ok from adb server",
    "failed to start daemon",
    "cannot connect to daemon",
];

fn is_transient(out: &Out) -> bool {
    let text = format!("{}\n{}", out.stdout, out.stderr).to_ascii_lowercase();
    TRANSIENT.iter().any(|sign| text.contains(sign))
}

/// 设备列表 6 秒：本机实测 server 冷启动（客户端顺手把 daemon 拉起来）就要 2.1 秒，
/// 得留出余量；真卡死时 6 秒足够判断，界面下一轮 10 秒还会再来一次。
const DEVICES_TIMEOUT: Duration = Duration::from_secs(6);
/// 单台设备的信息补全 6 秒：`getprop` 串一次正常不到 1 秒。
const ENRICH_TIMEOUT: Duration = Duration::from_secs(6);

/// 从参数里取真正的子命令（跳过 `-s <serial>` / `-P <port>` 这类全局前缀），只给超时文案用。
fn command_label(args: &[&str]) -> String {
    let mut index = 0;
    while index < args.len() {
        match args[index] {
            "-s" | "-t" | "-H" | "-P" | "-L" => index += 2,
            "-d" | "-e" => index += 1,
            other => return other.to_string(),
        }
    }
    "adb".to_string()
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
    ///
    /// 关键：stdout/stderr 必须边跑边读。Windows 匿名管道缓冲只有 64 KB，
    /// 子进程写满就阻塞在 write、永不退出，只靠 try_wait 轮询会把正常命令误判成超时
    /// （`dumpsys activity top` 在宿主侧就有 80 KB）。所以 spawn 之后立刻把两条管道
    /// 交给读线程，主线程只负责等退出和判超时。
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

        // 先接管两条管道，再进轮询循环：读线程一直读到底，子进程就不会被缓冲卡住。
        let out_reader = child.stdout.take().map(spawn_reader);
        let err_reader = child.stderr.take().map(spawn_reader);

        let start = Instant::now();
        let mut status = None;
        let mut timed_out = false;
        let mut wait_err = None;
        loop {
            match child.try_wait() {
                Ok(Some(state)) => {
                    status = Some(state);
                    break;
                }
                Ok(None) => {
                    if start.elapsed() >= timeout {
                        let _ = child.kill();
                        let _ = child.wait();
                        timed_out = true;
                        break;
                    }
                    sleep(Duration::from_millis(60));
                }
                Err(err) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    wait_err = Some(format!("等待 adb 失败：{err}"));
                    break;
                }
            }
        }

        // 进程已经结束（或被 kill），管道正常读到 EOF；被 kill 的那种只等 500ms，
        // 免得孙子进程攥着管道把超时又拖回原形。
        let grace = if timed_out || wait_err.is_some() {
            Duration::from_millis(500)
        } else {
            Duration::from_secs(2)
        };
        let stdout = collect_reader(out_reader, grace);
        let mut stderr = collect_reader(err_reader, grace);

        let ok = status.map(|state| state.success()).unwrap_or(false);
        if wait_err.is_some() || timed_out {
            if !stderr.is_empty() {
                stderr.push('\n');
            }
            // 超时要说清是哪条命令、等了多久：`adb devices` 卡住时这行就是界面上唯一的线索。
            let tail = wait_err.unwrap_or_else(|| {
                format!(
                    "adb {} 无响应（超时 {} 秒）",
                    command_label(args),
                    timeout.as_secs().max(1)
                )
            });
            stderr.push_str(&tail);
            return Out {
                stdout,
                stderr,
                ok: false,
            };
        }
        Out { stdout, stderr, ok }
    }

    /// 带超时 + 一次重试。只对「server 没起来、起来了就死、握手读不到 OKAY」这类
    /// 瞬时故障重试；设备不在、参数错这类真失败原样返回，也不做循环重试。
    pub fn run_retry(&self, args: &[&str], timeout: Duration) -> Out {
        let first = self.run_timeout(args, timeout);
        if !is_transient(&first) {
            return first;
        }
        sleep(Duration::from_millis(300));
        self.run_timeout(args, timeout)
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

    /// `adb devices -l`，返回设备列表、原始输出，以及这次是否拿到了有效结果。
    ///
    /// 第三个返回值是给调用方判断「要不要接着 `enrich`」用的：server 卡死超时的时候，
    /// 设备列表不可信，再对每台机器发一遍 shell 只会把线程拖得更久。
    pub fn list_devices(&self) -> (Vec<Device>, String, bool) {
        let out = self.run_retry(&["devices", "-l"], DEVICES_TIMEOUT);
        let ok = !out.failed();
        (parse_devices(&out.stdout), out.text(), ok)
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
        // 带超时：设备半死时 `getprop` 也能挂住，不能让一次信息补全把刷新线程锁死。
        let out = self.run_timeout(
            &["-s", device.serial.as_str(), "shell", SCRIPT],
            ENRICH_TIMEOUT,
        );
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

/// 解析 `adb devices -l` 的输出。
fn parse_devices(stdout: &str) -> Vec<Device> {
    let mut devices = Vec::new();
    for line in stdout.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("List of") || line.starts_with('*') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let (Some(serial), Some(state)) = (parts.next(), parts.next()) else {
            continue;
        };
        // 手机用无线调试连上时 serial 本身就是 mDNS 名字
        // （`adb-xxxx-xxxx._adb-tls-connect._tcp`），那是真设备；只有没连上的才是服务残留。
        let mdns_name = is_mdns_service_serial(serial);
        let connected = state == "device";
        if mdns_name && !connected {
            continue;
        }
        let mut device = Device {
            serial: serial.to_string(),
            state: DevState::parse(state),
            wifi: serial.contains(':') || mdns_name,
            connected,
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
    devices
}

/// `adb-xxxx-xxxx._adb-tls-connect._tcp` 这种是服务名，不是设备序号。
///
/// 用无线调试连上的手机，`adb devices` 里的 serial 就是这个服务名；它本身能当 `-s` 用，
/// 能跑 shell、能断开，只是每次重连都会变，所以不写进历史记录。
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

/// 读线程的收尾：故意不用 `join`。
///
/// 子进程被 kill 之后，它自己起的孙子进程（`cmd /c ping …` 那种）可能还攥着同一条管道，
/// 一直等 EOF 会把「1 秒超时」拖成「等孙子自己跑完」。这里只等一小会儿，拿不到就算了。
fn collect_reader(reader: Option<Receiver<Vec<u8>>>, wait: Duration) -> String {
    match reader.map(|reader| reader.recv_timeout(wait)) {
        Some(Ok(buf)) => String::from_utf8_lossy(&buf).into_owned(),
        _ => String::new(),
    }
}

/// 起一条读线程，读完把内容发回来。
fn spawn_reader<R: Read + Send + 'static>(mut pipe: R) -> Receiver<Vec<u8>> {
    let (tx, rx) = channel();
    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = pipe.read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    rx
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
mod failed_tests {
    use super::Out;

    fn out(stdout: &str, stderr: &str, ok: bool) -> Out {
        Out {
            stdout: stdout.to_string(),
            stderr: stderr.to_string(),
            ok,
        }
    }

    /// 真机实测：`dumpsys activity top` 的尾巴带着 launcher 的异常栈，退出码却是 0，
    /// 以前的宽扫会把它标成失败。
    #[test]
    fn dump_with_stack_trace_is_not_failure() {
        let text = "TASK null id=2 userId=0\njava.lang.Exception\n\tat android.os.Handler\ncannot skip this line";
        assert!(!out(text, "", true).failed());
    }

    #[test]
    fn exit_code_decides() {
        assert!(out("", "", false).failed());
    }

    #[test]
    fn explicit_error_prefix_fails() {
        assert!(out("", "adb: error: device '192.168.1.112:5555' not found", true).failed());
        assert!(out("error: closed", "", true).failed());
        assert!(out("  ERROR: something broke", "", true).failed());
    }

    #[test]
    fn error_inside_text_is_ignored() {
        assert!(!out("some error: but not at line start", "", true).failed());
    }
}

#[cfg(test)]
mod transient_tests {
    use super::{command_label, is_transient, Out};

    fn out(stdout: &str, stderr: &str, ok: bool) -> Out {
        Out {
            stdout: stdout.to_string(),
            stderr: stderr.to_string(),
            ok,
        }
    }

    /// 真机实测：adb 起不来时客户端就是这三行，第二行决定要不要重试。
    #[test]
    fn server_start_failure_is_transient() {
        let text = "* daemon not running; starting now at tcp:5037\n\
                    could not read ok from ADB Server\n\
                    * failed to start daemon\n\
                    adb.exe: failed to check server version: cannot connect to daemon";
        assert!(is_transient(&out("", text, false)));
    }

    /// 设备不在、参数错这类不是瞬时故障，重试只会白等一次。
    #[test]
    fn device_not_found_is_not_transient() {
        let out = out("", "adb: error: device '192.168.1.112:5555' not found", false);
        assert!(!is_transient(&out));
    }

    #[test]
    fn timeout_text_names_the_subcommand() {
        // 超时文案直接展示在界面上，`-s <serial>` 这类前缀不该出现在里面。
        assert_eq!(command_label(&["devices", "-l"]), "devices");
        assert_eq!(
            command_label(&["-s", "192.168.1.116:5555", "shell", "getprop"]),
            "shell"
        );
        assert_eq!(command_label(&["-d", "install", "app.apk"]), "install");
        assert_eq!(command_label(&[]), "adb");
    }
}

#[cfg(all(test, windows))]
mod retry_tests {
    use super::Adb;
    use std::time::{Duration, Instant};

    /// 卡住的命令必须被真的杀掉，并且超时文案要说清是哪条命令、等了多久。
    #[test]
    fn timeout_kills_the_child_and_names_it() {
        let adb = Adb::new("cmd.exe");
        let start = Instant::now();
        let out = adb.run_timeout(
            &["/c", "ping", "-n", "30", "127.0.0.1"],
            Duration::from_secs(1),
        );
        assert!(!out.ok);
        assert!(
            start.elapsed() < Duration::from_secs(6),
            "超时没生效，等了 {:?}",
            start.elapsed()
        );
        assert!(
            out.stderr.contains("无响应（超时 1 秒）"),
            "超时文案不对：{}",
            out.stderr
        );
    }

    /// 瞬时故障只重试一次：桩脚本每次都往文件里追加一行，数行数就知道跑了几次。
    #[test]
    fn transient_failure_is_retried_exactly_once() {
        let dir = std::env::temp_dir().join(format!("adbtools-retry-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("建临时目录");
        let counter = dir.join("count.txt");
        let _ = std::fs::remove_file(&counter);
        let bat = dir.join("fail.bat");
        std::fs::write(
            &bat,
            format!(
                "@echo off\r\necho x>>\"{}\"\r\necho could not read ok from ADB Server\r\nexit /b 1\r\n",
                counter.display()
            ),
        )
        .expect("写桩脚本");

        let adb = Adb::new("cmd.exe");
        let out = adb.run_retry(&["/c", bat.to_str().unwrap()], Duration::from_secs(10));
        assert!(!out.ok);
        let runs = std::fs::read_to_string(&counter)
            .unwrap_or_default()
            .lines()
            .count();
        assert_eq!(runs, 2, "瞬时错误应该正好跑两次，实际 {runs} 次");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod device_tests {
    use super::parse_devices;

    const MDNS: &str =
        "adb-bb0c022c-Pj0nX2._adb-tls-connect._tcp device product:munch model:22021211RC \
         device:munch transport_id:1";

    /// 真机实测：手机只开了无线调试、由 adb 自动认领时，serial 就是 mDNS 名字。
    /// 老代码把它当「配对服务」整条丢掉，Devices 面板因此显示 0 台。
    #[test]
    fn keeps_connected_mdns_transport() {
        let devices = parse_devices(&format!("List of devices attached\n{MDNS}\n"));
        assert_eq!(devices.len(), 1);
        assert_eq!(
            devices[0].serial,
            "adb-bb0c022c-Pj0nX2._adb-tls-connect._tcp"
        );
        assert!(devices[0].connected);
        assert!(devices[0].wifi, "无线调试的设备要按无线设备显示");
        assert_eq!(devices[0].model, "22021211RC");
    }

    #[test]
    fn drops_offline_mdns_service() {
        let line = "adb-bb0c022c-Pj0nX2._adb-tls-connect._tcp offline transport_id:3";
        assert!(parse_devices(&format!("List of devices attached\n{line}\n")).is_empty());
    }

    #[test]
    fn keeps_both_transports_of_one_handset() {
        // 同一台手机同时以 ip:port 和 mDNS 名字在线，解析阶段都留；去重交给 app 侧按 serialno 做。
        let ip = "192.168.1.116:41363 device product:munch model:22021211RC device:munch transport_id:88";
        let devices = parse_devices(&format!("List of devices attached\n{ip}\n{MDNS}\n"));
        assert_eq!(devices.len(), 2);
        assert!(devices.iter().all(|device| device.wifi));
    }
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

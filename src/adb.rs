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
/// `adb server-status` 3 秒：正常是本地握手，几乎立刻返回；server 卡死时它也会挂，
/// 所以必须有超时。
const SERVER_STATUS_TIMEOUT: Duration = Duration::from_secs(3);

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

    /// `adb server-status`：只关心 mDNS 相关的几行，用来判断后端是不是新实现。
    ///
    /// 正常是本地握手，几毫秒就回来；server 卡死时它也会挂，所以带 3 秒超时。
    pub fn server_status(&self) -> ServerStatus {
        self.server_status_result().unwrap_or_default()
    }

    /// `adb server-status` 的严格版：连不上 / 没有版本号都算失败，给「环境检测」用。
    ///
    /// 调用方要先确认 5037 端口通着再进来 —— 客户端发现 server 不在会顺手拉起一个，
    /// 只是想知道「现在跑的是什么版本」的检测不该有这种副作用。
    pub fn server_status_result(&self) -> Result<ServerStatus, String> {
        let out = self.run_timeout(&["server-status"], SERVER_STATUS_TIMEOUT);
        let text = out.text();
        let status = parse_server_status(&text);
        if status.version.is_some() {
            return Ok(status);
        }
        let first = text
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("adb server-status 没有返回版本号")
            .trim()
            .to_string();
        Err(first)
    }

    /// 重启 adb server（只在用户点按钮时走）。
    ///
    /// mDNS 后端是 server 进程里的单例，Bonjour 恢复之后不会自己重连，
    /// 只有重建 server 才能重新接上 —— 代价是当前无线连接会断，需要重新 connect。
    pub fn restart_server(&self) -> Out {
        let _ = self.run_timeout(&["kill-server"], Duration::from_secs(10));
        self.run_timeout(&["start-server"], Duration::from_secs(20))
    }

    /// mDNS 失败后的一次性诊断：后端是哪套、Bonjour 在不在，据此给结论。
    ///
    /// 只在失败路径调用（成功时一次也不查），所以多花这 3 秒不吃紧。
    pub fn diagnose_mdns(&self, err: &str) -> MdnsDiagnosis {
        let status = self.server_status();
        let bonjour = bonjour_state();
        let issue = classify_mdns_issue(err, &status, bonjour);
        MdnsDiagnosis {
            status,
            bonjour,
            issue,
        }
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
    ///
    /// tcpip 会让手机端 adbd 重启，命令本身通常几秒内就回来，但 server 卡死时会一直挂着，
    /// 所以这里带超时。
    pub fn tcpip(&self, serial: &str) -> Out {
        self.run_timeout(&["-s", serial, "tcpip", "5555"], Duration::from_secs(20))
    }

    /// 关闭无线调试端口：`adb usb` 会把 `service.adb.tcp.port` 置回 -1，让手机端 adbd
    /// 退回 USB 模式，5555 就不再监听了。
    ///
    /// 和 tcpip 一样会让手机端 adbd 重启，命令本身通常几秒内就回来，server 卡死时会一直挂着，
    /// 所以同样带超时。
    pub fn usb(&self, serial: &str) -> Out {
        self.run_timeout(&["-s", serial, "usb"], Duration::from_secs(20))
    }

    /// 设备上正在监听的 adb 网络端口（`service.adb.tcp.port`）。
    ///
    /// tcpip 刚执行完时 adbd 还在重启，这次读可能拿到空值；调用方拿到 `None` 就按
    /// `tcpip 5555` 里那个端口回落，不当作失败。
    pub fn tcpip_port(&self, serial: &str) -> Option<u16> {
        let out = self.run_timeout(
            &["-s", serial, "shell", "getprop", "service.adb.tcp.port"],
            Duration::from_secs(8),
        );
        port_from_getprop(&out.text())
    }

    /// 设备的 Wi-Fi 地址。
    ///
    /// 先按惯例读 `wlan0`；少数机型网卡不叫这个名字（读出来是空的），再退回整表里挑
    /// 第一个非回环 IPv4。
    pub fn ip_address(&self, serial: &str) -> Option<String> {
        let wlan0 = self.run_timeout(
            &["-s", serial, "shell", "ip", "addr", "show", "wlan0"],
            Duration::from_secs(10),
        );
        if let Some(ip) = ipv4_from_addr_output(&wlan0.text()) {
            return Some(ip);
        }
        let all = self.run_timeout(
            &["-s", serial, "shell", "ip", "-f", "inet", "addr", "show"],
            Duration::from_secs(10),
        );
        ipv4_from_addr_output(&all.text())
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
        let out = self.shell(serial, "settings delete global adb_tools_device_name");
        !out.failed()
    }
}

/// `adb version` 的解析结果。
///
/// 34 起的输出是 `Android Debug Bridge version 1.0.41` + `Version 35.0.2-12147458`，
/// 更老的只有一行 `Revision 23c92a37e5a6-android`。两种写法都认，界面上统一显示成
/// `1.0.41 · 35.0.2`。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AdbVersion {
    /// `Android Debug Bridge version 1.0.41` 里的 `1.0.41`。
    pub protocol: String,
    /// `Version` / `Revision` 那一行的第一个词（34 起是 `35.0.2-12147458`）。
    pub build: Option<String>,
    /// `Installed as <path>`，用来发现「同名 shim 指向另一个 adb」。
    pub installed_as: Option<String>,
}

impl AdbVersion {
    /// 构建版本（`35.0.2`）；老版本没有构建号时退回协议版本（`1.0.32`）。
    pub fn short(&self) -> String {
        match &self.build {
            Some(build) => build.split('-').next().unwrap_or(build).to_string(),
            None => self.protocol.clone(),
        }
    }

    /// 界面上的短标签：`1.0.41 · 35.0.2`。
    pub fn label(&self) -> String {
        match &self.build {
            Some(_) => format!("{} · {}", self.protocol, self.short()),
            None => self.protocol.clone(),
        }
    }
}

/// 解析 `adb version` 的输出；没有 `Android Debug Bridge version` 行就当没认出来。
pub fn parse_version(text: &str) -> Option<AdbVersion> {
    let mut version = AdbVersion::default();
    for line in text.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("Android Debug Bridge version ") {
            version.protocol = rest.trim().to_string();
        } else if let Some(rest) = line.strip_prefix("Version ") {
            let token = rest.split_whitespace().next().unwrap_or("").trim();
            if !token.is_empty() {
                version.build = Some(token.to_string());
            }
        } else if let Some(rest) = line.strip_prefix("Revision ") {
            let token = rest.split_whitespace().next().unwrap_or("").trim();
            if !token.is_empty() && version.build.is_none() {
                version.build = Some(token.to_string());
            }
        } else if let Some(rest) = line.strip_prefix("Installed as ") {
            let path = rest.trim();
            if !path.is_empty() {
                version.installed_as = Some(path.to_string());
            }
        }
    }
    (!version.protocol.is_empty()).then_some(version)
}

/// adb server 的默认端口。
const DEFAULT_SERVER_PORT: u16 = 5037;
/// 单个候选跑 `adb version` 的超时：正常几十毫秒，坏掉的 exe 会一直挂着。
const VERSION_TIMEOUT: Duration = Duration::from_secs(3);
/// 候选上限：病态 PATH 里可能有几十个同名文件，全跑一遍太慢。
const MAX_CANDIDATES: usize = 12;
/// 「正在跑 server 的那个 adb」的来源标签。
const SERVER_ORIGIN: &str = "运行中的 server";

/// 一个检测到的 adb 候选文件。
#[derive(Debug, Clone)]
pub struct Candidate {
    pub path: String,
    /// 这个文件是从哪几处找到的：`当前使用` / `随包` / `手动指定` / `PATH` / `ANDROID_HOME` …
    pub origins: Vec<String>,
}

/// 候选 + 它跑出来的版本。
#[derive(Debug, Clone)]
pub struct ProbedCandidate {
    pub path: String,
    pub origins: Vec<String>,
    /// 版本探测结果；`Err` 是能直接显示的一句话。
    pub version: Result<AdbVersion, String>,
    /// 这个候选就是程序当前在用的那个。
    pub active: bool,
}

/// 正在运行的 adb server 的状态。
#[derive(Debug, Clone)]
pub enum ServerProbe {
    /// 端口没通：server 没起来，下一次 adb 命令会自己拉起。
    NotRunning,
    Running(ServerStatus),
    /// 端口通着但 `server-status` 谈不下来（卡死、权限不对）。
    Failed(String),
}

/// 一次「adb 环境检测」的全部结果。
#[derive(Debug, Clone)]
pub struct EnvReport {
    pub candidates: Vec<ProbedCandidate>,
    pub server: ServerProbe,
    /// TCP 预检用的端口；`None` 表示 server 走 socket 文件，不做预检。
    pub port: Option<u16>,
    /// `ADB_SERVER_SOCKET` 的原值，设置过才展示。
    pub socket: Option<String>,
}

impl EnvReport {
    pub fn active_entry(&self) -> Option<&ProbedCandidate> {
        self.candidates.iter().find(|candidate| candidate.active)
    }

    /// server 位置的一行说明：`端口 5037` / `socket tcp:…`。
    pub fn endpoint_label(&self) -> String {
        match (&self.socket, self.port) {
            (Some(socket), _) => format!("socket {socket}"),
            (None, Some(port)) => format!("端口 {port}"),
            (None, None) => format!("默认端口 {DEFAULT_SERVER_PORT}"),
        }
    }
}

/// 找出这台机器上所有能当 adb 用的文件，按重要性排序。
///
/// 顺序：当前使用 → 运行中的 server → 随包 → 手动指定 → PATH 各目录 →
/// `ANDROID_HOME` → `ANDROID_SDK_ROOT`；同一个文件（规范化路径相同）只留一行，
/// 来源合并成 `随包 · PATH` 这种标签。
///
/// `server` 是正在运行的 adb server 报出来的 exe：它可能既不在 PATH 也不在
/// 随包目录里（换过 adb 但 server 是老的那份起的），照样要能列出来、能切过去。
pub fn candidates(
    active: &str,
    bundled: Option<&str>,
    explicit: &str,
    server: Option<&str>,
) -> Vec<Candidate> {
    let mut raw: Vec<(String, String)> = Vec::new();
    let active = active.trim();
    if !active.is_empty() && !active.eq_ignore_ascii_case("adb") {
        raw.push((active.to_string(), "当前使用".to_string()));
    }
    // 排在「随包」前面：候选有条数上限，往后面塞容易被一堆 PATH 目录顶掉。
    if let Some(server) = server.map(str::trim).filter(|path| !path.is_empty()) {
        raw.push((server.to_string(), SERVER_ORIGIN.to_string()));
    }
    if let Some(bundled) = bundled {
        raw.push((bundled.to_string(), "随包".to_string()));
    }
    let explicit = explicit.trim();
    if !explicit.is_empty() {
        raw.push((explicit.to_string(), "手动指定".to_string()));
    }
    for path in find_in_path("adb") {
        raw.push((path.display().to_string(), "PATH".to_string()));
    }
    for (name, root) in [
        ("ANDROID_HOME", std::env::var_os("ANDROID_HOME")),
        ("ANDROID_SDK_ROOT", std::env::var_os("ANDROID_SDK_ROOT")),
    ] {
        let Some(root) = root else { continue };
        let path = std::path::PathBuf::from(root)
            .join("platform-tools")
            .join("adb.exe");
        if path.is_file() {
            raw.push((path.display().to_string(), name.to_string()));
        }
    }
    merge_candidates(raw)
}

/// 按规范化路径去重并合并来源标签，保持第一次出现的顺序。
fn merge_candidates(raw: Vec<(String, String)>) -> Vec<Candidate> {
    let mut merged: Vec<Candidate> = Vec::new();
    let mut keys: Vec<String> = Vec::new();
    for (path, origin) in raw {
        let key = path_key(&path);
        match keys.iter().position(|existing| existing == &key) {
            Some(index) => {
                let origins = &mut merged[index].origins;
                if !origins.iter().any(|existing| existing == &origin) {
                    origins.push(origin);
                }
            }
            None => {
                keys.push(key);
                merged.push(Candidate {
                    path,
                    origins: vec![origin],
                });
            }
        }
    }
    merged
}

/// 去重用的键：能规范化就规范化（处理大小写、短路径），规范不了就按原文小写。
fn path_key(path: &str) -> String {
    std::fs::canonicalize(path)
        .map(|real| real.display().to_string())
        .unwrap_or_else(|_| path.to_string())
        .to_lowercase()
}

/// PATH 里所有叫这个名字的可执行文件。`app::which` 只要第一个，检测要全部。
pub fn find_in_path(name: &str) -> Vec<std::path::PathBuf> {
    let Some(path) = std::env::var_os("PATH") else {
        return Vec::new();
    };
    find_in_path_var(&path, name)
}

fn find_in_path_var(path: &std::ffi::OsStr, name: &str) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    for dir in std::env::split_paths(path) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        for ext in ["exe", ""] {
            let candidate = if ext.is_empty() {
                dir.join(name)
            } else {
                dir.join(format!("{name}.{ext}"))
            };
            if candidate.is_file() {
                found.push(candidate);
            }
        }
    }
    found
}

/// 跑一整轮检测：给每个候选读版本，再看一眼正在运行的 server。
///
/// 只在「打开环境对话框 / 点重新检测」时调用，放在后台线程里跑。
///
/// server 先探：它报出来的 exe 要作为候选一起列出来，否则「server 是老的那份起的、
/// 文件又不在 PATH 里」这种情况，用户根本没法在列表里看到它、切过去。
pub fn probe_env(active: &Adb, bundled: Option<&str>, explicit: &str) -> EnvReport {
    let active_key = path_key(&active.exe);
    let (server, port, socket) = probe_server(active);
    // 文件已经删了就别塞一条只会写「无法运行」的灰行，上面那行「server 程序 …」照样会显示。
    let server_exe = match &server {
        ServerProbe::Running(status) => status
            .executable
            .as_deref()
            .filter(|exe| std::path::Path::new(exe).is_file()),
        _ => None,
    };
    let mut probed = Vec::new();
    for candidate in candidates(&active.exe, bundled, explicit, server_exe)
        .into_iter()
        .take(MAX_CANDIDATES)
    {
        let is_active = path_key(&candidate.path) == active_key;
        let version = probe_version(&candidate.path);
        probed.push(ProbedCandidate {
            path: candidate.path,
            origins: candidate.origins,
            version,
            active: is_active,
        });
    }
    EnvReport {
        candidates: probed,
        server,
        port,
        socket,
    }
}

fn probe_version(path: &str) -> Result<AdbVersion, String> {
    let out = Adb::new(path).run_timeout(&["version"], VERSION_TIMEOUT);
    let text = out.text();
    if let Some(version) = parse_version(&text) {
        return Ok(version);
    }
    let first = text
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("adb version 没有任何输出")
        .trim()
        .to_string();
    Err(first)
}

/// server 状态：先看端口通不通，通了才让 adb 去问版本。
///
/// 反过来做就有副作用了：客户端发现 server 不在会自顾自拉起一个，
/// 只是「看一眼现在跑的是什么版本」的检测不该顺手改系统状态。
fn probe_server(adb: &Adb) -> (ServerProbe, Option<u16>, Option<String>) {
    let (port, socket) = server_target();
    if let Some(port) = port {
        if !port_open(port) {
            return (ServerProbe::NotRunning, Some(port), socket);
        }
    }
    match adb.server_status_result() {
        Ok(mut status) => {
            // 34 及更老的 server 只回 `version`，没有 `executable_absolute_path`；
            // 端口能探就顺着监听 PID 反查，让老 server 的路径也有得看、也能进候选。
            if status.executable.is_none() {
                if let Some(port) = port {
                    status.executable = server_exe_from_port(port);
                }
            }
            (ServerProbe::Running(status), port, socket)
        }
        Err(err) => (ServerProbe::Failed(err), port, socket),
    }
}

/// 顺着「谁在监听这个端口」反查进程的 exe 路径：`netstat -ano` 拿 PID，
/// 再让 PowerShell 读 `(Get-Process -Id N).Path`。
///
/// 只给老版本 adb 兜底用（`server-status` 里没有 exe 字段时）；任何一步失败都安静返回
/// `None`，界面保持原来的样子，不因为这次反查多出错误提示。
#[cfg(windows)]
fn server_exe_from_port(port: u16) -> Option<String> {
    let table = run_capture(
        "netstat.exe",
        &["-ano", "-p", "TCP"],
        Duration::from_secs(3),
    )?;
    let pid = parse_listener_pid(&table, port)?;
    let out = run_capture(
        "powershell.exe",
        &[
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &format!("(Get-Process -Id {pid}).Path"),
        ],
        Duration::from_secs(3),
    )?;
    let path = out.trim();
    (!path.is_empty()).then(|| path.to_string())
}

#[cfg(not(windows))]
fn server_exe_from_port(_port: u16) -> Option<String> {
    None
}

/// 从 `netstat -ano` 的表里找监听 `127.0.0.1:<port>` 的 PID。
///
/// 列格式：`  TCP    127.0.0.1:5037    0.0.0.0:0    LISTENING    12345`；
/// 中文系统表头也是这些列，按空白切分取末列即可，别去认 `LISTENING` 以外的本地化词。
pub fn parse_listener_pid(table: &str, port: u16) -> Option<u32> {
    let want = format!("127.0.0.1:{port}");
    for line in table.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 5 {
            continue;
        }
        // 只认本机回环的监听项：server 不会绑到别的地址，别的地址同名端口不是它。
        if fields[1] != want || !fields[3].eq_ignore_ascii_case("LISTENING") {
            continue;
        }
        if let Ok(pid) = fields[4].parse::<u32>() {
            return Some(pid);
        }
    }
    None
}

/// 跑一条系统命令并取回 stdout（成功才算数，超时直接 kill）。
///
/// 只给上面那条兜底用：候选探测走 `Adb::run_timeout`，这里不碰 adb。
#[cfg(windows)]
fn run_capture(program: &str, args: &[&str], timeout: Duration) -> Option<String> {
    let mut command = Command::new(program);
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let out_reader = child.stdout.take().map(spawn_reader);
    let err_reader = child.stderr.take().map(spawn_reader);
    let start = Instant::now();
    let ok = loop {
        match child.try_wait() {
            Ok(Some(state)) => break state.success(),
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                sleep(Duration::from_millis(50));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let grace = Duration::from_secs(1);
    let stdout = collect_reader(out_reader, grace);
    let _ = collect_reader(err_reader, grace);
    ok.then_some(stdout)
}

/// server 在哪：`ADB_SERVER_SOCKET` 优先，其次 `ANDROID_ADB_SERVER_PORT`，默认 5037。
fn server_target() -> (Option<u16>, Option<String>) {
    server_target_from(
        std::env::var("ADB_SERVER_SOCKET").ok(),
        std::env::var("ANDROID_ADB_SERVER_PORT").ok(),
    )
}

fn server_target_from(
    socket: Option<String>,
    port: Option<String>,
) -> (Option<u16>, Option<String>) {
    if let Some(socket) = socket
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
    {
        // `tcp:host:port` 还能当端口来探；unix socket 路径没法 TCP 预检，交给 adb 自己判断。
        let port = socket
            .strip_prefix("tcp:")
            .and_then(|rest| rest.rsplit(':').next())
            .and_then(|text| text.trim().parse::<u16>().ok());
        return (port, Some(socket));
    }
    let port = port
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
        .and_then(|text| text.parse::<u16>().ok())
        .unwrap_or(DEFAULT_SERVER_PORT);
    (Some(port), None)
}

/// 本机端口通不通（server 只监听 127.0.0.1）。250ms 足够判断，不要拖住线程。
fn port_open(port: u16) -> bool {
    use std::net::{SocketAddr, TcpStream};
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(250)).is_ok()
}

/// 一个 `ip:port` 的 TCP 端口通不通，给 mDNS 条目做有效性检查。
///
/// 只做 TCP 握手，不发 adb 协议：`adb mdns services` 列的是 server 里 mDNS 缓存下来的
/// 广播记录，服务下线后旧端口还会留一阵子，能连上就说明 adbd 的无线调试端口还在监听，
/// 连不上基本就是条旧地址。副作用为零，可以每轮扫描都跑；要确认「还是这台手机」得走
/// `adb connect`，那个有副作用（建 transport、未配对会弹授权），不放在探活里做。
pub fn port_reachable(address: &str, timeout: Duration) -> bool {
    use std::net::{TcpStream, ToSocketAddrs};
    // 地址是 `adb mdns services` 给的字面 IP，解析不需要 DNS；拿不到地址就当不通。
    let Ok(addrs) = address.to_socket_addrs() else {
        return false;
    };
    addrs
        .into_iter()
        .any(|addr| TcpStream::connect_timeout(&addr, timeout).is_ok())
}

pub struct PairOutcome {
    pub ok: bool,
    pub message: String,
    pub serial: Option<String>,
}

/// 从 `ip addr` 的输出里挑一个 IPv4。
///
/// 一行形如 `    inet 192.168.1.116/24 brd ... scope global wlan0`：只认 `inet ` 开头的行，
/// `inet6` 天然不匹配；跳过回环，剩下的必须是纯 IPv4 字面量（带冒号的才是 IPv6）。
fn ipv4_from_addr_output(text: &str) -> Option<String> {
    for line in text.lines() {
        let Some(rest) = line.trim().strip_prefix("inet ") else {
            continue;
        };
        let ip = rest.split('/').next().unwrap_or(rest).trim();
        if ip.is_empty() || ip.starts_with("127.") {
            continue;
        }
        if ip.split('.').count() != 4 || !ip.chars().all(|c| c.is_ascii_digit() || c == '.') {
            continue;
        }
        return Some(ip.to_string());
    }
    None
}

/// `getprop service.adb.tcp.port` 的输出里读端口。
///
/// 空值（端口没开）和报错行都当没读到，交给调用方回落 `tcpip 5555`。
fn port_from_getprop(text: &str) -> Option<u16> {
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    if !line.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    match line.parse::<u16>() {
        Ok(port) if port > 0 => Some(port),
        _ => None,
    }
}

/// `adb connect` 的输出算不算连上了。
///
/// 成功是 `connected to 1.2.3.4:5555` / `already connected to ...`；失败是
/// `failed to connect to ...` / `cannot connect to ...`，光看「有 connect 字样」会误判。
pub fn connect_succeeded(text: &str) -> bool {
    let lower = text.to_lowercase();
    lower.contains("connected to")
        && !lower.contains("failed")
        && !lower.contains("cannot")
        && !lower.contains("unable")
}

#[derive(Debug, Clone)]
pub struct MdnsService {
    pub kind: String,
    pub address: String,
    /// mDNS 实例名，例如 `studio-ab12cd34` 或 `adb-bb0c022c-Pj0nX2`。
    pub instance: String,
}

/// `adb server-status` 的解析结果。
///
/// 新版本（35 起）会回一整套：`version` / `build` / `usb_backend` / `mdns_backend` /
/// `mdns_enabled` / `executable_absolute_path`；老版本只回 `version`（值还是协议版本
/// `1.0.41`，而新版这里给的是构建版本 `35.0.2`）。所以每个字段都是 `Option`，
/// 缺字段就当这版 adb 不提供，别硬套。
#[derive(Debug, Default, Clone)]
pub struct ServerStatus {
    /// server 报的版本：35 起是构建版本（`35.0.2`），更老的是协议版本（`1.0.41`）。
    pub version: Option<String>,
    /// 构建号（35 起有）。
    pub build: Option<String>,
    pub mdns_enabled: Option<bool>,
    pub mdns_backend: Option<String>,
    pub usb_backend: Option<String>,
    /// server 进程自己的 exe 路径 —— 「现在跑的到底是哪个 adb」的最终答案。
    pub executable: Option<String>,
}

/// Windows 上 Bonjour（mDNSResponder）服务的状态。**只读查询**，不启停、不改启动类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BonjourState {
    /// 非 Windows，或者查询本身失败。
    Unknown,
    Running,
    Stopped,
    NotInstalled,
}

impl BonjourState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Unknown => "未知",
            Self::Running => "运行中",
            Self::Stopped => "已停用",
            Self::NotInstalled => "未安装",
        }
    }
}

/// mDNS 不可用的归类：决定界面上写哪句话、要不要直接推手动配对。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MdnsIssue {
    /// 系统里根本没装 Bonjour，adb 的旧 mDNS 后端没有可用的守护进程。
    BonjourMissing,
    /// Bonjour 装了但被停用 —— adb server 里的 mDNS 后端会一直等一个不会来的答复。
    BonjourStopped,
    /// `adb server-status` 里 `mdns_enabled: false`，通常是 `ADB_MDNS=0`。
    DisabledByEnv,
    /// 后端还是 Bonjour（旧实现）：Bonjour 在跑也照样失败，升级 platform-tools 才是正解。
    ObsoleteBackend,
    /// 没有具体错误、就是超时（后端卡住）。
    Timeout,
    /// 其余情况保留 adb 的原文首行。
    Other(String),
}

impl MdnsIssue {
    /// 界面上展示的一句话结论，不带「mDNS」前缀（调用方统一加）。
    pub fn summary(&self) -> String {
        match self {
            Self::BonjourMissing => "系统里没有 Bonjour 服务，adb 的 mDNS 发现无法工作".to_string(),
            Self::BonjourStopped => "Bonjour 服务已停用，adb 的 mDNS 发现无法工作".to_string(),
            Self::DisabledByEnv => "adb 的 mDNS 被环境变量 ADB_MDNS=0 关闭了".to_string(),
            Self::ObsoleteBackend => {
                "adb 还在用旧的 Bonjour mDNS 后端，建议升级随包的 platform-tools".to_string()
            }
            Self::Timeout => "adb 的 mDNS 无响应（后端卡住，等不到结果）".to_string(),
            Self::Other(text) => text.clone(),
        }
    }

    /// 这类原因重启 adb server 也没用（要用户去动系统环境），界面上别再劝人点重启。
    pub fn needs_system_fix(&self) -> bool {
        matches!(
            self,
            Self::BonjourMissing
                | Self::BonjourStopped
                | Self::DisabledByEnv
                | Self::ObsoleteBackend
        )
    }
}

/// 一次 mDNS 失败的诊断结果：后端字段 + Bonjour 状态 + 结论。
#[derive(Debug, Clone)]
pub struct MdnsDiagnosis {
    pub status: ServerStatus,
    pub bonjour: BonjourState,
    pub issue: MdnsIssue,
}

/// 解析 `adb server-status` 的文本；缺的字段留 `None`。
pub fn parse_server_status(text: &str) -> ServerStatus {
    let mut status = ServerStatus::default();
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = unescape_status_value(value);
        match key.trim() {
            "version" => status.version = Some(value),
            "build" => status.build = Some(value),
            "mdns_enabled" => status.mdns_enabled = Some(value.eq_ignore_ascii_case("true")),
            "mdns_backend" => status.mdns_backend = Some(value),
            "usb_backend" => status.usb_backend = Some(value),
            "executable_absolute_path" => status.executable = Some(value),
            _ => {}
        }
    }
    status
}

/// `server-status` 的值会带引号，路径里的反斜杠也被转义过（`D:\\Program Files\\…`）。
///
/// 不去掉的话，界面上会显示成两个反斜杠，跟候选列表里的路径对不上。
fn unescape_status_value(raw: &str) -> String {
    raw.trim()
        .trim_matches('"')
        .replace("\\\\", "\\")
        .replace("\\\"", "\"")
}

/// 把「扫描失败」归成一类原因。
///
/// 顺序有讲究：`mdns_enabled: false` 是硬结论，先认它；再看 adb 原文里有没有
/// 「mdns daemon」这类只在 Bonjour 后端才会出现的字样；最后才按超时 / 原文兜底。
pub fn classify_mdns_issue(err: &str, status: &ServerStatus, bonjour: BonjourState) -> MdnsIssue {
    if status.mdns_enabled == Some(false) {
        return MdnsIssue::DisabledByEnv;
    }
    let lower = err.to_ascii_lowercase();
    let daemon_hint = lower.contains("mdns")
        && (lower.contains("daemon")
            || lower.contains("not running")
            || lower.contains("failed to connect")
            || lower.contains("service not running"));
    // 34 以前的 adb 在 Windows 上就是 Bonjour 的客户端（`mdns_backend` 字段都没有），
    // 显式写 BONJOUR 的也一样；OPENSCREEN / LIBADBMDNS 是编译进来的实现，跟 Bonjour 无关 ——
    // 这两种后端下 Bonjour 停没停都不该往它身上赖。
    let needs_bonjour = match status.mdns_backend.as_deref() {
        None => true,
        Some(backend) => backend.eq_ignore_ascii_case("BONJOUR"),
    };
    if needs_bonjour {
        match bonjour {
            BonjourState::NotInstalled => return MdnsIssue::BonjourMissing,
            BonjourState::Stopped => return MdnsIssue::BonjourStopped,
            BonjourState::Running | BonjourState::Unknown => {}
        }
    }
    // Bonjour 在跑、或者后端明写着 BONJOUR 还失败：问题在后端本身，升级才是正解。
    if needs_bonjour && (daemon_hint || status.mdns_backend.is_some()) {
        return MdnsIssue::ObsoleteBackend;
    }
    // 内置后端却提到 mdns daemon：文案对不上，按「卡住」处理，别往 Bonjour 上引。
    if daemon_hint {
        return MdnsIssue::Timeout;
    }
    if lower.contains("超时") || lower.contains("timed out") || lower.contains("timeout") {
        return MdnsIssue::Timeout;
    }
    let first = err.lines().next().unwrap_or("mDNS 不可用").trim();
    MdnsIssue::Other(if first.is_empty() {
        "mDNS 不可用".to_string()
    } else {
        first.to_string()
    })
}

/// 查 `Bonjour Service` 的状态：只跑 `sc.exe query`，不改任何东西。
///
/// 服务名就是 `Bonjour Service`（Apple 的 mDNSResponder），不存在时 `sc.exe`
/// 回 1060，这里据此区分「没装」和「装了被停」。
#[cfg(windows)]
pub fn bonjour_state() -> BonjourState {
    use std::os::windows::process::CommandExt;

    let spawned = Command::new("sc.exe")
        .args(["query", "Bonjour Service"])
        .creation_flags(0x0800_0000)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let Ok(child) = spawned else {
        return BonjourState::Unknown;
    };
    let Ok(output) = child.wait_with_output() else {
        return BonjourState::Unknown;
    };
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    if text.contains("1060") {
        return BonjourState::NotInstalled;
    }
    if text.contains("RUNNING") {
        return BonjourState::Running;
    }
    if text.contains("STOPPED")
        || text.contains("STOP_PENDING")
        || text.contains("PAUSED")
        || text.contains("START_PENDING")
    {
        return BonjourState::Stopped;
    }
    BonjourState::Unknown
}

#[cfg(not(windows))]
pub fn bonjour_state() -> BonjourState {
    BonjourState::Unknown
}

/// `adb devices` 里设备状态的已知取值，用来在字符串里认出「哪一段才是状态」。
const DEVICE_STATES: &[&str] = &[
    "device",
    "offline",
    "unauthorized",
    "recovery",
    "sideload",
    "bootloader",
    "rescue",
    "host",
    "connecting",
    "authorizing",
    "no",
];

/// 把一行 `adb devices -l` 切成 serial / state / 属性三段。
///
/// 无线调试的 serial 本身可能带空格：手机侧 mDNS 重名时 adb 给实例名加了 ` (2)` 后缀，
/// 整串就成了 `adb-bb0c022c-Pj0nX2 (2)._adb-tls-connect._tcp`。按空白取前两个词会把
/// serial 截断、把 `(2)...` 当成状态，设备于是在列表里显示成 unknown、也不算在线。
fn split_device_row(line: &str) -> Option<(String, &str, Vec<&str>)> {
    // 一、TAB 分隔：serial 列和后面用 TAB 隔开，serial 里的空格与自己无关。
    if let Some((serial, rest)) = line.split_once('\t') {
        let serial = serial.trim();
        let mut parts = rest.split_whitespace();
        if !serial.is_empty() {
            if let Some(state) = parts.next() {
                return Some((serial.to_string(), state, parts.collect()));
            }
        }
    }
    // 二、没有 TAB（实测 `devices -l` 就是这种，serial 和状态之间只有一个空格）：
    // 属性都是 `k:v`，从右往左吃掉，剩下的最后一个词才是 state。
    let tokens: Vec<&str> = line.split_whitespace().collect();
    let mut end = tokens.len();
    while end > 1 && tokens[end - 1].contains(':') {
        end -= 1;
    }
    if end >= 2 && DEVICE_STATES.contains(&tokens[end - 1]) {
        let serial = tokens[..end - 1].join(" ");
        return Some((serial, tokens[end - 1], tokens[end..].to_vec()));
    }
    // 三、状态不认识（新版本 adb 多出来的状态）：退回老办法，至少留一条记录。
    (tokens.len() >= 2).then(|| (tokens[0].to_string(), tokens[1], tokens[2..].to_vec()))
}

/// 解析 `adb devices -l` 的输出。
fn parse_devices(stdout: &str) -> Vec<Device> {
    let mut devices = Vec::new();
    for line in stdout.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("List of") || line.starts_with('*') {
            continue;
        }
        let Some((serial, state, props)) = split_device_row(line) else {
            continue;
        };
        // 手机用无线调试连上时 serial 本身就是 mDNS 名字
        // （`adb-xxxx-xxxx._adb-tls-connect._tcp`），那是真设备；只有没连上的才是服务残留。
        let mdns_name = is_mdns_service_serial(&serial);
        let connected = state == "device";
        if mdns_name && !connected {
            continue;
        }
        let mut device = Device {
            state: DevState::parse(state),
            wifi: serial.contains(':') || mdns_name,
            connected,
            serial,
            ..Default::default()
        };
        for pair in props {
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

/// 这个 mDNS 服务类型是不是「能直接 connect 上去的 adb 端口」。
///
/// `adb mdns services` 会列出好几种类型，只有下面两种能当设备连：
/// - `_adb-tls-connect._tcp`：Android 11+ 无线调试，adbd 在校验过配对后广播的端口；
/// - `_adb._tcp`：老的无线调试 / `adb tcpip 5555` 广播的裸端口（地址通常就是 `:5555`）。
///
/// `_adb-tls-pairing._tcp` 是配对端口，`connect` 上去只会被拒，必须排除。
/// Bonjour 后端给的类型名可能带结尾的 `.`，比较前先去掉。
pub fn is_connect_service(kind: &str) -> bool {
    let kind = kind.trim().trim_end_matches('.').to_ascii_lowercase();
    kind == "_adb._tcp" || kind.contains("_adb-tls-connect")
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
        let mut parts = line
            .split_whitespace()
            .filter(|token| !is_dup_suffix(token));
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

/// 去掉名字末尾的重名序号：`adb-xxxx-Pj0nX2 (2)` → `adb-xxxx-Pj0nX2`。
///
/// 手机侧 mDNS 注册重名时 adb 会加 ` (2)`，传输的 serial 和发现的服务名会各带一份。
/// 比较「是不是同一台/同一个服务」时两边都要先归一，否则会把同一台手机列成两行。
/// 注意只用于比较和展示，`-s` 必须拿原始 serial。
pub fn strip_dup_suffix(name: &str) -> &str {
    let Some(open) = name.rfind(" (") else {
        return name;
    };
    if is_dup_suffix(&name[open + 1..]) {
        &name[..open]
    } else {
        name
    }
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
        return String::from_utf8(bytes)
            .ok()
            .filter(|s| !s.trim().is_empty());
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
        assert!(out(
            "",
            "adb: error: device '192.168.1.112:5555' not found",
            true
        )
        .failed());
        assert!(out("error: closed", "", true).failed());
        assert!(out("  ERROR: something broke", "", true).failed());
    }

    #[test]
    fn error_inside_text_is_ignored() {
        assert!(!out("some error: but not at line start", "", true).failed());
    }
}

#[cfg(test)]
mod wifi_tests {
    use super::{connect_succeeded, ipv4_from_addr_output, port_from_getprop};

    /// 真机 `ip addr show wlan0` 的典型输出：IPv4 和 IPv6 各一行。
    #[test]
    fn ipv4_is_taken_from_the_inet_line() {
        let text = "2: wlan0: <BROADCAST,MULTICAST,UP,LOWER_UP> mtu 1500 qdisc mq state UP\n\
                    \x20   link/ether 8c:aa:b5:00:11:22 brd ff:ff:ff:ff:ff:ff\n\
                    \x20   inet 192.168.1.116/24 brd 192.168.1.255 scope global wlan0\n\
                    \x20   inet6 fe80::1234:5678:9abc:def0/64 scope link\n";
        assert_eq!(
            ipv4_from_addr_output(text).as_deref(),
            Some("192.168.1.116")
        );
    }

    /// 只有 IPv6（`inet6`）时不认；回环也跳过，别把 127.0.0.1 当设备地址。
    #[test]
    fn ipv4_ignores_inet6_and_loopback() {
        let text = "1: lo: <LOOPBACK,UP>\n    inet 127.0.0.1/8 scope host lo\n\
                    2: wlan0: <UP>\n    inet6 fe80::1/64 scope link\n";
        assert_eq!(ipv4_from_addr_output(text), None);
    }

    /// `wlan0` 读不到时回退的整表里可能还有 `lo`，要挑第一个非回环的 IPv4。
    #[test]
    fn ipv4_falls_back_to_the_first_real_interface() {
        let text = "1: lo: <LOOPBACK,UP>\n    inet 127.0.0.1/8 scope host lo\n\
                    3: wlan1: <UP>\n    inet 10.0.0.23/24 brd 10.0.0.255 scope global wlan1\n";
        assert_eq!(ipv4_from_addr_output(text).as_deref(), Some("10.0.0.23"));
    }

    /// adb 自己报错（设备掉线、没权限）时不能从错误文案里抠出数字当 IP。
    #[test]
    fn ipv4_rejects_error_output() {
        assert_eq!(
            ipv4_from_addr_output("adb: error: device '192.168.1.116:5555' not found"),
            None
        );
        assert_eq!(ipv4_from_addr_output(""), None);
    }

    #[test]
    fn tcpip_port_reads_the_property() {
        assert_eq!(port_from_getprop("5555\n"), Some(5555));
        assert_eq!(port_from_getprop("\r\n5037\r\n"), Some(5037));
    }

    /// 端口没开时 getprop 回空行，报错行同样不算端口 —— 调用方按 5555 回落。
    #[test]
    fn tcpip_port_is_none_when_empty_or_broken() {
        assert_eq!(port_from_getprop(""), None);
        assert_eq!(port_from_getprop("\n"), None);
        assert_eq!(port_from_getprop("0"), None);
        assert_eq!(
            port_from_getprop("error: device '192.168.1.116:5555' not found"),
            None
        );
        assert_eq!(port_from_getprop("99999"), None);
    }

    /// `already connected` 也是成功；光看「connect 字样」会把 failed 当成连上了。
    #[test]
    fn connect_result_is_judged_by_its_wording() {
        assert!(connect_succeeded("connected to 192.168.1.116:5555"));
        assert!(connect_succeeded("already connected to 192.168.1.116:5555"));
        assert!(!connect_succeeded(
            "failed to connect to '192.168.1.116:5555': Connection refused"
        ));
        assert!(!connect_succeeded(
            "cannot connect to 192.168.1.116:5555: No route"
        ));
        assert!(!connect_succeeded(
            "unable to connect to 192.168.1.116:5555"
        ));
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
        let out = out(
            "",
            "adb: error: device '192.168.1.112:5555' not found",
            false,
        );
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
    use super::{parse_devices, strip_dup_suffix};
    use crate::model::DevState;

    const MDNS: &str =
        "adb-bb0c022c-Pj0nX2._adb-tls-connect._tcp device product:munch model:22021211RC \
         device:munch transport_id:1";

    /// 真机实测：手机侧 mDNS 重名，adb 给实例名加了 ` (2)` 后缀，serial 里因此带一个空格，
    /// 而 serial 和状态之间也只是一个空格。老代码按空白取前两段：serial 被截断，
    /// 状态取到 `(2)._adb-tls-connect._tcp`，列表里显示 unknown、也不算在线。
    #[test]
    fn keeps_mdns_transport_with_dup_suffix() {
        let line = "adb-bb0c022c-Pj0nX2 (2)._adb-tls-connect._tcp device product:munch \
                    model:22021211RC device:munch transport_id:1";
        let devices = parse_devices(&format!("List of devices attached\n{line}\n"));
        assert_eq!(devices.len(), 1);
        let device = &devices[0];
        assert_eq!(
            device.serial,
            "adb-bb0c022c-Pj0nX2 (2)._adb-tls-connect._tcp"
        );
        assert_eq!(device.state, DevState::Device);
        assert!(device.connected, "状态是 device 就要算在线");
        assert!(device.wifi, "无线调试的设备要按无线设备显示");
        assert_eq!(device.model, "22021211RC");
        assert_eq!(device.transport_id, "1");
    }

    /// 有些 adb 版本用 TAB 分隔 serial 列，空格分隔的兜底逻辑不能把它带跑。
    #[test]
    fn parses_tab_separated_device_row() {
        let line = "adb-bb0c022c-Pj0nX2 (2)._adb-tls-connect._tcp\tdevice transport_id:7";
        let devices = parse_devices(&format!("List of devices attached\n{line}\n"));
        assert_eq!(devices.len(), 1);
        assert_eq!(
            devices[0].serial,
            "adb-bb0c022c-Pj0nX2 (2)._adb-tls-connect._tcp"
        );
        assert_eq!(devices[0].transport_id, "7");
        assert!(devices[0].connected);
    }

    /// 没有属性段时，状态词就是唯一能把 serial 尾巴和状态分开的依据。
    #[test]
    fn splits_serial_with_space_without_props() {
        let line = "adb-bb0c022c-Pj0nX2 (2)._adb-tls-connect._tcp device";
        let devices = parse_devices(&format!("List of devices attached\n{line}\n"));
        assert_eq!(
            devices[0].serial,
            "adb-bb0c022c-Pj0nX2 (2)._adb-tls-connect._tcp"
        );
        assert_eq!(devices[0].state, DevState::Device);
    }

    /// 没见过的新状态不要被当成 serial 的一部分，也不要整条丢掉。
    #[test]
    fn keeps_unknown_state_with_old_split() {
        let line = "192.168.1.5:5555 weird";
        let devices = parse_devices(&format!("List of devices attached\n{line}\n"));
        assert_eq!(devices[0].serial, "192.168.1.5:5555");
        assert_eq!(devices[0].state, DevState::Other);
    }

    /// 只去掉 adb 那种 ` (数字)` 序号，名字里正常带括号的不能被切。
    #[test]
    fn strips_dup_suffix_only_for_numbered_names() {
        assert_eq!(
            strip_dup_suffix("adb-bb0c022c-Pj0nX2 (2)"),
            "adb-bb0c022c-Pj0nX2"
        );
        assert_eq!(
            strip_dup_suffix("adb-bb0c022c-Pj0nX2"),
            "adb-bb0c022c-Pj0nX2"
        );
        assert_eq!(strip_dup_suffix("adb-x (two)"), "adb-x (two)");
    }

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
    use super::{is_connect_service, parse_mdns_line};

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

    /// 真机实测的一行：`adb-bb0c022c _adb._tcp 192.168.1.116:5555`（`adb tcpip 5555`
    /// 之后 adbd 广播的老式服务）。原来只认 `_adb-tls-connect`，这种整行被过滤掉，
    /// 界面上一条都不显示。
    #[test]
    fn accepts_legacy_adb_tcp_service() {
        let service = parse_mdns_line("adb-bb0c022c\t_adb._tcp\t192.168.1.116:5555")
            .expect("TAB 分隔的 _adb._tcp 行要解析出来");
        assert_eq!(service.instance, "adb-bb0c022c");
        assert_eq!(service.kind, "_adb._tcp");
        assert_eq!(service.address, "192.168.1.116:5555");
        assert!(is_connect_service(&service.kind));
    }

    #[test]
    fn connect_service_covers_both_kinds_only() {
        assert!(is_connect_service("_adb-tls-connect._tcp"));
        assert!(is_connect_service("_adb-tls-connect._tcp."));
        assert!(is_connect_service("_adb._tcp"));
        assert!(is_connect_service("_adb._tcp."));
        // 配对端口连不上，必须排除。
        assert!(!is_connect_service("_adb-tls-pairing._tcp"));
        assert!(!is_connect_service(""));
    }
}

#[cfg(test)]
mod probe_tests {
    use super::port_reachable;
    use std::net::TcpListener;
    use std::time::Duration;

    /// 在本地开一个监听端口当「活着的 mDNS 条目」：能连上算有效，端口 1 这种没人听的
    /// 算失效，地址根本解析不出来也当失效（探活只用来标注，不抛错）。
    #[test]
    fn port_reachable_checks_tcp_reachability() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind 本地临时端口");
        let port = listener.local_addr().expect("读本地端口").port();
        assert!(port_reachable(
            &format!("127.0.0.1:{port}"),
            Duration::from_millis(500)
        ));
        assert!(!port_reachable("127.0.0.1:1", Duration::from_millis(250)));
        assert!(!port_reachable("这不是地址", Duration::from_millis(250)));
    }
}

#[cfg(test)]
mod mdns_diag_tests {
    use super::{classify_mdns_issue, parse_server_status, BonjourState, MdnsIssue, ServerStatus};

    /// 37.x 的 `adb server-status` 节选：两个 mDNS 字段都在，值可能带引号。
    #[test]
    fn parses_37_server_status() {
        let status = parse_server_status(
            "version: \"37.0.3\"\nmdns_backend: LIBADBMDNS\nmdns_enabled: true\n",
        );
        assert_eq!(status.version.as_deref(), Some("37.0.3"));
        assert_eq!(status.mdns_backend.as_deref(), Some("LIBADBMDNS"));
        assert_eq!(status.mdns_enabled, Some(true));
    }

    #[test]
    fn parses_mdns_disabled() {
        let status = parse_server_status("mdns_enabled: false\n");
        assert_eq!(status.mdns_enabled, Some(false));
        assert!(status.mdns_backend.is_none());
    }

    /// 真机实测（35.0.2）：版本是构建号，路径带引号且反斜杠被转义过。
    #[test]
    fn parses_35_server_status() {
        let text = "usb_backend: NATIVE\n\
                    mdns_backend: OPENSCREEN\n\
                    version: \"35.0.2\"\n\
                    build: \"12147458\"\n\
                    executable_absolute_path: \"D:\\\\Program Files\\\\adbtools-rust\\\\bin\\\\tools\\\\platform-tools\\\\adb.exe\"\n\
                    log_absolute_path: \"C:\\\\Users\\\\libuy\\\\AppData\\\\Local\\\\Temp\\\\adb.log\"\n\
                    os: \"Windows 10.0.26300\"\n";
        let status = parse_server_status(text);
        assert_eq!(status.version.as_deref(), Some("35.0.2"));
        assert_eq!(status.build.as_deref(), Some("12147458"));
        assert_eq!(status.usb_backend.as_deref(), Some("NATIVE"));
        assert_eq!(status.mdns_backend.as_deref(), Some("OPENSCREEN"));
        assert_eq!(
            status.executable.as_deref(),
            Some("D:\\Program Files\\adbtools-rust\\bin\\tools\\platform-tools\\adb.exe")
        );
        assert_eq!(status.mdns_enabled, None);
    }

    /// 老版本 adb 只回 version，两个字段都得留 None，别误判成「被关掉」。
    #[test]
    fn old_adb_has_no_mdns_fields() {
        let status = parse_server_status("version: 1.0.41\n");
        assert_eq!(status.version.as_deref(), Some("1.0.41"));
        assert!(status.mdns_enabled.is_none());
        assert!(status.mdns_backend.is_none());
    }

    #[test]
    fn empty_output_stays_empty() {
        let status = parse_server_status("");
        assert!(status.version.is_none());
        assert!(status.mdns_enabled.is_none());
        assert!(status.mdns_backend.is_none());
    }

    #[test]
    fn disabled_by_env_wins() {
        let status = ServerStatus {
            mdns_enabled: Some(false),
            ..Default::default()
        };
        assert_eq!(
            classify_mdns_issue("anything", &status, BonjourState::Running),
            MdnsIssue::DisabledByEnv
        );
    }

    /// Bonjour 停了时 adb 的原文里带 `mdns daemon` 一类字样，要归到「服务已停用」。
    #[test]
    fn bonjour_stopped_from_daemon_text() {
        let err = "failed to connect to mdns daemon";
        assert_eq!(
            classify_mdns_issue(err, &ServerStatus::default(), BonjourState::Stopped),
            MdnsIssue::BonjourStopped
        );
    }

    #[test]
    fn bonjour_missing_when_not_installed() {
        let err = "failed to connect to mdns daemon";
        assert_eq!(
            classify_mdns_issue(err, &ServerStatus::default(), BonjourState::NotInstalled),
            MdnsIssue::BonjourMissing
        );
    }

    /// 纯超时（`run_timeout` 的文案）不该被当成 Bonjour 问题。
    #[test]
    fn timeout_text() {
        assert_eq!(
            classify_mdns_issue(
                "adb mdns services 无响应（超时 6 秒）",
                &ServerStatus::default(),
                BonjourState::Running
            ),
            MdnsIssue::Timeout
        );
    }

    #[test]
    fn other_keeps_first_line() {
        let issue = classify_mdns_issue(
            "error: unknown host service 'mdns:services'",
            &ServerStatus::default(),
            BonjourState::Unknown,
        );
        assert_eq!(
            issue,
            MdnsIssue::Other("error: unknown host service 'mdns:services'".to_string())
        );
    }

    /// 后端是编译进来的 openscreen 时，Bonjour 停不停与它无关：别把原因赖到 Bonjour 上。
    /// （真机实测：35.0.2 + OPENSCREEN，Bonjour 已停用，`adb mdns services` 照常工作。）
    #[test]
    fn openscreen_ignores_bonjour_state() {
        let status = ServerStatus {
            mdns_backend: Some("OPENSCREEN".to_string()),
            ..Default::default()
        };
        assert_eq!(
            classify_mdns_issue(
                "adb mdns services 无响应（超时 6 秒）",
                &status,
                BonjourState::Stopped
            ),
            MdnsIssue::Timeout
        );
        assert_eq!(
            classify_mdns_issue(
                "failed to connect to mdns daemon",
                &status,
                BonjourState::Stopped
            ),
            MdnsIssue::Timeout
        );
    }

    /// 老 adb 没有 `mdns_backend` 字段，Windows 上就是 Bonjour 客户端：服务停了就该这么报。
    #[test]
    fn old_adb_blames_stopped_bonjour() {
        assert_eq!(
            classify_mdns_issue("no result", &ServerStatus::default(), BonjourState::Stopped),
            MdnsIssue::BonjourStopped
        );
    }

    /// 后端是 `BONJOUR`、Bonjour 也在跑还失败：结论落在「后端过期」，而不是骂 Bonjour。
    #[test]
    fn stale_backend() {
        let status = ServerStatus {
            mdns_backend: Some("BONJOUR".to_string()),
            mdns_enabled: Some(true),
            ..Default::default()
        };
        assert_eq!(
            classify_mdns_issue("no result", &status, BonjourState::Running),
            MdnsIssue::ObsoleteBackend
        );
    }
}

#[cfg(test)]
mod version_tests {
    use super::parse_version;

    /// 34 起的两行写法：协议版本 + 构建号 + Installed as。
    #[test]
    fn parses_modern_adb() {
        let text = "Android Debug Bridge version 1.0.41\n\
                    Version 35.0.2-12147458\n\
                    Installed as C:\\platform-tools\\adb.exe\n";
        let version = parse_version(text).expect("要解析出来");
        assert_eq!(version.protocol, "1.0.41");
        assert_eq!(version.build.as_deref(), Some("35.0.2-12147458"));
        assert_eq!(
            version.installed_as.as_deref(),
            Some("C:\\platform-tools\\adb.exe")
        );
        assert_eq!(version.label(), "1.0.41 · 35.0.2");
    }

    /// 老版本只有 Revision 行，构建号是提交哈希，标签只留 `-` 前面那段。
    #[test]
    fn parses_old_revision() {
        let text = "Android Debug Bridge version 1.0.32\nRevision 23c92a37e5a6-android\n";
        let version = parse_version(text).expect("要解析出来");
        assert_eq!(version.protocol, "1.0.32");
        assert_eq!(version.build.as_deref(), Some("23c92a37e5a6-android"));
        assert_eq!(version.label(), "1.0.32 · 23c92a37e5a6");
        assert!(version.installed_as.is_none());
    }

    /// 不是 adb 的可执行文件（或者根本没输出）不能瞎猜出版本。
    #[test]
    fn rejects_garbage() {
        assert!(parse_version("").is_none());
        assert!(parse_version("Microsoft Windows [Version 10.0.22631.4169]").is_none());
        assert!(parse_version("'adb' 不是内部或外部命令，也不是可运行的程序").is_none());
    }
}

#[cfg(test)]
mod candidate_tests {
    use super::{candidates, find_in_path_var, merge_candidates, parse_listener_pid};

    /// 同一个文件从两处找到时只留一行，来源合并；顺序按第一次出现。
    #[test]
    fn merges_same_file_from_multiple_sources() {
        let merged = merge_candidates(vec![
            (
                "C:\\sdk\\platform-tools\\adb.exe".to_string(),
                "随包".to_string(),
            ),
            ("C:\\other\\adb.exe".to_string(), "PATH".to_string()),
            (
                "c:\\SDK\\platform-tools\\ADB.EXE".to_string(),
                "PATH".to_string(),
            ),
            ("C:\\other\\adb.exe".to_string(), "手动指定".to_string()),
        ]);
        assert_eq!(merged.len(), 2);
        assert_eq!(
            merged[0].origins,
            vec!["随包".to_string(), "PATH".to_string()]
        );
        assert_eq!(
            merged[1].origins,
            vec!["PATH".to_string(), "手动指定".to_string()]
        );
    }

    /// 正在跑 server 的那个 adb 也是候选，排在「当前使用」后面、其它来源前面。
    #[test]
    fn lists_server_exe_right_after_active() {
        let merged = candidates(
            "C:\\fake-active\\adb.exe",
            Some("C:\\fake-bundled\\adb.exe"),
            "",
            Some("C:\\fake-old\\platform-tools\\adb.exe"),
        );
        assert_eq!(merged[0].path, "C:\\fake-active\\adb.exe");
        assert_eq!(merged[1].path, "C:\\fake-old\\platform-tools\\adb.exe");
        assert_eq!(merged[1].origins, vec!["运行中的 server".to_string()]);
    }

    /// server 的 exe 同时来自别的来源时合并成一行，不重复列。
    #[test]
    fn merges_server_exe_with_other_origins() {
        let merged = candidates(
            "C:\\fake-active\\adb.exe",
            Some("D:\\sdk\\adb.exe"),
            "",
            Some("d:\\SDK\\ADB.EXE"),
        );
        let server_entries: Vec<_> = merged
            .iter()
            .filter(|candidate| candidate.path.eq_ignore_ascii_case("d:\\sdk\\adb.exe"))
            .collect();
        assert_eq!(server_entries.len(), 1, "同一个文件只留一行：{merged:?}");
        assert_eq!(
            server_entries[0].origins,
            vec!["运行中的 server".to_string(), "随包".to_string()]
        );
    }

    /// 没有 server 时来源只按原顺序走，不多出空行。
    #[test]
    fn no_server_keeps_old_list() {
        let merged = candidates("C:\\fake-active\\adb.exe", None, "", None);
        assert_eq!(merged[0].path, "C:\\fake-active\\adb.exe");
        assert_eq!(merged[0].origins, vec!["当前使用".to_string()]);
        assert!(!merged.iter().any(|candidate| candidate.path.is_empty()));
    }

    /// `netstat -ano` 里认监听 127.0.0.1:<port> 的那一行，取末列 PID。
    #[test]
    fn reads_pid_of_listening_port() {
        let table = "\
活动连接\r\n\
  协议  本地地址          外部地址        状态           PID\r\n\
  TCP    127.0.0.1:5037         0.0.0.0:0              LISTENING       12345\r\n\
  TCP    127.0.0.1:5037         127.0.0.1:51234        ESTABLISHED     12345\r\n\
  TCP    127.0.0.1:5000         0.0.0.0:0              LISTENING       777\r\n";
        assert_eq!(parse_listener_pid(table, 5037), Some(12345));
        // 只认监听项：连接态那行不能拿去当答案。
        assert_eq!(
            parse_listener_pid(
                "  TCP    127.0.0.1:5037    127.0.0.1:51234    ESTABLISHED    12345",
                5037
            ),
            None
        );
        assert_eq!(parse_listener_pid(table, 5039), None);
        assert_eq!(parse_listener_pid("", 5037), None);
    }

    /// 真实 PATH 里每个目录里的 adb.exe 都要列出来，缺目录/空目录跳过。
    #[test]
    fn finds_every_adb_in_path() {
        let root = std::env::temp_dir().join(format!("adbtools-path-{}", std::process::id()));
        let first = root.join("one");
        let second = root.join("two");
        let empty = root.join("empty");
        for dir in [&first, &second, &empty] {
            std::fs::create_dir_all(dir).expect("建临时目录");
        }
        std::fs::write(first.join("adb.exe"), "").expect("放假 adb");
        std::fs::write(second.join("adb.exe"), "").expect("放假 adb");

        let path = std::env::join_paths([&first, &empty, &second, &root]).expect("拼 PATH");
        let found = find_in_path_var(&path, "adb");
        assert_eq!(found.len(), 2, "两个目录各一个，实际 {found:?}");
        assert!(found[0].ends_with("one\\adb.exe") || found[0].ends_with("one/adb.exe"));
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(all(test, windows))]
mod live_env_tests {
    use super::{probe_env, Adb, ServerProbe};

    /// 真机验证：随包 adb 在的话，检测要能列出候选、读出真实版本，并拿到 server 状态。
    ///
    /// 要碰本机的 adb / server，默认忽略，验证时手动跑：
    /// `cargo test -- --ignored live_probe_bundled_adb`
    #[test]
    #[ignore = "需要本机有 adb，验证时手动跑一次"]
    fn live_probe_bundled_adb() {
        let bundled = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tools")
            .join("platform-tools")
            .join("adb.exe");
        if !bundled.is_file() {
            println!("没有随包 adb，跳过");
            return;
        }
        let exe = bundled.display().to_string();
        let report = probe_env(&Adb::new(exe.clone()), Some(&exe), "");
        assert!(
            report.active_entry().is_some(),
            "要标出当前在用的那条：{:?}",
            report.candidates
        );
        let versions: Vec<String> = report
            .candidates
            .iter()
            .map(|candidate| match &candidate.version {
                Ok(version) => format!(
                    "{} => {}（{}）",
                    candidate.path,
                    version.label(),
                    candidate.origins.join(" · ")
                ),
                Err(err) => format!("{} => 失败：{err}", candidate.path),
            })
            .collect();
        assert!(
            report.candidates.iter().any(|c| c.version.is_ok()),
            "至少一个候选要读出真实版本：{versions:?}"
        );
        match &report.server {
            ServerProbe::Running(status) => {
                assert!(
                    status.version.is_some(),
                    "server 版本没解析出来：{status:?}"
                );
                // server 报的 exe 一定要能在候选里找到（找不到 path 字段的是老 server，跳过）。
                if let Some(exe) = &status.executable {
                    let hit = report
                        .candidates
                        .iter()
                        .find(|candidate| candidate.path.eq_ignore_ascii_case(exe));
                    assert!(
                        hit.is_some(),
                        "server 的 exe 没进候选：{exe}，候选 {versions:?}"
                    );
                    if let Some(hit) = hit {
                        assert!(
                            hit.origins.iter().any(|origin| origin == "运行中的 server"),
                            "候选没标出来源：{hit:?}"
                        );
                    }
                }
                println!(
                    "候选：{versions:?}\nserver：{status:?}\n端点：{}",
                    report.endpoint_label()
                );
            }
            other => println!("候选：{versions:?}\nserver 没在跑：{other:?}"),
        }
    }
}

#[cfg(test)]
mod server_target_tests {
    use super::server_target_from;

    #[test]
    fn defaults_to_5037() {
        assert_eq!(server_target_from(None, None), (Some(5037), None));
        assert_eq!(
            server_target_from(None, Some("5038".to_string())),
            (Some(5038), None)
        );
        // 坏值退回默认端口，不要因此不做预检。
        assert_eq!(
            server_target_from(None, Some("abc".to_string())),
            (Some(5037), None)
        );
    }

    /// `tcp:` 形式的 socket 能拆出端口；文件 socket 不做 TCP 预检，交给 adb 判断。
    #[test]
    fn socket_wins_over_port() {
        let (port, socket) = server_target_from(
            Some("tcp:127.0.0.1:5039".to_string()),
            Some("5038".to_string()),
        );
        assert_eq!(port, Some(5039));
        assert_eq!(socket.as_deref(), Some("tcp:127.0.0.1:5039"));

        let (port, socket) = server_target_from(Some("C:\\temp\\adb.sock".to_string()), None);
        assert_eq!(port, None);
        assert_eq!(socket.as_deref(), Some("C:\\temp\\adb.sock"));
    }
}

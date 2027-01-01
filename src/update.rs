//! 在线更新：查 GitHub 上的最新 Release、下载 setup.exe、校验后交给 NSIS 安装向导。
//!
//! 不引 HTTP 库：Windows 10 1803 起系统自带 `curl.exe`，查 API 和下载安装包都用它，
//! 这样依赖表里仍然只有 cpui 和 qrcode，不用为一个 GET 请求塞进整套 TLS。子进程一律带
//! `CREATE_NO_WINDOW`，和 `shell_menu` 一样不会闪黑框。
//!
//! GitHub 的 JSON 用本文件里那个小解析器读（只求能取字段，不追求完整规范）：
//! 为了一个接口引 serde 不划算，用法和 `command_examples.json` 那套手写解析一致。

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

/// 最新 Release 的接口。只取正式版：草稿和预发布不会出现在 `/latest` 里。
const API_LATEST: &str = "https://api.github.com/repos/buyili/adbtools-rust/releases/latest";

/// GitHub API 不带 User-Agent 会直接 403。
const USER_AGENT: &str = concat!("adbtools-rust/", env!("CARGO_PKG_VERSION"));

/// 下载目录：`%TEMP%\adbtools-rust-update\`，安装完留着也没关系。
const TEMP_DIR: &str = "adbtools-rust-update";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
    /// API 里 `digest` 字段的 sha256，老接口没有这个字段时为 `None`。
    pub sha256: Option<String>,
}

/// 一个已发布的版本。
#[derive(Debug, Clone)]
pub struct Release {
    /// 去掉 `v` 的版本号，用来比较和展示。
    pub version: String,
    /// Release 网页地址。
    pub page: String,
    /// 发布日期（`YYYY-MM-DD`）。
    pub published: String,
    /// Release 说明（Markdown 原文，界面上只当纯文本展示）。
    pub notes: String,
    /// 单文件安装包 `*-setup.exe`。没有它就没法走自动更新。
    pub setup: Option<Asset>,
}

// ------------------------------------------------------------------ 查询

/// 查最新 Release。失败时返回一句能直接显示给用户的话。
pub fn check() -> Result<Release, String> {
    let out = run(&[
        "-sS",
        "-L",
        "--connect-timeout",
        "8",
        "--max-time",
        "25",
        "-A",
        USER_AGENT,
        "-H",
        "Accept: application/vnd.github+json",
        // 状态码贴在 body 后面单独一行，200 之外按错误处理。
        "-w",
        "\n%{http_code}",
        API_LATEST,
    ])?;

    let body = String::from_utf8_lossy(&out.0).into_owned();
    let stderr = String::from_utf8_lossy(&out.1).into_owned();
    let (body, code) = match body.rsplit_once('\n') {
        Some((body, code)) => (body, code.trim().parse::<u16>().unwrap_or(0)),
        None => (body.as_str(), 0),
    };
    match code {
        200 => {}
        403 => return Err("GitHub 拒绝了请求（可能触发了频率限制，过一会儿再试）".into()),
        404 => return Err("仓库或 Release 不存在".into()),
        0 => {
            let first = stderr
                .lines()
                .next()
                .unwrap_or("网络不可用")
                .trim()
                .to_string();
            return Err(format!("连不上 GitHub：{first}"));
        }
        other => return Err(format!("GitHub 返回 HTTP {other}")),
    }

    let json = parse_json(body).map_err(|err| format!("Release 数据解析失败：{err}"))?;
    release_of(&json)
}

fn release_of(json: &Json) -> Result<Release, String> {
    let tag = json
        .get("tag_name")
        .and_then(Json::as_str)
        .ok_or("Release 里没有 tag_name")?
        .to_string();
    let version = tag.trim().trim_start_matches('v').to_string();
    if version.is_empty() {
        return Err("Release 的 tag 是空的".into());
    }
    let page = json
        .get("html_url")
        .and_then(Json::as_str)
        .unwrap_or_default()
        .to_string();
    let published: String = json
        .get("published_at")
        .and_then(Json::as_str)
        .unwrap_or_default()
        .chars()
        .take(10)
        .collect();
    let notes = json
        .get("body")
        .and_then(Json::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();

    let mut setup = None;
    let assets = json.get("assets").and_then(Json::as_array).unwrap_or(&[]);
    for item in assets {
        let (Some(name), Some(url)) = (
            item.get("name").and_then(Json::as_str),
            item.get("browser_download_url").and_then(Json::as_str),
        ) else {
            continue;
        };
        // 只认单文件安装包：`*-setup.exe`。`.sha256`、zip、msi 都跳过。
        if !name.ends_with("-setup.exe") {
            continue;
        }
        setup = Some(Asset {
            name: name.to_string(),
            url: url.to_string(),
            size: item.get("size").and_then(Json::as_f64).unwrap_or(0.0) as u64,
            sha256: item
                .get("digest")
                .and_then(Json::as_str)
                .and_then(|digest| digest.strip_prefix("sha256:"))
                .map(|hex| hex.to_ascii_lowercase()),
        });
    }

    Ok(Release {
        version,
        page,
        published,
        notes: plain_notes(&notes),
        setup,
    })
}

/// 把 Release 说明的 Markdown 收拾成能当纯文本看的几行。
///
/// GitHub 上 dist 自动生成的说明带表格、代码块和一堆 `[文字](链接)`，原样塞进对话框
/// 全是竖线和 URL。这里只做删减：去掉代码围栏和表格分隔行、链接只留文字、表格行压成
/// `·` 分隔的一行、反引号去掉、连续空行合成一个。
pub fn plain_notes(markdown: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut blanks = 0;
    for raw in markdown.lines() {
        let line = raw.trim();
        if line.starts_with("```") {
            continue;
        }
        // 表格的分隔行：只有竖线、横线、冒号和空格。
        if line.starts_with('|') && line.chars().all(|ch| matches!(ch, '|' | '-' | ':' | ' ')) {
            continue;
        }
        let mut text = strip_links(line).replace('`', "");
        if text.trim_start().starts_with('|') {
            let cells: Vec<&str> = text
                .split('|')
                .map(str::trim)
                .filter(|cell| !cell.is_empty())
                .collect();
            text = cells.join(" · ");
        }
        let text = text
            .trim_start_matches('#')
            .trim_start_matches('>')
            .trim()
            .to_string();
        if text.is_empty() {
            blanks += 1;
            if blanks > 1 {
                continue;
            }
        } else {
            blanks = 0;
        }
        lines.push(text);
    }
    let text = lines.join("\n").trim().to_string();
    // 太长的说明没人看得完，截断后指路 Release 页面。
    if text.chars().count() > 4000 {
        let cut: String = text.chars().take(4000).collect();
        format!("{cut}\n…完整的说明见 Release 页面")
    } else {
        text
    }
}

/// `[文字](链接)` → `文字`，其余原样保留。
fn strip_links(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(start) = rest.find('[') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(mid) = after.find(']') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let label = &after[..mid];
        let after_label = &after[mid + 1..];
        if let Some(inside) = after_label.strip_prefix('(') {
            if let Some(end) = inside.find(')') {
                out.push_str(label);
                rest = &inside[end + 1..];
                continue;
            }
        }
        out.push('[');
        out.push_str(label);
        out.push(']');
        rest = after_label;
    }
    out.push_str(rest);
    out
}

/// `latest` 是否比 `current` 新。只比三段数字，`1.0.3-beta` 和 `1.0.3` 视为同一版。
pub fn is_newer(latest: &str, current: &str) -> bool {
    match (core_version(latest), core_version(current)) {
        (Some(new), Some(old)) => new > old,
        _ => false,
    }
}

fn core_version(text: &str) -> Option<(u64, u64, u64)> {
    let core = text.trim().trim_start_matches('v');
    let core = core.split(['-', '+']).next().unwrap_or_default();
    let mut nums = [0u64; 3];
    let mut seen = 0;
    for (slot, part) in nums.iter_mut().zip(core.split('.')) {
        *slot = part.parse().ok()?;
        seen += 1;
    }
    (seen > 0).then_some((nums[0], nums[1], nums[2]))
}

// ------------------------------------------------------------------ 下载

/// `%TEMP%\adbtools-rust-update\`。
pub fn temp_dir() -> PathBuf {
    std::env::temp_dir().join(TEMP_DIR)
}

/// 安装包落盘的位置。
pub fn target_path(asset: &Asset) -> PathBuf {
    temp_dir().join(&asset.name)
}

/// 下载并校验。`progress` 每 250ms 收到一次已下载的字节数，`cancel` 置真就掐掉 curl。
///
/// 校验用系统自带的 `certutil -hashfile`，省得为一次 sha256 引一个 crate。
pub fn download(
    asset: &Asset,
    cancel: &AtomicBool,
    progress: &dyn Fn(u64),
) -> Result<PathBuf, String> {
    let dest = target_path(asset);
    if let Some(dir) = dest.parent() {
        fs::create_dir_all(dir).map_err(|err| format!("建不了下载目录：{err}"))?;
    }

    // 上次下到一半就被关掉的话，文件还在临时目录里：对得上就不重复下载。
    if let Ok(meta) = fs::metadata(&dest) {
        let size_ok = asset.size == 0 || meta.len() == asset.size;
        let hash_ok = match &asset.sha256 {
            Some(expected) => sha256_of(&dest)
                .map(|actual| actual.eq_ignore_ascii_case(expected))
                .unwrap_or(false),
            None => meta.len() > 0,
        };
        if size_ok && hash_ok {
            progress(meta.len());
            return Ok(dest);
        }
    }
    let _ = fs::remove_file(&dest);

    let mut child = spawn_curl(&asset.url, &dest)?;
    loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = fs::remove_file(&dest);
            return Err("已取消".into());
        }
        thread::sleep(Duration::from_millis(250));
        let done = fs::metadata(&dest).map(|meta| meta.len()).unwrap_or(0);
        progress(done);
        match child.try_wait() {
            Ok(Some(status)) => {
                let stderr = read_stderr(&mut child);
                if cancel.load(Ordering::Relaxed) {
                    let _ = fs::remove_file(&dest);
                    return Err("已取消".into());
                }
                if !status.success() {
                    let first = stderr
                        .lines()
                        .next()
                        .unwrap_or("curl 提前退出")
                        .trim()
                        .to_string();
                    let _ = fs::remove_file(&dest);
                    return Err(format!("下载中断：{first}"));
                }
                break;
            }
            Ok(None) => continue,
            Err(err) => return Err(format!("等待下载进程失败：{err}")),
        }
    }

    let size = fs::metadata(&dest).map(|meta| meta.len()).unwrap_or(0);
    if size == 0 {
        return Err("下载下来的文件是空的".into());
    }
    if let Some(expected) = &asset.sha256 {
        let actual = sha256_of(&dest)?;
        if !actual.eq_ignore_ascii_case(expected) {
            let _ = fs::remove_file(&dest);
            return Err(format!(
                "校验不一致（期望 {expected}，实际 {actual}），已删除"
            ));
        }
    }
    progress(size);
    Ok(dest)
}

fn spawn_curl(url: &str, dest: &Path) -> Result<Child, String> {
    let mut command = Command::new(curl_exe());
    // --retry*：GitHub 的下载会跳到 objects.githubusercontent.com，国内偶尔被重置，
    // 重试几次比让用户看着 0% 干等强。
    command
        .args([
            "-sS",
            "-L",
            "--fail",
            "--connect-timeout",
            "10",
            "--max-time",
            "300",
            "--retry",
            "3",
            "--retry-delay",
            "2",
            "--retry-all-errors",
            "-A",
            USER_AGENT,
            "-o",
        ])
        .arg(dest)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    hide_console(&mut command);
    command
        .spawn()
        .map_err(|err| format!("启动 curl 失败：{err}"))
}

fn read_stderr(child: &mut Child) -> String {
    use std::io::Read;
    let mut text = String::new();
    if let Some(mut pipe) = child.stderr.take() {
        let _ = pipe.read_to_string(&mut text);
    }
    text
}

/// 文件的 sha256（小写十六进制）。走 `certutil`，输出按「哪一行是 64 位十六进制」来认，
/// 不依赖它那句本地化的提示文字。
pub fn sha256_of(path: &Path) -> Result<String, String> {
    let mut command = Command::new("certutil");
    command
        .args(["-hashfile"])
        .arg(path)
        .arg("SHA256")
        .stdin(Stdio::null());
    hide_console(&mut command);
    let output = command
        .output()
        .map_err(|err| format!("运行 certutil 失败：{err}"))?;
    let text = String::from_utf8_lossy(&output.stdout);
    for line in text.lines() {
        let compact: String = line.chars().filter(|ch| !ch.is_whitespace()).collect();
        if compact.len() == 64 && compact.chars().all(|ch| ch.is_ascii_hexdigit()) {
            return Ok(compact.to_ascii_lowercase());
        }
    }
    Err("certutil 没有输出哈希".into())
}

// ------------------------------------------------------------------ 收尾动作

/// 自动更新时静默安装用的参数：`/S` 不弹向导，`/RESTART` 装完自动重启新版。
pub const SILENT_INSTALL_ARGS: &[&str] = &["/S", "/RESTART"];

/// 拉起 NSIS 安装包。调用方随后要自己退出，否则安装程序替换不了 exe。
///
/// 必须走 `ShellExecuteW` 的 `runas`：setup.exe 带 `requireAdministrator`，普通权限的
/// 进程直接 `CreateProcess` 会拿到 740（ERROR_ELEVATION_REQUIRED），`Command::spawn`
/// 一定失败——这个坑是实测出来的。`runas` 会弹 UAC，用户点了「否」就返回错误，
/// 调用方照旧留在界面上，不该退出。
///
/// `args` 为空时拉起图形安装向导；自动更新传 [`SILENT_INSTALL_ARGS`] 静默安装并重启。
#[cfg(windows)]
pub fn launch_installer(path: &Path, args: &[&str]) -> Result<(), String> {
    shell_execute(path, "runas", args)
}

#[cfg(windows)]
fn shell_execute(path: &Path, verb: &str, args: &[&str]) -> Result<(), String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn ShellExecuteW(
            hwnd: isize,
            op: *const u16,
            file: *const u16,
            params: *const u16,
            dir: *const u16,
            show: i32,
        ) -> isize;
    }

    if !path.is_file() {
        return Err(format!("安装包不见了：{}", path.display()));
    }
    let wide = |text: &OsStr| -> Vec<u16> {
        let mut buffer: Vec<u16> = text.encode_wide().collect();
        buffer.push(0);
        buffer
    };
    let file = wide(path.as_os_str());
    let op = wide(OsStr::new(verb));
    let params = (!args.is_empty()).then(|| wide(OsStr::new(&args.join(" "))));
    // SW_SHOWNORMAL = 1
    let code = unsafe {
        ShellExecuteW(
            0,
            op.as_ptr(),
            file.as_ptr(),
            params.as_ref().map_or(std::ptr::null(), |line| line.as_ptr()),
            std::ptr::null(),
            1,
        )
    };
    // ShellExecuteW 的返回值 > 32 才算成功，其余是 0..=32 的 SE_ERR_*。
    if code as isize > 32 {
        Ok(())
    } else {
        Err(format!(
            "启动安装包失败（ShellExecute 返回 {}，可能是 UAC 被取消）",
            code as isize
        ))
    }
}

#[cfg(not(windows))]
pub fn launch_installer(path: &Path, _args: &[&str]) -> Result<(), String> {
    let mut command = Command::new(path);
    if let Some(dir) = path.parent() {
        command.current_dir(dir);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|err| format!("启动安装包失败：{err}"))
}

/// 用系统默认浏览器打开链接。
pub fn open_url(url: &str) -> Result<(), String> {
    let mut command = Command::new("rundll32.exe");
    command.arg("url.dll,FileProtocolHandler").arg(url);
    hide_console(&mut command);
    command
        .spawn()
        .map(|_| ())
        .map_err(|err| format!("打不开浏览器：{err}"))
}

/// 在资源管理器里定位到文件（About 里的安装包、环境对话框里的工具路径都走这里）。
pub fn reveal(path: &Path) -> Result<(), String> {
    let mut command = Command::new("explorer.exe");
    // explorer 自己解析命令行，不按 MSVC 的规则还原参数：按它认的 `/select,"<路径>"`
    // 原样传进去，路径带空格（如 `Program Files`）时也能选中文件。
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.raw_arg(select_arg(path));
    }
    #[cfg(not(windows))]
    command.arg(select_arg(path));
    command
        .spawn()
        .map(|_| ())
        .map_err(|err| format!("打不开资源管理器：{err}"))
}

/// 传给 explorer 的 `/select` 参数：路径单独包一层双引号，带空格也不会被拆开。
fn select_arg(path: &Path) -> String {
    format!("/select,\"{}\"", path.display())
}

/// `7.4 MB` 这种给人看的体积。
pub fn human_size(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    if bytes as f64 >= MB {
        format!("{:.1} MB", bytes as f64 / MB)
    } else {
        format!("{:.0} KB", bytes as f64 / 1024.0)
    }
}

// ------------------------------------------------------------------ 子进程

fn curl_exe() -> PathBuf {
    // 系统盘目录用 SystemRoot 拼，别假定一定是 C:\Windows。
    let root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("C:\\Windows"));
    let candidate = root.join("System32").join("curl.exe");
    if candidate.is_file() {
        candidate
    } else {
        PathBuf::from("curl.exe")
    }
}

/// 跑一次 curl，返回 (stdout, stderr)。
fn run(args: &[&str]) -> Result<(Vec<u8>, Vec<u8>), String> {
    let mut command = Command::new(curl_exe());
    command.args(args).stdin(Stdio::null());
    hide_console(&mut command);
    let output = command
        .output()
        .map_err(|err| format!("启动 curl 失败：{err}"))?;
    Ok((output.stdout, output.stderr))
}

fn hide_console(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW：GUI 进程里拉控制台程序不会闪出黑框。
        command.creation_flags(0x0800_0000);
    }
    #[cfg(not(windows))]
    {
        let _ = command;
    }
}

// ------------------------------------------------------------------ JSON

/// 够用的 JSON 值：GitHub 的 Release 只有对象、数组、字符串、数字、布尔和 null。
#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(fields) => fields
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(text) => Some(text),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Json::Num(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Json]> {
        match self {
            Json::Arr(items) => Some(items),
            _ => None,
        }
    }
}

pub fn parse_json(text: &str) -> Result<Json, String> {
    let mut parser = JsonParser { text, pos: 0 };
    let value = parser.value()?;
    parser.skip_space();
    if parser.pos < parser.text.len() {
        return Err(format!("位置 {} 之后还有多余内容", parser.pos));
    }
    Ok(value)
}

struct JsonParser<'a> {
    text: &'a str,
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn rest(&self) -> &'a str {
        &self.text[self.pos..]
    }

    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.pos).copied()
    }

    fn skip_space(&mut self) {
        while let Some(byte) = self.peek() {
            if byte.is_ascii_whitespace() {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn expect(&mut self, literal: &str) -> Result<(), String> {
        if self.rest().starts_with(literal) {
            self.pos += literal.len();
            Ok(())
        } else {
            Err(format!("位置 {} 期望 {literal}", self.pos))
        }
    }

    fn value(&mut self) -> Result<Json, String> {
        self.skip_space();
        match self.peek() {
            Some(b'{') => self.object(),
            Some(b'[') => self.array(),
            Some(b'"') => Ok(Json::Str(self.string()?)),
            Some(b't') => self.expect("true").map(|_| Json::Bool(true)),
            Some(b'f') => self.expect("false").map(|_| Json::Bool(false)),
            Some(b'n') => self.expect("null").map(|_| Json::Null),
            Some(byte) if byte == b'-' || byte.is_ascii_digit() => self.number(),
            Some(byte) => Err(format!("位置 {} 出现非法字符 {}", self.pos, byte as char)),
            None => Err("JSON 意外结束".into()),
        }
    }

    fn object(&mut self) -> Result<Json, String> {
        self.expect("{")?;
        let mut fields = Vec::new();
        self.skip_space();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Json::Obj(fields));
        }
        loop {
            self.skip_space();
            let key = self.string()?;
            self.skip_space();
            self.expect(":")?;
            let value = self.value()?;
            fields.push((key, value));
            self.skip_space();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Json::Obj(fields));
                }
                _ => return Err(format!("对象在位置 {} 没有正确收尾", self.pos)),
            }
        }
    }

    fn array(&mut self) -> Result<Json, String> {
        self.expect("[")?;
        let mut items = Vec::new();
        self.skip_space();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Json::Arr(items));
        }
        loop {
            items.push(self.value()?);
            self.skip_space();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Json::Arr(items));
                }
                _ => return Err(format!("数组在位置 {} 没有正确收尾", self.pos)),
            }
        }
    }

    fn string(&mut self) -> Result<String, String> {
        self.expect("\"")?;
        let mut out = String::new();
        loop {
            let Some(ch) = self.rest().chars().next() else {
                return Err("字符串没有收尾引号".into());
            };
            match ch {
                '"' => {
                    self.pos += 1;
                    return Ok(out);
                }
                '\\' => {
                    self.pos += 1;
                    let Some(escaped) = self.rest().chars().next() else {
                        return Err("转义符在结尾".into());
                    };
                    self.pos += escaped.len_utf8();
                    match escaped {
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        '/' => out.push('/'),
                        'b' => out.push('\u{8}'),
                        'f' => out.push('\u{c}'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        'u' => {
                            let (first, len) = self.hex4()?;
                            self.pos += len;
                            // 代理对：GitHub 的说明里偶尔有 emoji。
                            let ch = if (0xD800..0xDC00).contains(&first) {
                                if self.rest().starts_with("\\u") {
                                    let (second, len2) = self.hex4_at(2)?;
                                    if (0xDC00..0xE000).contains(&second) {
                                        self.pos += len2 + 2;
                                        let code =
                                            0x1_0000 + ((first - 0xD800) << 10) + (second - 0xDC00);
                                        char::from_u32(code).unwrap_or('\u{fffd}')
                                    } else {
                                        '\u{fffd}'
                                    }
                                } else {
                                    '\u{fffd}'
                                }
                            } else {
                                char::from_u32(first).unwrap_or('\u{fffd}')
                            };
                            out.push(ch);
                        }
                        other => out.push(other),
                    }
                }
                other => {
                    self.pos += other.len_utf8();
                    out.push(other);
                }
            }
        }
    }

    fn hex4(&self) -> Result<(u32, usize), String> {
        self.hex4_at(0)
    }

    /// 从当前位置往后 `skip` 个字符开始在四个十六进制位。
    fn hex4_at(&self, skip: usize) -> Result<(u32, usize), String> {
        let rest = self.rest();
        let digits: String = rest.chars().skip(skip).take(4).collect();
        if digits.chars().count() < 4 {
            return Err("\\u 后面的十六进制不完整".into());
        }
        let value =
            u32::from_str_radix(&digits, 16).map_err(|_| "\\u 后面的不是十六进制".to_string())?;
        Ok((value, digits.len()))
    }

    fn number(&mut self) -> Result<Json, String> {
        let start = self.pos;
        while let Some(byte) = self.peek() {
            if byte.is_ascii_digit() || matches!(byte, b'-' | b'+' | b'.' | b'e' | b'E') {
                self.pos += 1;
            } else {
                break;
            }
        }
        self.text[start..self.pos]
            .parse::<f64>()
            .map(Json::Num)
            .map_err(|_| format!("位置 {start} 的数字读不出来"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
      "url": "https://api.github.com/repos/x/y/releases/1",
      "tag_name": "v1.2.3",
      "html_url": "https://github.com/x/y/releases/tag/v1.2.3",
      "published_at": "2026-12-22T01:23:23Z",
      "body": "第一行\n第二行 \"引号\" \u4e2d\u6587",
      "assets": [
        {"name": "adbtools-rust-1.2.3-x64-setup.exe", "size": 7317879,
         "browser_download_url": "https://github.com/x/y/releases/download/v1.2.3/adbtools-rust-1.2.3-x64-setup.exe",
         "digest": "sha256:AF6C26C813E18FF62D351E5C85F2C31A1533EC58D283E6C7CF62F14DE6A0513F"},
        {"name": "adbtools-rust-x86_64-pc-windows-msvc.zip", "size": 9741342,
         "browser_download_url": "https://github.com/x/y/releases/download/v1.2.3/adbtools-rust-x86_64-pc-windows-msvc.zip"},
        {"name": "sha256.sum", "size": 295, "browser_download_url": "https://example/sha256.sum"}
      ]
    }"#;

    #[test]
    fn release_fields_are_read() {
        let release = release_of(&parse_json(SAMPLE).unwrap()).unwrap();
        assert_eq!(release.version, "1.2.3");
        assert_eq!(release.published, "2026-12-22");
        assert!(release.notes.contains("第一行"));
        assert!(release.notes.contains("中文"));
        assert!(release.notes.contains('"'));
        let setup = release.setup.as_ref().expect("应当认到 setup.exe");
        assert_eq!(setup.name, "adbtools-rust-1.2.3-x64-setup.exe");
        assert_eq!(setup.size, 7_317_879);
        assert_eq!(
            setup.sha256.as_deref(),
            Some("af6c26c813e18ff62d351e5c85f2c31a1533ec58d283e6c7cf62f14de6a0513f")
        );
    }

    #[test]
    fn reveal_arg_quotes_the_path() {
        let plain = select_arg(Path::new(r"C:\tools\platform-tools\adb.exe"));
        assert_eq!(plain, r#"/select,"C:\tools\platform-tools\adb.exe""#);
        let spaced = select_arg(Path::new(
            r"D:\Program Files\adbtools-rust\bin\tools\adb.exe",
        ));
        assert_eq!(
            spaced,
            r#"/select,"D:\Program Files\adbtools-rust\bin\tools\adb.exe""#
        );
    }

    #[test]
    fn version_compare() {
        assert!(is_newer("1.0.3", "1.0.2"));
        assert!(is_newer("v1.1.0", "1.0.9"));
        assert!(is_newer("2.0", "1.9.9"));
        assert!(!is_newer("1.0.2", "1.0.2"));
        assert!(!is_newer("1.0.1", "1.0.2"));
        // 预发布和正式版同号时不算更新。
        assert!(!is_newer("1.0.3-beta.1", "1.0.3"));
        assert!(!is_newer("", "1.0.2"));
    }

    #[test]
    fn json_handles_nesting_and_escapes() {
        let json = parse_json(r#"{"a":[{"b":"x\"y"}],"c":null,"d":true,"e":-12.5}"#).unwrap();
        let a = json.get("a").and_then(Json::as_array).unwrap();
        assert_eq!(a[0].get("b").and_then(Json::as_str), Some("x\"y"));
        assert!(matches!(json.get("c"), Some(Json::Null)));
        assert_eq!(json.get("e").and_then(Json::as_f64), Some(-12.5));
        assert!(parse_json("{\"a\":}").is_err());
    }

    #[test]
    fn notes_are_flattened_to_plain_text() {
        let raw = "## 说明\n\n| 文件 | 平台 | 校验 |\n|---|---|---|\n| [a.exe](https://x/a.exe) | x64 | [checksum](https://x/a.exe.sha256) |\n\n```powershell\n.\\a.exe /S\n```\n\n末尾";
        let text = plain_notes(raw);
        assert!(!text.contains("http"), "{text}");
        assert!(!text.contains('|'), "{text}");
        assert!(!text.contains("```"), "{text}");
        assert!(!text.contains("## "), "{text}");
        assert!(text.starts_with("说明"), "{text}");
        assert!(text.contains("a.exe · x64 · checksum"), "{text}");
        assert!(text.contains(".\\a.exe /S"), "{text}");
    }

    #[test]
    fn human_size_formats() {
        assert_eq!(human_size(7_317_879), "7.0 MB");
        assert_eq!(human_size(2048), "2 KB");
    }

    #[test]
    #[ignore = "需要联网，验证时手动跑一次"]
    fn live_check_and_download() {
        let release = check().expect("查 Release 失败");
        println!(
            "latest={} published={} page={}",
            release.version, release.published, release.page
        );
        let asset = release.setup.as_ref().expect("Release 上没有 setup.exe");
        println!("asset={} size={}", asset.name, asset.size);
        let cancel = AtomicBool::new(false);
        let path = download(asset, &cancel, &|done| {
            if done % (1024 * 1024) < 300 {
                println!("  progress {done}");
            }
        })
        .expect("下载或校验失败");
        println!(
            "saved={} bytes={}",
            path.display(),
            fs::metadata(&path).unwrap().len()
        );
    }
}

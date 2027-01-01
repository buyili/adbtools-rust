//! Windows 资源管理器右键菜单「使用 ADBTools 打开」。
//!
//! 照搬 Flutter 版 `shell_menu_utils.dart` 的做法：菜单项注册在
//! `HKCU\Software\Classes\*\shell\<key>`（对所有文件类型生效，写 HKCU 不需要管理员权限），
//! `command` 里留 `%1`，Shell 会把被右键的文件路径替换进去，程序启动后直接进待安装列表。
//!
//! Debug 与 Release 用**不同的注册表 key**，能共存、不会互相覆盖；前缀 `ADBToolsRust`
//! 把本项目与 Flutter 版（`ADBTools` / `ADBTools_Debug`）彻底分开，两边各装各的，互不干扰：
//!
//! | 构建 | key | 菜单文案 |
//! | --- | --- | --- |
//! | Debug | `ADBToolsRust_Debug` | 使用 ADBTools (Rust Debug) 打开 |
//! | Release | `ADBToolsRust` | 使用 ADBTools (Rust) 打开 |
//!
//! 菜单图标写在菜单项下的 `Icon` **值**（REG_SZ，`"<exe>",0`），不是 `Icon` 子键——
//! Win11 的 Explorer 不再回退去读子键的默认值，写成子键图标就不显示。老版本写成子键的，
//! `install` 时会顺手删掉（同名值与子键能共存，留着反而让图标行为不确定）。
//!
//! 实现走 `reg.exe`，和原版完全一致。直接调 advapi32 也试过，但
//! `RegCreateKeyExW` 打开已存在的键会莫名返回 ERROR_ACCESS_DENIED（权限其实是够的），
//! 而原版这套命令行在这台机器上一直是好的，没必要为了「不启子进程」去啃这个问题。
//! 子进程带 `CREATE_NO_WINDOW`，不会闪黑框。

use std::process::{Command, Stdio};

/// 当前构建模式对应的 key 与文案，和一个展示用的完整注册表路径。
pub struct Menu {
    pub key: &'static str,
    pub label: &'static str,
    /// `Debug` / `Release`，给对话框展示用。
    pub mode: &'static str,
}

pub const fn current() -> Menu {
    if cfg!(debug_assertions) {
        Menu {
            key: "ADBToolsRust_Debug",
            label: "使用 ADBTools (Rust Debug) 打开",
            mode: "Debug",
        }
    } else {
        Menu {
            key: "ADBToolsRust",
            label: "使用 ADBTools (Rust) 打开",
            mode: "Release",
        }
    }
}

impl Menu {
    /// 注册表根路径（带 `HKEY_CURRENT_USER\` 前缀）。
    pub fn reg_path(&self) -> String {
        format!(
            "HKEY_CURRENT_USER\\Software\\Classes\\*\\shell\\{}",
            self.key
        )
    }

    fn command_path(&self) -> String {
        format!("{}\\command", self.reg_path())
    }
}

/// 菜单项的注册状态。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// 没注册。
    Missing,
    /// 已注册；`path` 是注册表里那个 exe，`None` 表示没读到（键在但 command 空）；
    /// `label` 是注册表里实际写的菜单文案（菜单项的默认值），`None` 表示没读到。
    Installed {
        path: Option<String>,
        label: Option<String>,
    },
}

impl State {
    pub fn installed(&self) -> bool {
        matches!(self, State::Installed { .. })
    }

    /// 注册表里实际的菜单文案；没注册或没读到返回 `None`。
    pub fn label(&self) -> Option<&str> {
        match self {
            State::Installed { label, .. } => label.as_deref(),
            State::Missing => None,
        }
    }

    /// 已注册的 exe 和当前 exe 不是同一个 → 建议更新（exe 被挪走了或换了构建）。
    pub fn stale(&self, exe: &str) -> bool {
        match self {
            State::Installed {
                path: Some(path), ..
            } => !path.eq_ignore_ascii_case(exe),
            _ => false,
        }
    }
}

/// 当前 exe 的绝对路径。
pub fn exe_path() -> String {
    std::env::current_exe()
        .map(|path| path.display().to_string())
        .unwrap_or_default()
}

/// 查当前构建模式菜单项的注册状态。菜单文案一并读出来，设置界面展示的就是注册表里的真值。
pub fn status() -> State {
    let menu = current();
    let label = read_default(&menu.reg_path());
    if let Some(command) = read_default(&menu.command_path()) {
        return State::Installed {
            path: quoted_path(&command),
            label,
        };
    }
    // command 没读到，但键本身在（例如只写了显示名）也算装了。
    if label.is_some() {
        return State::Installed { path: None, label };
    }
    State::Missing
}

/// 注册（或更新）菜单项。失败时带上出错的子键和 reg.exe 的原话。
pub fn install() -> Result<(), String> {
    let menu = current();
    let exe = exe_path();
    let verb = menu.reg_path();
    // 菜单项本身：默认值 = 显示文字。先建键——后面写 `Icon` 值时它必须已经存在，
    // 否则 reg.exe 会报「系统找不到指定的注册表项」。
    add_default(&verb, menu.label).map_err(|err| format!("{verb}：{err}"))?;
    // `Icon` 是菜单项下的**命名值**（不是子键），数据形如 `"C:\path\app.exe",0`：
    // 引号只包路径，逗号和图标序号在引号外。
    add_value(&verb, "Icon", &format!("\"{exe}\",0"))
        .map_err(|err| format!("{verb}\\Icon：{err}"))?;
    // command 子键：`%1` 由 Shell 替换成被右键对象的路径。
    let command = format!("{}\\command", verb);
    add_default(&command, &format!("\"{exe}\" \"%1\""))
        .map_err(|err| format!("{command}：{err}"))?;
    // 老版本把 Icon 写成了同名子键，值不会顶掉子键、两者会共存让图标行为不确定，
    // 这里顺手删掉旧子键；新机器本来就没有，删失败不影响安装。
    let _ = run_reg(&["delete", &format!("{verb}\\Icon"), "/f"]);
    Ok(())
}

/// 删掉整棵菜单项子树。
pub fn uninstall() -> Result<(), String> {
    let menu = current();
    let (code, output) = run_reg(&["delete", &menu.reg_path(), "/f"]);
    if code == 0 {
        Ok(())
    } else {
        Err(format!("reg delete 退出码 {code}：{}", output.trim()))
    }
}

/// 写一个子键的默认值。
fn add_default(key: &str, value: &str) -> Result<(), String> {
    let (code, output) = run_reg(&["add", key, "/ve", "/t", "REG_SZ", "/d", value, "/f"]);
    if code == 0 {
        Ok(())
    } else {
        Err(format!("reg add 退出码 {code}：{}", output.trim()))
    }
}

/// 写一个命名值（`/v <name>`）。键必须已存在。
fn add_value(key: &str, name: &str, value: &str) -> Result<(), String> {
    let (code, output) = run_reg(&["add", key, "/v", name, "/t", "REG_SZ", "/d", value, "/f"]);
    if code == 0 {
        Ok(())
    } else {
        Err(format!("reg add 退出码 {code}：{}", output.trim()))
    }
}

/// 读一个子键的默认值；键或值不存在返回 `None`。
fn read_default(key: &str) -> Option<String> {
    let (code, output) = run_reg(&["query", key, "/ve"]);
    if code != 0 {
        return None;
    }
    value_from_query(&output)
}

/// 读一个命名值（REG_SZ），固定查 64 位视图：安装包按 64 位视图写 HKLM，
/// 这样 32 位进程也能读到同一份。键或值不存在返回 `None`。
///
/// 安装形态识别（`edition.rs`）读安装目录也走这里。
pub(crate) fn query_value(key: &str, name: &str) -> Option<String> {
    let (code, output) = run_reg(&["query", key, "/v", name, "/reg:64"]);
    if code != 0 {
        return None;
    }
    value_from_query(&output)
}

/// 从 `reg query` 的输出里取 `REG_SZ` 那一行冒号后的值。
///
/// 输出形如：
///   HKEY_CURRENT_USER\...\command
///       (默认)    REG_SZ    "C:\path\app.exe" "%1"
fn value_from_query(output: &str) -> Option<String> {
    for line in output.lines() {
        if let Some(index) = line.find("REG_SZ") {
            let value = line[index + "REG_SZ".len()..].trim();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

/// `"C:\path\app.exe" "%1"` → `C:\path\app.exe`。
fn quoted_path(command: &str) -> Option<String> {
    if let Some(start) = command.find('"') {
        let rest = &command[start + 1..];
        if let Some(end) = rest.find('"') {
            return Some(rest[..end].to_string());
        }
        return None;
    }
    // 没带引号（路径里没空格的老记录），取第一个空格前。
    command
        .split_whitespace()
        .next()
        .map(|path| path.to_string())
}

/// 跑一次 `reg.exe`，返回 (退出码, 合并后的输出)。不弹黑框。
fn run_reg(args: &[&str]) -> (i32, String) {
    let mut command = Command::new("reg");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let spawned = command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output();
    match spawned {
        Ok(out) => {
            let code = out.status.code().unwrap_or(-1);
            let mut text = decode(&out.stdout);
            text.push_str(&decode(&out.stderr));
            (code, text)
        }
        Err(err) => (-1, format!("无法运行 reg.exe：{err}")),
    }
}

/// `reg.exe` 按控制台代码页输出（中文系统是 GBK），直接当 UTF-8 读会把中文路径读成乱码，
/// 路径比较就不准了。这里按 ANSI 代码页转成 UTF-16。
#[cfg(windows)]
fn decode(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MultiByteToWideChar(
            code_page: u32,
            flags: u32,
            text: *const u8,
            text_len: i32,
            out: *mut u16,
            out_len: i32,
        ) -> i32;
    }
    unsafe {
        // CP_ACP = 0：跟随系统当前 ANSI 代码页
        let need = MultiByteToWideChar(
            0,
            0,
            bytes.as_ptr(),
            bytes.len() as i32,
            std::ptr::null_mut(),
            0,
        );
        if need <= 0 {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        let mut buf = vec![0u16; need as usize];
        let got = MultiByteToWideChar(
            0,
            0,
            bytes.as_ptr(),
            bytes.len() as i32,
            buf.as_mut_ptr(),
            need,
        );
        String::from_utf16_lossy(&buf[..got.max(0) as usize])
    }
}

#[cfg(not(windows))]
fn decode(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_and_release_use_different_keys() {
        let menu = current();
        // 与 Flutter 版分开：一律挂 ADBToolsRust 前缀，不碰 ADBTools / ADBTools_Debug。
        assert!(menu.key.starts_with("ADBToolsRust"));
        assert!(menu.label.contains("使用 ADBTools"));
        assert!(menu
            .reg_path()
            .starts_with("HKEY_CURRENT_USER\\Software\\Classes\\*\\shell\\ADBToolsRust"));
        if cfg!(debug_assertions) {
            assert_eq!(menu.key, "ADBToolsRust_Debug");
        } else {
            assert_eq!(menu.key, "ADBToolsRust");
        }
    }

    #[test]
    fn stale_compares_ignoring_case() {
        let state = State::Installed {
            path: Some("C:\\App\\ADBTools.exe".to_string()),
            label: Some("使用 ADBTools 打开".to_string()),
        };
        // 只是大小写不同不算过期。
        assert!(!state.stale("c:\\app\\adbtools.exe"));
        assert!(state.stale("C:\\Other\\ADBTools.exe"));
        assert!(!State::Missing.stale("whatever"));
        // 设置界面展示用的就是注册表里的文案。
        assert_eq!(state.label(), Some("使用 ADBTools 打开"));
        assert_eq!(State::Missing.label(), None);
    }

    #[test]
    fn query_output_reads_reg_sz_value() {
        let output = "\r\nHKEY_LOCAL_MACHINE\\Software\\adbtools-rust\r\n    InstallDir    REG_SZ    D:\\Program Files\\adbtools-rust\r\n\r\n";
        assert_eq!(
            value_from_query(output).as_deref(),
            Some(r"D:\Program Files\adbtools-rust")
        );
        assert_eq!(value_from_query("    Value    REG_SZ    \r\n"), None);
        assert_eq!(value_from_query("no value here"), None);
    }

    #[test]
    fn quoted_path_takes_the_exe() {
        assert_eq!(
            quoted_path("\"C:\\Program Files\\x\\a.exe\" \"%1\"").as_deref(),
            Some("C:\\Program Files\\x\\a.exe")
        );
        // 老记录没引号
        assert_eq!(
            quoted_path("C:\\a\\b.exe %1").as_deref(),
            Some("C:\\a\\b.exe")
        );
        assert_eq!(quoted_path("\"broken"), None);
    }
}

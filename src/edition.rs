//! 运行形态识别：当前程序是 setup 安装版还是解压即用的便携版。
//!
//! 只认安装包写在注册表里的安装目录：当前 exe 必须正好是
//! `<安装目录>\bin\adbtools-rust.exe` 才算 setup 安装版。注册表读不到、路径对不上
//! （包括同机另有一份安装版、运行的却是别处解压的便携版）一律按便携版算——
//! 不在 exe 旁边找 `unins000.exe` 之类的就近兜底，同机并存时那样会把便携版误判成安装版。
//!
//! setup 安装版的 exe 在 `bin\` 下，便携版是 zip 直接解压出来的，exe 与 `tools\` 并排，
//! 目录结构与 `resolve_tool` 的查找顺序一致。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// 安装目录在注册表里的主键（installer.nsi 写入的 `InstallDir`）。
const INSTALL_KEY: &str = r"HKLM\Software\adbtools-rust";
/// 控制面板卸载项，InstallDir 读不到时从这里回退。
const UNINSTALL_KEY: &str =
    r"HKLM\Software\Microsoft\Windows\CurrentVersion\Uninstall\adbtools-rust";

/// 安装包把 exe 铺在这个相对路径下。
const INSTALLED_EXE_REL: [&str; 2] = ["bin", "adbtools-rust.exe"];

/// 程序是怎么装到这台机器上的。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edition {
    /// 由 setup.exe 安装到安装目录，带卸载信息。
    Setup,
    /// 绿色版 zip 解压即用（或 exe 被挪出了安装目录）。
    Portable,
}

impl Edition {
    /// About 版本行里显示的名字。
    pub fn label(self) -> &'static str {
        match self {
            Edition::Setup => "setup 安装版",
            Edition::Portable => "便携版",
        }
    }
}

/// 当前进程的运行形态。注册表要起一次 `reg.exe`，进程内只算一次。
pub fn current() -> Edition {
    static CACHED: OnceLock<Edition> = OnceLock::new();
    *CACHED.get_or_init(|| {
        let exe = std::env::current_exe().ok();
        let dir = install_dir();
        classify(exe.as_deref(), dir.as_deref())
    })
}

/// 是否该对这个版本自动下载安装：只有 setup 安装版、开关打开、有 setup 资产、
/// 且本轮进程里还没为这个版本试过（UAC 被拒后不循环重试）。
pub fn should_auto_install(
    edition: Edition,
    enabled: bool,
    has_setup: bool,
    already_tried: bool,
) -> bool {
    edition == Edition::Setup && enabled && has_setup && !already_tried
}

/// 按注册表回退链读安装目录：
/// `InstallDir` → 卸载项 `InstallLocation` → `DisplayIcon` → `UninstallString`。
fn install_dir() -> Option<PathBuf> {
    if let Some(dir) = crate::shell_menu::query_value(INSTALL_KEY, "InstallDir") {
        let dir = dir.trim().trim_matches('"').trim().to_string();
        if !dir.is_empty() {
            return Some(PathBuf::from(dir));
        }
    }
    if let Some(dir) = crate::shell_menu::query_value(UNINSTALL_KEY, "InstallLocation") {
        let dir = dir.trim().trim_matches('"').trim().to_string();
        if !dir.is_empty() {
            return Some(PathBuf::from(dir));
        }
    }
    if let Some(icon) = crate::shell_menu::query_value(UNINSTALL_KEY, "DisplayIcon") {
        if let Some(dir) = dir_from_display_icon(&icon) {
            return Some(dir);
        }
    }
    if let Some(uninstall) = crate::shell_menu::query_value(UNINSTALL_KEY, "UninstallString") {
        if let Some(dir) = dir_from_uninstall_string(&uninstall) {
            return Some(dir);
        }
    }
    None
}

/// `"C:\Program Files\adbtools-rust\bin\adbtools-rust.exe",0` → `C:\Program Files\adbtools-rust`。
fn dir_from_display_icon(text: &str) -> Option<PathBuf> {
    let path = strip_icon_index(text);
    let path = Path::new(&path);
    let name = path.file_name()?.to_str()?;
    if !name.eq_ignore_ascii_case("adbtools-rust.exe") {
        return None;
    }
    // 必须落在 bin\ 下，上一级才是安装目录。
    let bin = path.parent()?;
    if !bin
        .file_name()
        .and_then(|part| part.to_str())
        .is_some_and(|part| part.eq_ignore_ascii_case("bin"))
    {
        return None;
    }
    bin.parent().map(Path::to_path_buf)
}

/// `"C:\Program Files\adbtools-rust\uninstall.exe"` → `C:\Program Files\adbtools-rust`。
fn dir_from_uninstall_string(text: &str) -> Option<PathBuf> {
    let path = first_quoted_or_token(text);
    let path = Path::new(&path);
    let name = path.file_name()?.to_str()?;
    if !name.eq_ignore_ascii_case("uninstall.exe") {
        return None;
    }
    path.parent().map(Path::to_path_buf)
}

/// 去掉图标路径末尾的 `,0` / `,-123`（可能带引号）。
fn strip_icon_index(text: &str) -> String {
    let text = text.trim();
    if let Some(rest) = text.strip_prefix('"') {
        if let Some(end) = rest.find('"') {
            return rest[..end].to_string();
        }
    }
    // 不带引号：找最后一段「,数字」，没有就原样返回。
    if let Some((head, tail)) = text.rsplit_once(',') {
        let tail = tail.trim();
        if !tail.is_empty() && tail.parse::<i32>().is_ok() {
            return head.trim().to_string();
        }
    }
    text.to_string()
}

/// 取第一个引号里的路径；没有引号就取第一个空白前的整段。
fn first_quoted_or_token(text: &str) -> String {
    let text = text.trim();
    if let Some(rest) = text.strip_prefix('"') {
        if let Some(end) = rest.find('"') {
            return rest[..end].to_string();
        }
    }
    text.split_whitespace().next().unwrap_or_default().to_string()
}

/// 判断当前 exe 是不是安装目录里那一份。
fn classify(exe: Option<&Path>, install_dir: Option<&Path>) -> Edition {
    let (Some(exe), Some(dir)) = (exe, install_dir) else {
        return Edition::Portable;
    };
    let mut expected = dir.to_path_buf();
    for part in INSTALLED_EXE_REL {
        expected.push(part);
    }
    // 先 canonicalize：能抹平大小写、8.3 短名、符号链接；exe 不存在（理论上不会）再退回字符串比较。
    if let (Ok(actual), Ok(installed)) = (fs::canonicalize(exe), fs::canonicalize(&expected)) {
        if actual == installed {
            return Edition::Setup;
        }
        return Edition::Portable;
    }
    if same_path(exe, &expected) {
        Edition::Setup
    } else {
        Edition::Portable
    }
}

/// 路径归一化后忽略大小写比较：去 `\\?\` 前缀、统一分隔符、去尾分隔符。
fn same_path(a: &Path, b: &Path) -> bool {
    normalize_path(&a.to_string_lossy()) == normalize_path(&b.to_string_lossy())
}

fn normalize_path(text: &str) -> String {
    let mut out = text.trim().replace('/', "\\");
    if let Some(rest) = out.strip_prefix(r"\\?\") {
        out = rest.to_string();
    }
    while out.len() > 3 && out.ends_with('\\') {
        out.pop();
    }
    out.to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_icon_yields_install_dir() {
        let dir = dir_from_display_icon(r#""C:\Program Files\adbtools-rust\bin\adbtools-rust.exe",0"#);
        assert_eq!(dir.as_deref(), Some(Path::new(r"C:\Program Files\adbtools-rust")));

        // 不带引号、带正数图标序号也能认
        let dir = dir_from_display_icon(r"C:\Tools\adbtools-rust\bin\adbtools-rust.exe,1");
        assert_eq!(dir.as_deref(), Some(Path::new(r"C:\Tools\adbtools-rust")));

        // 不是 bin\ 下的 adbtools-rust.exe 不认
        assert!(dir_from_display_icon(r#""C:\x\uninstall.exe",0"#).is_none());
        assert!(dir_from_display_icon(r#""C:\x\adbtools-rust.exe",0"#).is_none());
    }

    #[test]
    fn uninstall_string_yields_install_dir() {
        let dir = dir_from_uninstall_string(r#""C:\Program Files\adbtools-rust\uninstall.exe""#);
        assert_eq!(dir.as_deref(), Some(Path::new(r"C:\Program Files\adbtools-rust")));
        let dir = dir_from_uninstall_string(r"C:\Tools\adbtools-rust\uninstall.exe /S");
        assert_eq!(dir.as_deref(), Some(Path::new(r"C:\Tools\adbtools-rust")));
        assert!(dir_from_uninstall_string(r#""C:\x\other.exe""#).is_none());
    }

    #[test]
    fn matching_exe_is_setup_and_others_are_portable() {
        // 这些路径都不存在于磁盘上，走归一化字符串比较分支。
        let dir = Path::new(r"C:\Program Files\adbtools-rust");
        let installed = dir.join(r"bin\adbtools-rust.exe");
        assert_eq!(
            classify(Some(&installed), Some(dir)),
            Edition::Setup,
            "安装目录下的 bin\\adbtools-rust.exe 应判为 setup 安装版"
        );

        // 大小写、正反斜杠、尾部反斜杠和 \\?\ 前缀都不影响判断
        let odd = Path::new(r"\\?\c:/program files/ADBTOOLS-RUST/bin/adbtools-rust.exe");
        assert_eq!(
            classify(Some(odd), Some(Path::new(r"c:\program files\adbtools-rust\"))),
            Edition::Setup
        );

        // 同机另有一份安装版，但跑的是别处解压的便携版：仍判便携版
        let portable = Path::new(r"D:\green\adbtools-rust\adbtools-rust.exe");
        assert_eq!(classify(Some(portable), Some(dir)), Edition::Portable);

        // 读到安装目录但 exe 被挪到别处
        let moved = Path::new(r"D:\other\bin\adbtools-rust.exe");
        assert_eq!(classify(Some(moved), Some(dir)), Edition::Portable);

        // 注册表读不到安装目录：按便携版
        assert_eq!(classify(Some(portable), None), Edition::Portable);
        assert_eq!(classify(None, Some(dir)), Edition::Portable);
    }

    #[test]
    fn canonicalized_existing_files_match_too() {
        // 用临时目录造一份「安装目录/bin/adbtools-rust.exe」，覆盖 canonicalize 分支。
        let root = std::env::temp_dir().join(format!(
            "adbtools-edition-test-{}",
            std::process::id()
        ));
        let install = root.join("inst");
        let bin = install.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let exe = bin.join("adbtools-rust.exe");
        std::fs::write(&exe, b"").unwrap();

        assert_eq!(classify(Some(&exe), Some(&install)), Edition::Setup);
        // 同机另有一份不在安装目录里的 exe：仍按便携版算。
        let green = root.join("green");
        std::fs::create_dir_all(&green).unwrap();
        let portable = green.join("adbtools-rust.exe");
        std::fs::write(&portable, b"").unwrap();
        assert_eq!(
            classify(Some(&portable), Some(&install)),
            Edition::Portable
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn auto_install_needs_setup_enabled_asset_and_no_retry() {
        assert!(should_auto_install(Edition::Setup, true, true, false));
        assert!(!should_auto_install(Edition::Portable, true, true, false));
        assert!(!should_auto_install(Edition::Setup, false, true, false));
        assert!(!should_auto_install(Edition::Setup, true, false, false));
        assert!(!should_auto_install(Edition::Setup, true, true, true));
    }

    #[test]
    fn labels_are_the_about_text() {
        assert_eq!(Edition::Setup.label(), "setup 安装版");
        assert_eq!(Edition::Portable.label(), "便携版");
    }
}

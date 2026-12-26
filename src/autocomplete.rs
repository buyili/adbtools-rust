//! shell 命令自动补全。
//!
//! 数据来自 aShellYou 的 `ashell_autocomplete_data.json`（202 条常用 shell 命令、20 条
//! adb 子命令、59 个 Android 权限），逻辑对齐 Flutter 版的 `ashell_autocomplete.dart`：
//! 先判断当前光标所在的位置该补什么（命令 / 包名 / 权限 / adb 子命令），再按前缀过滤。
//!
//! 只依赖标准库：数据集在编译期用 `include_str!` 打进来，JSON 由本文件里的最小解析器读取。

use std::sync::OnceLock;

const RAW: &str = include_str!("../assets/ashell_autocomplete_data.json");

/// 一条带说明的 shell 命令。
pub struct Command {
    pub text: String,
    pub desc: String,
}

struct Data {
    commands: Vec<Command>,
    adb_commands: Vec<String>,
    permissions: Vec<String>,
}

fn data() -> &'static Data {
    static DATA: OnceLock<Data> = OnceLock::new();
    DATA.get_or_init(|| {
        let json = parse(RAW);
        let mut data = Data {
            commands: Vec::new(),
            adb_commands: Vec::new(),
            permissions: Vec::new(),
        };
        if let Some(list) = json.get("commands").and_then(Value::as_array) {
            for item in list {
                let Some(text) = item.get("command").and_then(Value::as_str) else {
                    continue;
                };
                // 数据集里存的是 `pm list packages` 这种裸命令，不带 `shell ` 前缀。
                data.commands.push(Command {
                    text: text.to_string(),
                    desc: item
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                });
            }
        }
        for key in ["adbCommands", "adbPermissions"] {
            let list: Vec<String> = json
                .get(key)
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            if key == "adbCommands" {
                data.adb_commands = list;
            } else {
                data.permissions = list;
            }
        }
        data
    })
}

/// 当前输入位置该补什么。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// shell 命令（含说明）
    Command,
    /// 已安装应用的包名
    Package,
    /// `android.permission.*`
    Permission,
    /// `adb` 子命令
    Adb,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Command => "命令",
            Self::Package => "应用",
            Self::Permission => "权限",
            Self::Adb => "adb",
        }
    }
}

pub struct Suggestion {
    pub text: String,
    pub desc: String,
    pub kind: Kind,
}

/// 输入上下文：把一整行拆成「补什么」和「拿什么当前缀」。
struct Context {
    kind: Kind,
    current_token: String,
    filter: String,
}

const ADB: &str = "adb";
const ANDROID: &str = "android";

/// 移植 `detectSuggestionContext`：以 adb 开头先按 adb 子命令处理，
/// 但 `adb shell …` / `adb exec-out …` 之后回到普通 shell 判定，这样包名和权限补全依然有效。
fn detect(text: &str) -> Context {
    if text.trim().is_empty() {
        return Context {
            kind: Kind::Command,
            current_token: String::new(),
            filter: String::new(),
        };
    }
    adb_context(text).unwrap_or_else(|| shell_context(text))
}

fn shell_context(text: &str) -> Context {
    let current = text.split(' ').next_back().unwrap_or("");
    if current.is_empty() || text.ends_with(' ') {
        return Context {
            kind: Kind::Command,
            current_token: String::new(),
            filter: text.trim().to_string(),
        };
    }
    if !current.contains('.') {
        return Context {
            kind: Kind::Command,
            current_token: current.to_string(),
            filter: text.trim().to_string(),
        };
    }
    let first = current.split('.').next().unwrap_or("");
    Context {
        kind: if first.eq_ignore_ascii_case(ANDROID) {
            Kind::Permission
        } else {
            Kind::Package
        },
        current_token: current.to_string(),
        filter: current.to_string(),
    }
}

fn adb_context(text: &str) -> Option<Context> {
    let trimmed = text.trim_start();
    let tokens: Vec<&str> = trimmed.split(' ').collect();
    if tokens.first() != Some(&ADB) {
        return None;
    }
    if matches!(tokens.get(1), Some(&"shell") | Some(&"exec-out")) {
        let marker = format!("{} ", tokens[1]);
        if let Some(pos) = trimmed.find(&marker) {
            let remainder = &trimmed[pos + marker.len()..];
            if !remainder.is_empty() {
                return Some(detect(remainder));
            }
        }
    }
    Some(Context {
        kind: Kind::Adb,
        current_token: tokens.last().copied().unwrap_or("").to_string(),
        filter: trimmed.trim_end().to_string(),
    })
}

/// 统一入口：给当前输入列出候选，`packages` 传设备上已安装的包名。
pub fn suggest(text: &str, packages: &[String]) -> Vec<Suggestion> {
    let context = detect(text);
    let needle = context.filter.to_lowercase();
    // 空输入、只输了个空格时不给命令建议，避免一上手就糊一屏。
    if context.kind == Kind::Command && context.filter.trim().is_empty() {
        return Vec::new();
    }

    let mut out = match context.kind {
        Kind::Command => filter(
            data()
                .commands
                .iter()
                .map(|c| (c.text.as_str(), c.desc.as_str())),
            &needle,
            Kind::Command,
            Match::Contains,
        ),
        Kind::Adb => filter(
            data().adb_commands.iter().map(|c| (c.as_str(), "")),
            &needle,
            Kind::Adb,
            Match::StartsWith,
        )
        .into_iter()
        .filter(|item| item.text.to_lowercase() != needle)
        .collect(),
        Kind::Package => filter(
            packages.iter().map(|p| (p.as_str(), "")),
            &context.current_token.to_lowercase(),
            Kind::Package,
            Match::StartsWith,
        ),
        Kind::Permission => filter(
            data().permissions.iter().map(|p| (p.as_str(), "")),
            &context.current_token.to_lowercase(),
            Kind::Permission,
            Match::StartsWith,
        ),
    };
    out.truncate(match context.kind {
        Kind::Command | Kind::Adb => 40,
        _ => 50,
    });
    out
}

enum Match {
    Contains,
    StartsWith,
}

/// 命令用 contains（敲 `list` 也能找到 `pm list packages`），其余用 startsWith；
/// 前缀命中的排前面，其余保持数据集原顺序。
fn filter<'a>(
    items: impl Iterator<Item = (&'a str, &'a str)>,
    needle: &str,
    kind: Kind,
    mode: Match,
) -> Vec<Suggestion> {
    let mut exact = Vec::new();
    let mut loose = Vec::new();
    for (text, desc) in items {
        let lower = text.to_lowercase();
        let hit = match mode {
            Match::Contains => lower.contains(needle),
            Match::StartsWith => lower.starts_with(needle),
        };
        if !hit {
            continue;
        }
        let item = Suggestion {
            text: text.to_string(),
            desc: desc.to_string(),
            kind,
        };
        if lower.starts_with(needle) {
            exact.push(item);
        } else {
            loose.push(item);
        }
    }
    exact.extend(loose);
    exact
}

/// `adb shell …` / `adb exec-out …` 里补全时保留这段前缀。
fn adb_shell_prefix(text: &str) -> &str {
    for marker in ["adb shell ", "adb exec-out "] {
        if let Some(pos) = text.to_lowercase().find(marker) {
            return &text[..pos + marker.len()];
        }
    }
    ""
}

/// 接受一条候选后应该写回输入框的内容。
pub fn apply(text: &str, suggestion: &Suggestion) -> String {
    match suggestion.kind {
        // 命令本身就是一整行，直接替换（在 adb shell 里则保留前缀）。
        Kind::Command => format!("{}{}", adb_shell_prefix(text), suggestion.text),
        Kind::Adb => suggestion.text.clone(),
        // 包名/权限只替换光标所在的那个词（这里按「光标在末尾」处理）。
        Kind::Package | Kind::Permission => {
            let head = text.trim_end();
            let cut = head.rfind(' ').map_or(0, |i| i + 1);
            format!("{}{}", &head[..cut], suggestion.text)
        }
    }
}

// ---------------------------------------------------------------------------
// 最小 JSON 解析（只覆盖数据集用到的字符串 / 数组 / 对象）
// ---------------------------------------------------------------------------

enum Value {
    Str(String),
    Array(Vec<Value>),
    Object(Vec<(String, Value)>),
}

impl Value {
    fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(text) => Some(text),
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&[Value]> {
        match self {
            Self::Array(items) => Some(items),
            _ => None,
        }
    }

    fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Self::Object(entries) => entries
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value),
            _ => None,
        }
    }
}

fn parse(raw: &str) -> Value {
    let bytes: Vec<char> = raw.chars().collect();
    let mut at = 0;
    let value = read_value(&bytes, &mut at);
    value.unwrap_or(Value::Object(Vec::new()))
}

fn skip_space(bytes: &[char], at: &mut usize) {
    while *at < bytes.len() && bytes[*at].is_whitespace() {
        *at += 1;
    }
}

fn read_value(bytes: &[char], at: &mut usize) -> Option<Value> {
    skip_space(bytes, at);
    match bytes.get(*at)? {
        '"' => read_string(bytes, at).map(Value::Str),
        '[' => {
            *at += 1;
            let mut items = Vec::new();
            loop {
                skip_space(bytes, at);
                match bytes.get(*at)? {
                    ']' => {
                        *at += 1;
                        return Some(Value::Array(items));
                    }
                    ',' => *at += 1,
                    _ => items.push(read_value(bytes, at)?),
                }
            }
        }
        '{' => {
            *at += 1;
            let mut entries = Vec::new();
            loop {
                skip_space(bytes, at);
                match bytes.get(*at)? {
                    '}' => {
                        *at += 1;
                        return Some(Value::Object(entries));
                    }
                    ',' => *at += 1,
                    '"' => {
                        let key = read_string(bytes, at)?;
                        skip_space(bytes, at);
                        if bytes.get(*at) == Some(&':') {
                            *at += 1;
                        }
                        let value = read_value(bytes, at)?;
                        entries.push((key, value));
                    }
                    _ => return None,
                }
            }
        }
        // 数字、true/false/null 一律跳过，数据集里用不到。
        _ => {
            while *at < bytes.len() && !matches!(bytes[*at], ',' | ']' | '}') {
                *at += 1;
            }
            Some(Value::Object(Vec::new()))
        }
    }
}

fn read_string(bytes: &[char], at: &mut usize) -> Option<String> {
    if bytes.get(*at) != Some(&'"') {
        return None;
    }
    *at += 1;
    let mut out = String::new();
    while let Some(&c) = bytes.get(*at) {
        *at += 1;
        match c {
            '"' => return Some(out),
            '\\' => {
                let esc = *bytes.get(*at)?;
                *at += 1;
                match esc {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'r' => out.push('\r'),
                    'b' => out.push('\u{8}'),
                    'f' => out.push('\u{c}'),
                    'u' => {
                        let hex: String = bytes.get(*at..*at + 4)?.iter().collect();
                        *at += 4;
                        if let Ok(code) = u32::from_str_radix(&hex, 16) {
                            if let Some(ch) = char::from_u32(code) {
                                out.push(ch);
                            }
                        }
                    }
                    other => out.push(other),
                }
            }
            other => out.push(other),
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pick<'a>(list: &'a [Suggestion], text: &str) -> &'a Suggestion {
        list.iter()
            .find(|item| item.text == text)
            .unwrap_or_else(|| panic!("没找到候选 {text}"))
    }

    #[test]
    fn reads_the_whole_dataset() {
        let data = data();
        assert!(
            data.commands.len() > 180,
            "commands = {}",
            data.commands.len()
        );
        assert!(
            data.adb_commands.len() > 10,
            "adb = {}",
            data.adb_commands.len()
        );
        assert!(
            data.permissions.len() > 40,
            "perms = {}",
            data.permissions.len()
        );
        let pm = data
            .commands
            .iter()
            .find(|c| c.text == "pm list packages")
            .expect("缺少 pm list packages");
        assert!(!pm.desc.is_empty(), "说明没解析出来");
    }

    #[test]
    fn detects_what_to_complete() {
        assert_eq!(detect("pm list").kind, Kind::Command);
        assert_eq!(detect("adb devices").kind, Kind::Adb);
        assert_eq!(detect("adb shell pm list").kind, Kind::Command);
        assert_eq!(detect("pm enable com.tencent.mm").kind, Kind::Package);
        // 带 IP 的 adb 行不能被点号拐成包名
        assert_eq!(detect("adb connect 192.168.1.5").kind, Kind::Adb);
        assert_eq!(
            detect("pm grant com.x android.permission.CAMERA").kind,
            Kind::Permission
        );
    }

    #[test]
    fn suggests_and_fills_in() {
        let list = suggest("pm list", &[]);
        let packages = pick(&list, "pm list packages");
        assert_eq!(apply("pm list", packages), "pm list packages");
        // adb shell 里的补全要保留前缀
        assert_eq!(
            apply("adb shell pm list", packages),
            "adb shell pm list packages"
        );

        // 包名只替换最后一个词
        let apps = vec![
            "com.tencent.mm".to_string(),
            "com.android.settings".to_string(),
        ];
        let list = suggest("pm enable com.ten", &apps);
        let app = pick(&list, "com.tencent.mm");
        assert_eq!(apply("pm enable com.ten", app), "pm enable com.tencent.mm");

        // adb 子命令不给自己
        let list = suggest("adb devices", &[]);
        assert!(list.iter().all(|item| item.text != "adb devices"));
    }

    #[test]
    fn empty_input_has_no_suggestions() {
        assert!(suggest("", &[]).is_empty());
        assert!(suggest("   ", &[]).is_empty());
    }
}

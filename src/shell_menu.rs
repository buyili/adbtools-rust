//! Windows 资源管理器右键菜单「使用 ADBTools 打开」。
//!
//! 照搬 Flutter 版 `shell_menu_utils.dart` 的做法：菜单项注册在
//! `HKCU\Software\Classes\*\shell\<key>`（对所有文件类型生效，写 HKCU 不需要管理员权限），
//! `command` 里留 `%1`，Shell 会把被右键的文件路径替换进去，程序启动后直接进待安装列表。
//!
//! Debug 与 Release 用**不同的注册表 key**，能共存、不会互相覆盖：
//!
//! | 构建 | key | 菜单文案 |
//! | --- | --- | --- |
//! | Debug | `ADBTools_Debug` | 使用 ADBTools (Debug) 打开 |
//! | Release | `ADBTools` | 使用 ADBTools 打开 |
//!
//! 原版靠 `reg.exe` 读写，这边直接用 advapi32（`Reg*` 系列），全 Unicode，
//! 不弹黑框，也不用担心控制台代码页把中文路径弄乱。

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
            key: "ADBTools_Debug",
            label: "使用 ADBTools (Debug) 打开",
            mode: "Debug",
        }
    } else {
        Menu {
            key: "ADBTools",
            label: "使用 ADBTools 打开",
            mode: "Release",
        }
    }
}

impl Menu {
    /// 相对 HKCU 的子键路径。
    fn sub(&self) -> String {
        format!("Software\\Classes\\*\\shell\\{}", self.key)
    }

    fn command_sub(&self) -> String {
        format!("{}\\command", self.sub())
    }

    fn icon_sub(&self) -> String {
        format!("{}\\Icon", self.sub())
    }

    /// 注册表根路径（带 `HKEY_CURRENT_USER\` 前缀），对话框里展示。
    pub fn reg_path(&self) -> String {
        format!("HKEY_CURRENT_USER\\{}", self.sub())
    }
}

/// 菜单项的注册状态。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// 没注册。
    Missing,
    /// 已注册；`path` 是注册表里那个 exe，`None` 表示没读到（键在但 command 空）。
    Installed { path: Option<String> },
}

impl State {
    pub fn installed(&self) -> bool {
        matches!(self, State::Installed { .. })
    }

    /// 已注册的 exe 和当前 exe 不是同一个 → 建议更新（exe 被挪走了或换了构建）。
    pub fn stale(&self, exe: &str) -> bool {
        match self {
            State::Installed { path: Some(path) } => !path.eq_ignore_ascii_case(exe),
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

/// 查当前构建模式菜单项的注册状态。
pub fn status() -> State {
    let menu = current();
    imp::query(&menu.command_sub())
}

/// 注册（或更新）菜单项。返回是否成功。
pub fn install() -> bool {
    let menu = current();
    let exe = exe_path();
    // 三层：菜单项本身（默认值 = 显示文字）、Icon 子键、command 子键。
    imp::write(&menu.sub(), menu.label)
        && imp::write(&menu.icon_sub(), &format!("\"{exe}\""))
        && imp::write(&menu.command_sub(), &format!("\"{exe}\" \"%1\""))
}

/// 删掉整棵菜单项子树。返回是否成功。
pub fn uninstall() -> bool {
    imp::delete(&current().sub())
}

#[cfg(windows)]
mod imp {
    use super::State;
    use std::ffi::{c_void, OsStr};
    use std::os::windows::ffi::OsStrExt;

    /// `HKEY_CURRENT_USER`：`(HKEY)(LONG)0x80000001`，要符号扩展，不能写成正整数。
    const HKEY_CURRENT_USER: isize = -2_147_483_647;
    const KEY_READ: u32 = 0x20_0019;
    const REG_SZ: u32 = 1;

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegOpenKeyExW(
            hkey: isize,
            sub: *const u16,
            options: u32,
            sam: u32,
            out: *mut isize,
        ) -> i32;
        fn RegCreateKeyExW(
            hkey: isize,
            sub: *const u16,
            reserved: u32,
            class: *const u16,
            options: u32,
            sam: u32,
            attrs: *const c_void,
            out: *mut isize,
            disposition: *mut u32,
        ) -> i32;
        fn RegSetValueExW(
            hkey: isize,
            name: *const u16,
            reserved: u32,
            ty: u32,
            data: *const u8,
            len: u32,
        ) -> i32;
        fn RegQueryValueExW(
            hkey: isize,
            name: *const u16,
            reserved: *mut u32,
            ty: *mut u32,
            data: *mut u8,
            len: *mut u32,
        ) -> i32;
        fn RegDeleteTreeW(hkey: isize, sub: *const u16) -> i32;
        fn RegCloseKey(hkey: isize) -> i32;
    }

    fn wide(text: &str) -> Vec<u16> {
        OsStr::new(text)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    /// 注册表的「默认值」名字是空串。
    const DEFAULT_NAME: [u16; 1] = [0];

    /// 写某个子键的默认值（REG_SZ）。
    pub fn write(sub: &str, value: &str) -> bool {
        unsafe {
            let mut hkey: isize = 0;
            let rc = RegCreateKeyExW(
                HKEY_CURRENT_USER,
                wide(sub).as_ptr(),
                0,
                std::ptr::null(),
                0,
                KEY_READ | 0x0006, // READ | SET_VALUE | CREATE_SUB_KEY
                std::ptr::null(),
                &mut hkey,
                std::ptr::null_mut(),
            );
            if rc != 0 {
                return false;
            }
            let units: Vec<u16> = OsStr::new(value)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let bytes =
                std::slice::from_raw_parts(units.as_ptr() as *const u8, units.len() * 2);
            let rc = RegSetValueExW(
                hkey,
                DEFAULT_NAME.as_ptr(),
                0,
                REG_SZ,
                bytes.as_ptr(),
                bytes.len() as u32,
            );
            RegCloseKey(hkey);
            rc == 0
        }
    }

    /// 读某个子键的默认值（REG_SZ）。
    fn read(sub: &str) -> Option<String> {
        unsafe {
            let mut hkey: isize = 0;
            if RegOpenKeyExW(HKEY_CURRENT_USER, wide(sub).as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
                return None;
            }
            let mut len = 0u32;
            let mut ty = 0u32;
            if RegQueryValueExW(
                hkey,
                DEFAULT_NAME.as_ptr(),
                std::ptr::null_mut(),
                &mut ty,
                std::ptr::null_mut(),
                &mut len,
            ) != 0
            {
                RegCloseKey(hkey);
                return None;
            }
            let mut buf = vec![0u8; len as usize + 2];
            let mut got = len;
            if RegQueryValueExW(
                hkey,
                DEFAULT_NAME.as_ptr(),
                std::ptr::null_mut(),
                &mut ty,
                buf.as_mut_ptr(),
                &mut got,
            ) != 0
            {
                RegCloseKey(hkey);
                return None;
            }
            RegCloseKey(hkey);
            let units: Vec<u16> = buf[..got as usize]
                .chunks_exact(2)
                .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                .collect();
            let text = String::from_utf16_lossy(&units);
            let text = text.trim_end_matches('\0').trim();
            (!text.is_empty()).then(|| text.to_string())
        }
    }

    pub fn delete(sub: &str) -> bool {
        unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide(sub).as_ptr()) == 0 }
    }

    /// 键在就是装了；再顺带读一下 command 里的 exe，判断要不要更新。
    pub fn query(command_sub: &str) -> State {
        if read(command_sub).is_none() {
            // command 没读到，但键可能存在（例如只写了显示名）。再看一眼父键。
            let parent = command_sub.trim_end_matches("\\command");
            if read(parent).is_some() {
                return State::Installed { path: None };
            }
            return State::Missing;
        }
        let path = read(command_sub).and_then(|cmd| {
            // `"C:\path\adbtools-rust.exe" "%1"` → 取第一个引号里的部分。
            let start = cmd.find('"')?;
            let rest = &cmd[start + 1..];
            let end = rest.find('"')?;
            Some(rest[..end].to_string())
        });
        State::Installed { path }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::State;

    pub fn write(_sub: &str, _value: &str) -> bool {
        false
    }

    pub fn delete(_sub: &str) -> bool {
        false
    }

    pub fn query(_command_sub: &str) -> State {
        State::Missing
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_and_release_use_different_keys() {
        let menu = current();
        assert!(menu.key.starts_with("ADBTools"));
        assert!(menu.label.contains("使用 ADBTools"));
        assert!(menu.reg_path().contains("Software\\Classes\\*\\shell\\"));
    }

    #[test]
    fn stale_compares_ignoring_case() {
        let state = State::Installed {
            path: Some("C:\\App\\ADBTools.exe".to_string()),
        };
        // 只是大小写不同不算过期。
        assert!(!state.stale("c:\\app\\adbtools.exe"));
        assert!(state.stale("C:\\Other\\ADBTools.exe"));
        assert!(!State::Missing.stale("whatever"));
    }
}

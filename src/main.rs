//! ADB Tools：用 Rust + CPUI 重写的 adb / scrcpy 桌面工具。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod adb;
mod app;
mod autocomplete;
mod edition;
mod instance;
mod model;
mod qr;
mod scrcpy;
mod shell_menu;
mod store;
mod tray;
mod update;

use std::path::PathBuf;

use cpui::{Appearance, Bitmap, Options};

/// 窗口图标：橙色齿轮（Rust 味儿）+ 镂空的 Android 机器人头，透明底 512×512。
/// Debug 构建用紫色变体，两个版本同时开着时窗口左上角一眼可分；Release 仍是橙色。
/// 图源和转换脚本见 `assets/`、`scripts/make-icon.ps1`。
fn app_icon() -> Option<Bitmap> {
    #[cfg(debug_assertions)]
    let bytes = include_bytes!("../assets/icon-debug.png");
    #[cfg(not(debug_assertions))]
    let bytes = include_bytes!("../assets/icon.png");
    Bitmap::from_png(bytes).ok()
}

/// 原生标题栏不归 cpui 管，深色主题下单独告诉 DWM，否则深色界面配亮色标题栏。
#[cfg(windows)]
mod titlebar {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::OnceLock;

    static DARK: AtomicBool = AtomicBool::new(false);

    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmSetWindowAttribute(hwnd: isize, attr: u32, value: *const i32, size: u32) -> i32;
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn FindWindowW(class: *const u16, title: *const u16) -> isize;
        fn GetWindowThreadProcessId(hwnd: isize, pid: *mut u32) -> u32;
        fn ShowWindow(hwnd: isize, cmd: i32) -> i32;
        fn SetForegroundWindow(hwnd: isize) -> i32;
    }

    /// 找本进程的窗口（标题见 `app::window_title`），等它建好再设置。
    fn find_window() -> Option<isize> {
        let mut title = crate::app::window_title()
            .encode_utf16()
            .collect::<Vec<u16>>();
        title.push(0);
        let mut waited = 0;
        while waited < 5000 {
            let hwnd = unsafe { FindWindowW(std::ptr::null(), title.as_ptr()) };
            if hwnd != 0 {
                let mut pid = 0u32;
                unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
                if pid == std::process::id() {
                    return Some(hwnd);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
            waited += 100;
        }
        None
    }

    fn apply(hwnd: isize, dark: bool) {
        let value: i32 = dark as i32;
        // 20 = DWMWA_USE_IMMERSIVE_DARK_MODE（1809 之前是 19）
        for attr in [20u32, 19] {
            let hr = unsafe {
                DwmSetWindowAttribute(hwnd, attr, &value, std::mem::size_of::<i32>() as u32)
            };
            if hr == 0 {
                break;
            }
        }
    }

    pub fn sync(dark: bool) {
        let previous = DARK.swap(dark, Ordering::Relaxed);
        // 每帧都会调，只在状态变化时真正干活。
        if previous == dark && HWND.get().is_some() {
            return;
        }
        if let Some(hwnd) = HWND.get() {
            apply(*hwnd, dark);
        }
    }

    static HWND: OnceLock<isize> = OnceLock::new();

    /// 启动时起一个线程，等窗口出现后补上标题栏主题。
    pub fn start() {
        std::thread::spawn(|| {
            if let Some(hwnd) = find_window() {
                let _ = HWND.set(hwnd);
                apply(hwnd, DARK.load(Ordering::Relaxed));
            }
        });
    }

    /// 把窗口从最小化/后台拉回前台。从右键菜单又打开一个文件时用。
    pub fn bring_to_front() {
        std::thread::spawn(|| {
            let mut title = crate::app::window_title()
                .encode_utf16()
                .collect::<Vec<u16>>();
            title.push(0);
            let hwnd = unsafe { FindWindowW(std::ptr::null(), title.as_ptr()) };
            if hwnd != 0 {
                // SW_RESTORE = 9
                unsafe {
                    ShowWindow(hwnd, 9);
                    SetForegroundWindow(hwnd);
                }
            }
        });
    }
}

#[cfg(not(windows))]
mod titlebar {
    pub fn sync(_dark: bool) {}
    pub fn start() {}
    pub fn bring_to_front() {}
}

fn main() -> Result<(), cpui::Error> {
    // 启动参数里的文件：正常双击没有，从资源管理器右键菜单「使用 ADBTools 打开」带一个。
    let args: Vec<PathBuf> = std::env::args_os()
        .skip(1)
        .map(PathBuf::from)
        .filter(|path| path.is_file())
        .collect();

    // 已经有一个窗口在跑就把文件转过去，本进程直接退出（和 Flutter 版一样的单实例）。
    let Some((initial_files, incoming)) = instance::claim(args) else {
        return Ok(());
    };

    // 先读一次配置，让窗口一打开就是用户选的主题。
    let appearance = match store::load().theme {
        model::ThemeMode::System => Appearance::System,
        model::ThemeMode::Light => Appearance::Light,
        model::ThemeMode::Dark => Appearance::Dark,
    };

    let window_title = app::window_title();
    let mut options = Options::new(window_title.as_str())
        .size(1080, 680)
        .min_size(900, 600)
        .centered()
        .appearance(appearance);
    if let Some(icon) = app_icon() {
        options = options.icon(icon);
    }

    titlebar::start();
    let result = cpui::run(options, app::AdbTools::new(initial_files, incoming));
    // 托盘线程不随窗口结束，得让它自己卸图标、退消息循环。
    tray::stop();
    result
}

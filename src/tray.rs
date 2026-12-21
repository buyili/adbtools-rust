//! 托盘图标：cpui 没有托盘 API，这里直接跟 Win32 打交道。
//!
//! 做法和 `main.rs` 的 `titlebar` 模块一样，裸 `#[link]` 声明，不引 `windows` crate：
//! 起一个常驻线程，建一个不可见的消息窗口挂进托盘（`Shell_NotifyIconW`），
//! 用户点托盘就用 channel + `Waker` 叫醒界面线程，界面那边在 `App::update` 里处理。
//!
//! 非 Windows 平台这个模块整体是空实现，调用点不用改动。

/// 托盘上能点出来的一件事件。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// 左键单击 / 双击：把主窗口叫回来。
    Open,
    /// 右键菜单选了「退出」。
    Quit,
}

pub use imp::{notify, start, stop};

#[cfg(windows)]
mod imp {
    use std::ptr;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
    use std::sync::mpsc::Sender;

    use cpui::Waker;

    use super::Event;

    type Hwnd = isize;
    type Hinstance = isize;
    type Hicon = isize;
    type Hmenu = isize;
    type Lresult = isize;
    type Wparam = usize;
    type Lparam = isize;

    const WM_DESTROY: u32 = 0x0002;
    const WM_CLOSE: u32 = 0x0010;
    const WM_NULL: u32 = 0x0000;
    const WM_COMMAND: u32 = 0x0111;
    const WM_APP: u32 = 0x8000;
    /// 托盘回调消息：lParam 低字是鼠标消息。
    const WM_TRAY: u32 = WM_APP + 1;
    const WM_LBUTTONUP: u32 = 0x0202;
    const WM_LBUTTONDBLCLK: u32 = 0x0203;
    const WM_RBUTTONUP: u32 = 0x0205;

    const NIM_ADD: u32 = 0;
    const NIM_DELETE: u32 = 2;
    const NIF_MESSAGE: u32 = 0x1;
    const NIF_ICON: u32 = 0x2;
    const NIF_TIP: u32 = 0x4;

    const MF_STRING: u32 = 0x0;
    const TPM_RIGHTBUTTON: u32 = 0x0002;
    const TPM_NONOTIFY: u32 = 0x0080;
    const TPM_RETURNCMD: u32 = 0x0100;

    #[repr(C)]
    #[derive(Default)]
    struct WndClassEx {
        cb_size: u32,
        style: u32,
        wnd_proc: Option<unsafe extern "system" fn(Hwnd, u32, Wparam, Lparam) -> Lresult>,
        cls_extra: i32,
        wnd_extra: i32,
        h_instance: Hinstance,
        h_icon: Hicon,
        h_cursor: isize,
        hbr_background: isize,
        menu_name: *const u16,
        class_name: *const u16,
        icon_small: Hicon,
    }

    #[repr(C)]
    #[derive(Default)]
    struct Guid {
        data: [u8; 16],
    }

    /// `NOTIFYICONDATAW`。x64 下 sizeof == 976，`cb_size` 直接取它。
    ///
    /// 数组字段超过 32 个元素，`derive(Default)` 盖不住，手写一个全 0 —— 对 Windows
    /// 来说"全 0"正好就是"这些字段没设"。
    #[repr(C)]
    struct NotifyIconData {
        cb_size: u32,
        hwnd: Hwnd,
        uid: u32,
        u_flags: u32,
        u_callback_message: u32,
        h_icon: Hicon,
        sz_tip: [u16; 128],
        dw_state: u32,
        dw_state_mask: u32,
        sz_info: [u16; 256],
        u_timeout_or_version: u32,
        sz_info_title: [u16; 64],
        dw_info_flags: u32,
        guid_item: Guid,
        h_balloon_icon: Hicon,
    }

    impl Default for NotifyIconData {
        fn default() -> Self {
            // 纯 POD，全 0 合法。
            unsafe { std::mem::zeroed() }
        }
    }

    #[repr(C)]
    #[derive(Default)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn Shell_NotifyIconW(message: u32, data: *const NotifyIconData) -> i32;
        fn ExtractIconExW(
            file: *const u16,
            index: i32,
            large: *mut Hicon,
            small: *mut Hicon,
            icons: u32,
        ) -> u32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(name: *const u16) -> Hinstance;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn RegisterClassExW(class: *const WndClassEx) -> u16;
        fn CreateWindowExW(
            ex_style: u32,
            class_name: *const u16,
            window_name: *const u16,
            style: u32,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            parent: Hwnd,
            menu: Hmenu,
            instance: Hinstance,
            param: *mut core::ffi::c_void,
        ) -> Hwnd;
        fn DefWindowProcW(hwnd: Hwnd, msg: u32, wparam: Wparam, lparam: Lparam) -> Lresult;
        fn DestroyWindow(hwnd: Hwnd) -> i32;
        fn DestroyIcon(icon: Hicon) -> i32;
        fn GetMessageW(msg: *mut core::ffi::c_void, hwnd: Hwnd, min: u32, max: u32) -> i32;
        fn TranslateMessage(msg: *const core::ffi::c_void) -> i32;
        fn DispatchMessageW(msg: *const core::ffi::c_void) -> Lresult;
        fn PostQuitMessage(code: i32);
        fn PostMessageW(hwnd: Hwnd, msg: u32, wparam: Wparam, lparam: Lparam) -> i32;
        fn RegisterWindowMessageW(name: *const u16) -> u32;
        fn CreatePopupMenu() -> Hmenu;
        fn AppendMenuW(menu: Hmenu, flags: u32, id: usize, text: *const u16) -> i32;
        fn SetMenuDefaultItem(menu: Hmenu, item: u32, by_position: u32) -> i32;
        fn TrackPopupMenu(
            menu: Hmenu,
            flags: u32,
            x: i32,
            y: i32,
            reserved: i32,
            hwnd: Hwnd,
            rect: *const core::ffi::c_void,
        ) -> i32;
        fn DestroyMenu(menu: Hmenu) -> i32;
        fn GetCursorPos(point: *mut Point) -> i32;
        fn SetForegroundWindow(hwnd: Hwnd) -> i32;
    }

    /// UTF-16 + 结尾的 0。只在调 API 的那一刻需要活着，用局部缓冲就够。
    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// 事件出口。窗口过程跑在托盘线程里，只能走静态。
    static SENDER: OnceLock<Sender<Event>> = OnceLock::new();
    static WAKER: OnceLock<Waker> = OnceLock::new();
    /// 托盘窗口句柄，`stop()` 用它投递 WM_CLOSE。
    static WINDOW: AtomicIsize = AtomicIsize::new(0);
    /// 「资源管理器重启了」这条消息的编号，运行时才知道。
    static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
    /// 当前托盘图标，退出时 `DestroyIcon`。
    static ICON: AtomicIsize = AtomicIsize::new(0);

    /// 起托盘线程。`sender` / `waker` 交给窗口过程，用来叫醒界面。
    pub fn start(sender: Sender<Event>, waker: Option<Waker>) {
        let _ = SENDER.set(sender);
        if let Some(waker) = waker {
            let _ = WAKER.set(waker);
        }
        std::thread::spawn(run);
    }

    /// 收工：让托盘线程自己卸图标、退消息循环。`cpui::run` 返回后调。
    pub fn stop() {
        let hwnd = WINDOW.swap(0, Ordering::SeqCst);
        if hwnd != 0 {
            unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
        }
    }

    /// 从别的线程补一条事件（比如单实例收到新文件，要把窗口叫回来）。
    /// 托盘还没起来时什么都不做，调用点自己兜底。
    pub fn notify(event: Event) -> bool {
        if SENDER.get().is_none() {
            return false;
        }
        send(event);
        true
    }

    fn run() {
        let class = wide("AdbToolsTray");
        let title = wide("ADB Tools");
        unsafe {
            let instance = GetModuleHandleW(ptr::null());
            let wnd_class = WndClassEx {
                cb_size: std::mem::size_of::<WndClassEx>() as u32,
                wnd_proc: Some(wnd_proc),
                h_instance: instance,
                class_name: class.as_ptr(),
                ..WndClassEx::default()
            };
            // 重复注册（理论上不会发生）不算错，照旧往下建窗口。
            RegisterClassExW(&wnd_class);

            let hwnd = CreateWindowExW(
                0,
                class.as_ptr(),
                title.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                instance,
                ptr::null_mut(),
            );
            if hwnd == 0 {
                return;
            }
            WINDOW.store(hwnd, Ordering::SeqCst);

            let created = wide("TaskbarCreated");
            TASKBAR_CREATED.store(RegisterWindowMessageW(created.as_ptr()), Ordering::SeqCst);
            add_icon(hwnd);

            // 标准消息泵。MSG 在 x64 上是 48 字节，这块缓冲对齐够、只多不少。
            let mut msg = [0usize; 12];
            let msg_ptr = msg.as_mut_ptr() as *mut core::ffi::c_void;
            while GetMessageW(msg_ptr, 0, 0, 0) > 0 {
                TranslateMessage(msg_ptr);
                DispatchMessageW(msg_ptr);
            }
        }
    }

    unsafe fn add_icon(hwnd: Hwnd) {
        let mut icon = ICON.load(Ordering::SeqCst);
        if icon == 0 {
            icon = unsafe { load_icon() };
            ICON.store(icon, Ordering::SeqCst);
        }
        let mut data = NotifyIconData {
            cb_size: std::mem::size_of::<NotifyIconData>() as u32,
            hwnd,
            uid: 1,
            u_flags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            u_callback_message: WM_TRAY,
            h_icon: icon,
            ..NotifyIconData::default()
        };
        // 悬停提示带上 Debug 后缀，和窗口标题一致，两个版本同时挂着时能分清。
        let tip = wide(&crate::app::window_title());
        let len = tip.len().min(data.sz_tip.len());
        data.sz_tip[..len].copy_from_slice(&tip[..len]);
        unsafe { Shell_NotifyIconW(NIM_ADD, &data) };
    }

    unsafe fn remove_icon(hwnd: Hwnd) {
        let data = NotifyIconData {
            cb_size: std::mem::size_of::<NotifyIconData>() as u32,
            hwnd,
            uid: 1,
            ..NotifyIconData::default()
        };
        unsafe { Shell_NotifyIconW(NIM_DELETE, &data) };
    }

    /// 从自己的 exe 里抠出 `build.rs` 嵌进去的那枚图标。
    unsafe fn load_icon() -> Hicon {
        let Ok(exe) = std::env::current_exe() else {
            return 0;
        };
        let path = wide(&exe.to_string_lossy());
        let mut large: Hicon = 0;
        let mut small: Hicon = 0;
        let count = unsafe { ExtractIconExW(path.as_ptr(), 0, &mut large, &mut small, 1) };
        if count > 0 {
            if small != 0 {
                unsafe { DestroyIcon(small) };
            }
            if large != 0 {
                return large;
            }
        }
        0
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: Hwnd,
        msg: u32,
        wparam: Wparam,
        lparam: Lparam,
    ) -> Lresult {
        let taskbar_created = TASKBAR_CREATED.load(Ordering::SeqCst);
        if taskbar_created != 0 && msg == taskbar_created {
            // 资源管理器重启会把托盘清空，得重新挂一次。
            unsafe { add_icon(hwnd) };
            return 0;
        }
        match msg {
            WM_TRAY => {
                match (lparam as u32) & 0xFFFF {
                    WM_LBUTTONUP | WM_LBUTTONDBLCLK => send(Event::Open),
                    WM_RBUTTONUP => unsafe { show_menu(hwnd) },
                    _ => {}
                }
                0
            }
            // 菜单走 TPM_RETURNCMD 直接拿返回值，这里兜住非 RETURNCMD 的老路径。
            WM_COMMAND => {
                match wparam & 0xFFFF {
                    1 => send(Event::Open),
                    2 => send(Event::Quit),
                    _ => {}
                }
                0
            }
            WM_CLOSE => {
                unsafe { DestroyWindow(hwnd) };
                0
            }
            WM_DESTROY => {
                unsafe {
                    remove_icon(hwnd);
                    let icon = ICON.swap(0, Ordering::SeqCst);
                    if icon != 0 {
                        DestroyIcon(icon);
                    }
                }
                WINDOW.store(0, Ordering::SeqCst);
                unsafe { PostQuitMessage(0) };
                0
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    unsafe fn show_menu(hwnd: Hwnd) {
        let menu = unsafe { CreatePopupMenu() };
        if menu == 0 {
            return;
        }
        let open = wide("打开主窗口");
        let quit = wide("退出");
        unsafe {
            AppendMenuW(menu, MF_STRING, 1, open.as_ptr());
            AppendMenuW(menu, MF_STRING, 2, quit.as_ptr());
            SetMenuDefaultItem(menu, 1, 0);

            let mut point = Point::default();
            GetCursorPos(&mut point);
            // 不先把窗口提到前台，点菜单外面它不会收起。
            SetForegroundWindow(hwnd);
            let picked = TrackPopupMenu(
                menu,
                TPM_RIGHTBUTTON | TPM_NONOTIFY | TPM_RETURNCMD,
                point.x,
                point.y,
                0,
                hwnd,
                ptr::null(),
            );
            // 官方示例里的固定收尾：菜单关掉后补一条空消息，免得菜单卡住。
            PostMessageW(hwnd, WM_NULL, 0, 0);
            DestroyMenu(menu);
            match picked {
                1 => send(Event::Open),
                2 => send(Event::Quit),
                _ => {}
            }
        }
    }

    /// 把事件交给界面线程：进 channel，再 wake 一次让 `App::update` 跑起来。
    fn send(event: Event) {
        if let Some(sender) = SENDER.get() {
            let _ = sender.send(event);
        }
        if let Some(waker) = WAKER.get() {
            waker.wake();
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use std::sync::mpsc::Sender;

    use cpui::Waker;

    use super::Event;

    pub fn start(_sender: Sender<Event>, _waker: Option<Waker>) {}
    pub fn stop() {}
    pub fn notify(_event: Event) -> bool {
        false
    }
}

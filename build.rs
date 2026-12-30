//! 把 `assets/app.ico` 嵌进 exe 的资源段，资源管理器 / 任务栏才认得这个图标。
//! 窗口左上角的小图标走的是 `Options::icon`，两者用的同一套 SVG → PNG → ICO 产物。
//! Debug 构建嵌入紫色 `app-debug.ico`，Release 嵌入橙色 `app.ico`。

fn main() {
    println!("cargo:rerun-if-changed=assets/app.ico");
    println!("cargo:rerun-if-changed=assets/app-debug.ico");
    println!("cargo:rerun-if-changed=build.rs");

    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        #[cfg(debug_assertions)]
        res.set_icon("assets/app-debug.ico");
        #[cfg(not(debug_assertions))]
        res.set_icon("assets/app.ico");
        res.set("ProductName", "ADB Tools");
        res.set("FileDescription", "ADB Tools");
        if let Err(err) = res.compile() {
            // 缺 windres / rc.exe 时不要让整个构建失败，退化成无图标。
            println!("cargo:warning=图标资源未嵌入：{err}");
        }
    }
}

//! 单实例：第二次启动（比如从右键菜单再打开一个文件）把路径转给已在跑的窗口。
//!
//! 主实例绑 `127.0.0.1:6765/6766`（Debug / Release 各一个端口，两份能同时开），后来的
//! 实例把文件路径逐行写进 socket 就退出。主实例收到后交给界面，排进待安装列表并把窗口
//! 拉到前台。
//!
//! 端口刻意**避开 Flutter 版的 6665/6666**：两个版本可以同时开着，右键菜单里每个版本各有
//! 自己的注册项，如果共用端口，先起来的那个会把文件收走，另一个永远收不到。

use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};

/// Debug 与 Release 分开，互不干扰；整体让开 Flutter 版占的 6665/6666。
pub fn port() -> u16 {
    if cfg!(debug_assertions) {
        6765
    } else {
        6766
    }
}

/// 抢主实例位置。
///
/// - 返回 `Some((files, incoming))`：本进程当主实例，`files` 是启动参数里的文件，
///   `incoming` 会陆续收到别的实例转来的路径。
/// - 返回 `None`：已有实例在跑，路径已经交出去，本进程应当直接退出。
pub fn claim(files: Vec<PathBuf>) -> Option<(Vec<PathBuf>, Receiver<PathBuf>)> {
    let addr = (Ipv4Addr::LOCALHOST, port());
    match TcpListener::bind(addr) {
        Ok(listener) => {
            let (tx, rx) = channel();
            std::thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    for line in BufReader::new(stream).lines().map_while(Result::ok) {
                        let line = line.trim();
                        if line.is_empty() {
                            continue;
                        }
                        if tx.send(PathBuf::from(line)).is_err() {
                            return;
                        }
                    }
                    // 窗口可能藏在托盘里，收到就把人叫回来；托盘还没起来时退回到 FindWindow 那套。
                    if !crate::tray::notify(crate::tray::Event::Open) {
                        crate::titlebar::bring_to_front();
                    }
                }
            });
            Some((files, rx))
        }
        Err(_) => {
            // 连得上说明真的是同一个程序；连不上就是端口被别的软件占了，照常启动。
            if let Ok(mut stream) = TcpStream::connect(addr) {
                for path in &files {
                    let _ = writeln!(stream, "{}", path.display());
                }
                let _ = stream.flush();
                return None;
            }
            Some((files, idle()))
        }
    }
}

/// 端口被别的软件占着、单实例能力用不上时，给界面一个永远空的收件箱。
pub fn idle() -> Receiver<PathBuf> {
    let (_tx, rx) = channel();
    rx
}

//! scrcpy 启动参数与进程管理。

use std::process::{Child, Command, Stdio};

use crate::model::ScrcpyOptions;

/// 拼出 scrcpy 的参数（不含可执行文件本身）。
pub fn args(serial: &str, options: &ScrcpyOptions) -> Vec<String> {
    let mut args = vec!["-s".to_string(), serial.to_string()];
    if options.turn_screen_off {
        args.push("-S".to_string());
    }
    if options.show_touches {
        args.push("--show-touches".to_string());
    }
    if options.stay_awake {
        args.push("--stay-awake".to_string());
    }
    args.push("-b".to_string());
    args.push(format!("{}M", options.bitrate));
    args
}

/// 在指定设备上额外追加的参数（例如用户在命令框里写的 `scrcpy --record a.mp4`）。
pub fn extra_args(extra: &[String]) -> Vec<String> {
    extra
        .iter()
        .filter(|arg| *arg != "scrcpy")
        .cloned()
        .collect()
}

pub fn spawn(exe: &str, args: &[String]) -> std::io::Result<Child> {
    let mut command = Command::new(exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW：给 scrcpy 一个「有控制台但没有窗口」的进程。
        //
        // 千万别换回 DETACHED_PROCESS。scrcpy 自己起 adb 时（`adb start-server`、
        // `adb devices -l`、`adb push scrcpy-server`、`adb forward`，以及常驻的
        // `adb shell CLASSPATH=… app_process …`）CreateProcess 的 creation flags 传 0，
        // 是要继承父进程控制台的；父进程若连控制台都没有（DETACHED_PROCESS 就是），
        // 系统会给每个 adb 新分配一个控制台 —— 一次投屏就冒出好几个黑框，
        // 常驻的那个还会跟全程。
        // CREATE_NO_WINDOW 建的控制台没有窗口，adb 子进程继承它，一个黑框也不弹；
        // scrcpy 自己的日志仍然走下面 piped 的 stdout/stderr，Output 面板不受影响。
        command.creation_flags(0x0800_0000);
    }
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
}

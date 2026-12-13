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
        command.creation_flags(0x0000_0008); // DETACHED_PROCESS：不跟着控制台走。
    }
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
}

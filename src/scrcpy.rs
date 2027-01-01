//! scrcpy 启动参数与进程管理。

use std::process::{Child, Command, Stdio};

use crate::model::{KeyboardMode, ScrcpyOptions};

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
    // scrcpy v5.0.1 的 `--keyboard=<mode>`：默认的 sdk 不传参，保持原来的命令行不变；
    // 其余三档（uhid / aoa / disabled）才显式写出来。
    if options.keyboard != KeyboardMode::Sdk {
        args.push(format!("--keyboard={}", options.keyboard.key()));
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

/// 要传给 scrcpy 的 `ADB` 环境变量值。
///
/// scrcpy 自己起 adb 时不看 exe 同目录（Windows 上直接按名字走 PATH），只认 `ADB`
/// 环境变量。这里把本应用解析到的同一个 adb 传下去，投屏和命令行才是同一个客户端。
///
/// 解析兜底值就是裸名字 `adb`（随包和 PATH 都没找到）：这时不设。设了等于什么都没做，
/// 还会把用户原本设的 `ADB` 覆盖成同名值。
pub fn adb_env(adb: &str) -> Option<&str> {
    let adb = adb.trim();
    if adb.is_empty() || adb.eq_ignore_ascii_case("adb") || adb.eq_ignore_ascii_case("adb.exe") {
        return None;
    }
    Some(adb)
}

pub fn spawn(exe: &str, adb: &str, args: &[String]) -> std::io::Result<Child> {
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
    // scrcpy 只认 ADB 环境变量（Windows 上不会去 exe 同目录找 adb.exe）。传本应用
    // 解析到的那个 adb，两边才不会各拿一个客户端去抢 5037 的同一个 server。
    if let Some(adb) = adb_env(adb) {
        command.env("ADB", adb);
    }
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 默认的键盘模式（sdk）不写 `--keyboard`，参数顺序和加这个选项之前完全一样。
    #[test]
    fn default_keyboard_mode_adds_no_flag() {
        let args = args("emu-1", &ScrcpyOptions::default());
        assert_eq!(
            args,
            vec![
                "-s",
                "emu-1",
                "-S",
                "--show-touches",
                "--stay-awake",
                "-b",
                "8M",
            ]
        );
        assert!(!args.iter().any(|arg| arg.starts_with("--keyboard")));
    }

    /// 其余三档各自拼出文档里的 `--keyboard=<mode>`，并且排在 `-b` 之前。
    #[test]
    fn non_default_keyboard_modes_emit_the_documented_flag() {
        for (mode, flag) in [
            (KeyboardMode::Uhid, "--keyboard=uhid"),
            (KeyboardMode::Aoa, "--keyboard=aoa"),
            (KeyboardMode::Disabled, "--keyboard=disabled"),
        ] {
            let options = ScrcpyOptions {
                keyboard: mode,
                ..ScrcpyOptions::default()
            };
            let args = args("emu-1", &options);
            let pos = args
                .iter()
                .position(|arg| arg == flag)
                .unwrap_or_else(|| panic!("{flag} 没出现在 {args:?}"));
            let bitrate = args.iter().position(|arg| arg == "-b").unwrap();
            assert!(pos < bitrate, "{flag} 应该排在 -b 之前：{args:?}");
        }
    }

    /// 命令框里显式写的参数追加在面板参数之后，`--keyboard=…` 以用户写的那次为准。
    #[test]
    fn extra_args_are_appended_after_panel_args() {
        let options = ScrcpyOptions {
            keyboard: KeyboardMode::Uhid,
            ..ScrcpyOptions::default()
        };
        let mut all = args("emu-1", &options);
        all.extend(extra_args(&[
            "scrcpy".to_string(),
            "--keyboard=disabled".to_string(),
        ]));
        let flags: Vec<&str> = all
            .iter()
            .map(String::as_str)
            .filter(|arg| arg.starts_with("--keyboard="))
            .collect();
        assert_eq!(flags, vec!["--keyboard=uhid", "--keyboard=disabled"]);
    }

    /// 兜底值是裸名字 `adb`：不设，免得把用户自己的 `ADB` 覆盖成同名值。
    #[test]
    fn bare_adb_names_are_not_exported() {
        assert_eq!(adb_env(""), None);
        assert_eq!(adb_env("   "), None);
        assert_eq!(adb_env("adb"), None);
        assert_eq!(adb_env(" adb "), None);
        assert_eq!(adb_env("ADB.EXE"), None);
    }

    /// 解析到具体文件时原样传下去：路径里的空格和反斜杠一个都不能动。
    #[test]
    fn resolved_paths_are_exported_verbatim() {
        let path = r"D:\Program Files\adbtools-rust\bin\tools\platform-tools\adb.exe";
        assert_eq!(adb_env(path), Some(path));
        assert_eq!(adb_env(&format!("  {path}  ")), Some(path));
    }

    /// `spawn` 真的把它写进了子进程环境，而不只是算出一个字符串。
    #[cfg(windows)]
    #[test]
    fn spawn_exports_adb_to_the_child() {
        let path = r"C:\tools\platform-tools\adb.exe";
        let args = vec!["/c".to_string(), "echo".to_string(), "%ADB%".to_string()];
        let out = spawn("cmd.exe", path, &args)
            .expect("起 cmd")
            .wait_with_output()
            .expect("读 cmd 输出");
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains(path), "子进程没拿到 ADB：{text}");
    }
}

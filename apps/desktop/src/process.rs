//! Only launch sibling CLI helpers. A UI never owns the proxy daemon's lifetime.
use std::process::Command;
pub fn command() -> Result<Command, String> {
    let exe = std::env::current_exe().map_err(|_| "无法定位核心程序")?;
    let name = if cfg!(windows) {
        "passgo.exe"
    } else {
        "passgo"
    };
    let path = exe.parent().ok_or("无法定位核心目录")?.join(name);
    let command = Command::new(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut command = command;
        command.creation_flags(0x08000000);
        Ok(command)
    }
    #[cfg(not(windows))]
    {
        Ok(command)
    }
}
pub fn default_endpoint() -> String {
    if cfg!(windows) {
        passgo_control::DESKTOP_WINDOWS_PIPE.into()
    } else {
        passgo_control::DESKTOP_UNIX_SOCKET.into()
    }
}

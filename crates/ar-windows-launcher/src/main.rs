//! `Agent Hub.exe`, what a user opens on Windows: it starts `bin\agent-hub.exe` with a console that
//! has no window, and ends.
//!
//! The app is a console program, since it's also the agents' tool server and a command bots' scripts
//! call. Opened by itself it would show a console window. As a program without a console, each
//! `git` or agent it runs would open one. Those share the hidden console it gets here.
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::path::Path;
use std::process::{Command, ExitCode, Stdio};

fn main() -> ExitCode {
    let Ok(launcher) = std::env::current_exe() else { return ExitCode::FAILURE };
    let app = launcher.with_file_name("bin").join(format!("agent-hub{}", std::env::consts::EXE_SUFFIX));
    let mut command = hidden(&app);
    if command.args(std::env::args_os().skip(1)).spawn().is_ok() {
        return ExitCode::SUCCESS;
    }
    // Most likely opened inside the zip, which unpacks this file alone.
    let _ = hidden(Path::new("powershell"))
        .args(["-NoProfile", "-Command", "Add-Type -AssemblyName System.Windows.Forms;"])
        .arg("[void][Windows.Forms.MessageBox]::Show('Extract the whole zip first, then open Agent Hub from its folder.', 'Agent Hub')")
        .spawn();
    ExitCode::FAILURE
}

fn hidden(program: &Path) -> Command {
    let mut command = Command::new(program);
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::os::windows::process::CommandExt::creation_flags(&mut command, CREATE_NO_WINDOW);
    }
    command
}

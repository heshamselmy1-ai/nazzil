//! Spawning and stopping helper programs (yt-dlp, which in turn runs ffmpeg and deno).

use std::path::Path;
use std::process::Stdio;
use tokio::process::Command;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// A command for a helper program: no console window on Windows, UTF-8 output,
/// and its own process group on macOS so the whole tree can be stopped together.
pub fn command(program: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("PYTHONIOENCODING", "utf-8")
        .env("PYTHONUTF8", "1")
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }
    cmd
}

/// Stops a process started with [`command`] together with everything it started.
/// Only call this while the child has not been reaped yet, so its id cannot have been reused.
pub fn kill_tree(pid: u32, force: bool) {
    #[cfg(unix)]
    {
        // The child leads its own process group (pgid == pid).
        let sig = if force { libc::SIGKILL } else { libc::SIGTERM };
        unsafe {
            libc::killpg(pid as libc::pid_t, sig);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = force; // taskkill /F always forces
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

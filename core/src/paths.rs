//! Where TaskTrail keeps its files (PLAN.md, Step 9: storage).
//!
//! Everything lives next to the installed binaries, in `data\`. `TASKTRAIL_DATA` overrides
//! it (tests and development).

use std::path::PathBuf;

/// The folder the running executable is in.
pub fn install_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// `data\` next to the binaries, or `TASKTRAIL_DATA` when set.
pub fn data_dir() -> PathBuf {
    match std::env::var_os("TASKTRAIL_DATA") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => install_dir().join("data"),
    }
}

/// `data\daemon\`: pid, session files, logs.
pub fn daemon_dir() -> PathBuf {
    data_dir().join("daemon")
}

/// A sibling binary of the running one (`tasktrail.exe` next to `tasktraild.exe`).
pub fn sibling_exe(name: &str) -> PathBuf {
    let file = if cfg!(windows) { format!("{name}.exe") } else { name.to_string() };
    install_dir().join(file)
}

/// Name of the daemon's local socket (a named pipe on Windows), one per user.
/// `TASKTRAIL_PIPE` overrides it so tests can run their own daemon.
pub fn pipe_name() -> String {
    if let Ok(name) = std::env::var("TASKTRAIL_PIPE") {
        if !name.is_empty() {
            return name;
        }
    }
    let user = std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_else(|_| "user".into());
    let user: String = user.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    format!("tasktrail-{user}.sock")
}

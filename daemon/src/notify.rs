//! Windows notifications (PLAN.md, Step 5).
//!
//! The toast's click is handled by a callback in the daemon, which is always running
//! while an agent can ask something, so no `tasktrail://` registry entry is needed for it.

use tracing::{info, warn};

#[cfg(windows)]
pub fn show(title: &str, body: &str, on_click: impl Fn() + Send + 'static) {
    use tauri_winrt_notification::{Duration, Toast};
    if std::env::var_os("TASKTRAIL_NO_TOAST").is_some() {
        info!(title, body, "notification suppressed (TASKTRAIL_NO_TOAST)");
        return;
    }
    let title = format!("TaskTrail: {title}");
    let body = body.to_string();
    // WinRT calls can block for a moment; keep them off the event loop.
    tokio::task::spawn_blocking(move || {
        let result = Toast::new(Toast::POWERSHELL_APP_ID)
            .title(&title)
            .text1(&body)
            .duration(Duration::Short)
            .on_activated(move |_| {
                on_click();
                Ok(())
            })
            .show();
        match result {
            Ok(()) => info!(title, "notification shown"),
            Err(e) => warn!("notification failed: {e}"),
        }
    });
}

#[cfg(not(windows))]
pub fn show(title: &str, body: &str, _on_click: impl Fn() + Send + 'static) {
    info!(title, body, "notification (not shown on this platform)");
}

/// No front end is open: start one in a new terminal window, on the given link.
pub fn open_terminal_on(link: &str) {
    let exe = tasktrail_core::paths::sibling_exe("tasktrail");
    let mut tried: Vec<String> = Vec::new();
    #[cfg(windows)]
    {
        let wt = std::process::Command::new("wt.exe")
            .args(["-w", "new", "--"])
            .arg(&exe)
            .args(["open", link])
            .spawn();
        match wt {
            Ok(_) => return,
            Err(e) => tried.push(format!("wt.exe: {e}")),
        }
        let cmd = std::process::Command::new("cmd.exe")
            .args(["/c", "start", "TaskTrail"])
            .arg(&exe)
            .args(["open", link])
            .spawn();
        match cmd {
            Ok(_) => return,
            Err(e) => tried.push(format!("cmd.exe: {e}")),
        }
    }
    let _ = &exe;
    warn!(link, ?tried, "could not open a terminal for the notification");
}

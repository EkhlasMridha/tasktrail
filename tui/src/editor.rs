//! `tasktrail editor`: the link between an editor window and its card (PLAN-29, 29.7 C).
//!
//! The TaskTrail extension for VS Code runs `tasktrail editor attach --path <folder>` for
//! each folder a window opens and keeps it running: the connection's life is the window's.
//! It writes `focus` and `blur` lines on stdin; this prints one JSON line each time the
//! card changes, for the status bar. The extension never speaks the protocol itself.

use std::io::BufRead;

use anyhow::{Context, Result};
use tasktrail_client::conn;
use tasktrail_proto::{ClientKind, ClientMsg, DaemonMsg, EditorCardInfo};

/// The status bar's line about the card, as one JSON line.
pub fn card_line(info: &EditorCardInfo) -> String {
    serde_json::json!({
        "card": info.id,
        "code": info.code,
        "title": info.title,
        "board": info.board,
        "label": format!("{} · {}", info.code, info.board),
        "link": tasktrail_client::app::card_link(&info.project, &info.id),
    })
    .to_string()
}

/// A line from the extension: Some(true) for `focus`, Some(false) for `blur`.
pub fn focus_line(line: &str) -> Option<bool> {
    match line.trim() {
        "focus" => Some(true),
        "blur" => Some(false),
        _ => None,
    }
}

/// `tasktrail editor attach`: exits 3 at once when the folder isn't a TaskTrail worktree,
/// else stays until stdin closes (the window closed). `start`: start the daemon if need be.
pub fn attach(path: String, editor: String, start: bool) -> Result<()> {
    // Links resolved, as the worktree was saved (Windows adds a \\?\ prefix, so not there).
    let path = if cfg!(windows) { path } else { std::fs::canonicalize(&path).map(|p| p.to_string_lossy().into_owned()).unwrap_or(path) };
    // Lines from the extension, read off the runtime: stdin blocks.
    let (tx, mut lines) = tokio::sync::mpsc::unbounded_channel::<Option<bool>>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if let Some(f) = focus_line(&line) {
                if tx.send(Some(f)).is_err() {
                    return;
                }
            }
        }
        let _ = tx.send(None);
    });
    let rt = crate::runtime()?;
    rt.block_on(async {
        let mut c = conn::connect(ClientKind::Tool, "editor", start).await?;
        c.link.send(ClientMsg::EditorOpened { path, editor });
        let first = crate::project::wait(&mut c, |m| match m {
            DaemonMsg::EditorCard { card } => Some(card),
            _ => None,
        })
        .await?;
        let Some(info) = first else {
            // Not a task's worktree: the extension does nothing for this folder.
            std::process::exit(3);
        };
        // Print a line only when it changes: every edit to the card sends one.
        let mut last = card_line(&info);
        println!("{last}");
        loop {
            tokio::select! {
                line = lines.recv() => match line {
                    Some(Some(focused)) => {
                        c.link.send(ClientMsg::EditorFocus { focused });
                    }
                    // stdin closed: the window is gone.
                    _ => return Ok(()),
                },
                msg = c.inbox.recv() => match msg {
                    Some(DaemonMsg::EditorCard { card: Some(info) }) => {
                        let line = card_line(&info);
                        if line != last {
                            println!("{line}");
                            last = line;
                        }
                    }
                    Some(_) => {}
                    None => anyhow::bail!("lost the connection to TaskTrail"),
                },
            }
        }
    })
}

/// The editor programs that take `--install-extension` (VS Code and its forks).
pub fn installs_extensions(program: &str) -> bool {
    let base = program.trim_matches('"').replace('\\', "/");
    let base = base.rsplit('/').next().unwrap_or("").to_lowercase();
    let base = base.strip_suffix(".exe").or_else(|| base.strip_suffix(".cmd")).unwrap_or(&base).to_string();
    matches!(base.as_str(), "code" | "code-insiders" | "cursor" | "codium" | "windsurf")
}

/// The first word of the editor command (a quoted path counts as one word).
pub fn program_of(template: &str) -> String {
    let t = template.trim();
    if let Some(rest) = t.strip_prefix('"') {
        return rest.split('"').next().unwrap_or("").to_string();
    }
    t.split_whitespace().next().unwrap_or("").to_string()
}

/// `tasktrail editor install`: the extension built next to the binaries, into the editor
/// from Settings → Editor (the installer runs this too).
pub fn install(vsix: Option<String>) -> Result<()> {
    let vsix = vsix.map(std::path::PathBuf::from).unwrap_or_else(|| tasktrail_core::paths::install_dir().join("tasktrail-vscode.vsix"));
    if !vsix.exists() {
        anyhow::bail!(
            "{} isn't there: the installer builds it when Node and npm are on the machine. Install Node, then run the installer again",
            vsix.display()
        );
    }
    let editor = tasktrail_core::store::Store::open_default().global_settings().editor;
    let program = program_of(&editor);
    if !installs_extensions(&program) {
        anyhow::bail!("not installed: the editor command `{editor}` doesn't take --install-extension (VS Code, Cursor and VSCodium do). Settings → Editor sets it");
    }
    // Through the shell: on Windows `code` is `code.cmd`, which only the shell finds.
    // Quoted only when it has to be: cmd gives a batch file called by a quoted bare name
    // (`"code"`) the current folder as `%~dp0`, so code.cmd looks for Code.exe there.
    let quoted = if program.contains(' ') { format!("\"{program}\"") } else { program.clone() };
    let status = tasktrail_core::proc::shell(&format!("{quoted} --install-extension \"{}\" --force", vsix.display()))
        .status()
        .with_context(|| format!("couldn't run `{program}`: is it installed and on PATH?"))?;
    // 127 (sh) and 9009 (cmd): the shell didn't find the program.
    if matches!(status.code(), Some(127) | Some(9009)) {
        anyhow::bail!("`{program}` isn't on PATH: install VS Code's command (Windows: reinstall VS Code with \"Add to PATH\"; macOS: in VS Code, Shell Command: Install 'code' command in PATH), open a new terminal, then run `tasktrail editor install`");
    }
    if !status.success() {
        anyhow::bail!("`{program} --install-extension` failed ({status})");
    }
    println!("TaskTrail for VS Code is installed in {program}. Open a task's worktree there and its card shows in the status bar.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_focus_lines_and_writes_the_status_line() {
        assert_eq!(focus_line("focus\n"), Some(true));
        assert_eq!(focus_line(" blur"), Some(false));
        assert_eq!(focus_line("hello"), None);
        let info = EditorCardInfo {
            project: "p1".into(),
            repo_path: "/r".into(),
            id: "TT-3".into(),
            code: "TK-0084".into(),
            title: "Export".into(),
            board: "Work in Progress".into(),
        };
        let v: serde_json::Value = serde_json::from_str(&card_line(&info)).unwrap();
        assert_eq!(v["label"], "TK-0084 · Work in Progress");
        assert_eq!(v["link"], "tasktrail://card/p1/TT-3");
    }

    #[test]
    fn only_vs_code_and_its_forks_take_the_extension() {
        assert_eq!(program_of("code -n {path}"), "code");
        assert_eq!(program_of("\"C:\\Program Files\\Cursor\\cursor.exe\" {path}"), "C:\\Program Files\\Cursor\\cursor.exe");
        assert!(installs_extensions("code") && installs_extensions("C:\\Program Files\\Cursor\\cursor.exe") && installs_extensions("codium"));
        assert!(!installs_extensions("subl") && !installs_extensions("idea64.exe"));
    }
}

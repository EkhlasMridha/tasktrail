//! The clipboard (PLAN-29, 29.4): every copy goes two ways. OSC 52 asks the terminal to
//! take it (Windows Terminal, WezTerm, kitty, Alacritty, foot, xterm when allowed, over
//! SSH too, and tmux with `set-clipboard on`); `arboard` puts it on the system clipboard
//! where there is one here. A terminal that doesn't know OSC 52 drops it.

use std::io::Write;
use std::sync::Mutex;

use base64::Engine;

/// One system clipboard for the whole run: on X11 the copied text is served by the
/// process that copied it, so it must live as long as TaskTrail does.
static SYSTEM: Mutex<Option<Result<arboard::Clipboard, String>>> = Mutex::new(None);

/// The escape sequence that hands `text` to the terminal's clipboard.
pub fn osc52(text: &str) -> String {
    format!("\x1b]52;c;{}\x07", base64::engine::general_purpose::STANDARD.encode(text))
}

/// Whether a system clipboard is worth trying: always on Windows and macOS; on Linux
/// with a display (X11 or Wayland) and not over SSH, where it would be the far machine's.
fn has_system() -> bool {
    if cfg!(any(windows, target_os = "macos")) {
        return true;
    }
    let env = |k: &str| std::env::var_os(k).is_some_and(|v| !v.is_empty());
    (env("DISPLAY") || env("WAYLAND_DISPLAY")) && !env("SSH_CONNECTION") && !env("SSH_TTY")
}

fn with_system<T>(f: impl FnOnce(&mut arboard::Clipboard) -> Result<T, arboard::Error>) -> Result<T, String> {
    let mut slot = SYSTEM.lock().map_err(|_| "the clipboard is busy".to_string())?;
    let clip = slot.get_or_insert_with(|| arboard::Clipboard::new().map_err(|e| e.to_string()));
    match clip {
        Ok(c) => f(c).map_err(|e| e.to_string()),
        Err(e) => Err(e.clone()),
    }
}

fn system_copy(text: &str) -> Result<(), String> {
    with_system(|c| c.set_text(text.to_string()))
}

/// The text on the system clipboard (empty when it holds something else). An error where
/// there is none to read, as over SSH: the terminal's own paste key works there.
pub fn text() -> Result<String, String> {
    if !has_system() {
        return Err("no system clipboard here".into());
    }
    with_system(|c| match c.get_text() {
        Err(arboard::Error::ContentNotAvailable) => Ok(String::new()),
        got => got,
    })
}

/// Writes OSC 52 to `out` and, when `system`, sets the system clipboard. An error only
/// when neither could take it.
pub fn copy_with(out: &mut impl Write, text: &str, system: bool) -> Result<(), String> {
    let osc = out.write_all(osc52(text).as_bytes()).and_then(|_| out.flush()).map_err(|e| e.to_string());
    let sys = if system { system_copy(text) } else { Err("no system clipboard here".into()) };
    match (osc, sys) {
        (Ok(()), _) | (_, Ok(())) => Ok(()),
        (Err(a), Err(b)) => Err(format!("{a}; {b}")),
    }
}

/// Copies `text` to the terminal and the system clipboard.
pub fn copy(text: &str) -> Result<(), String> {
    copy_with(&mut std::io::stdout(), text, has_system())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn y_writes_the_osc_52_bytes() {
        assert_eq!(osc52("TT-1"), "\x1b]52;c;VFQtMQ==\x07");
        let mut out = Vec::new();
        copy_with(&mut out, "TT-1\nExport", false).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "\x1b]52;c;VFQtMQpFeHBvcnQ=\x07");
    }
}

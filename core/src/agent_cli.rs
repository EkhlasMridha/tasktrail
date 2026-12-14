//! How TaskTrail runs the agent CLIs (PLAN.md, sections 19 and 23): the program behind
//! a provider's name, and the hooks that report to `tasktrail hook`. Shared by the daemon
//! and `tasktrail codex-hooks`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::model::Provider;

/// `"C:/.../tasktrail.exe" hook`: forward slashes and quotes work in both the bash and the
/// cmd shells the agent CLIs may run hooks with.
pub fn hook_command() -> String {
    let exe = crate::paths::sibling_exe("tasktrail");
    format!("\"{}\" hook", exe.display().to_string().replace('\\', "/"))
}

/// The environment variable that replaces a provider's command (tests use fakes).
fn override_var(provider: Provider) -> &'static str {
    match provider {
        Provider::Claude => "TASKTRAIL_CLAUDE",
        Provider::Opencode => "TASKTRAIL_OPENCODE",
        Provider::Codex => "TASKTRAIL_CODEX",
    }
}

/// The program and its leading arguments for a provider. On Windows an npm shim
/// (`opencode.cmd`) is read and its real target run instead, so the prompt never goes
/// through cmd.exe (which would treat `&`, `|` and `%` in it as its own).
pub fn argv(provider: Provider) -> Vec<OsString> {
    let name = std::env::var(override_var(provider)).ok().filter(|p| !p.trim().is_empty()).unwrap_or_else(|| provider.key().to_string());
    let path = if Path::new(&name).components().count() > 1 || Path::new(&name).extension().is_some() {
        Some(PathBuf::from(&name))
    } else {
        find_on_path(&name)
    };
    let Some(path) = path else { return vec![name.into()] };
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    if ext == "cmd" || ext == "bat" {
        if let Some(target) = shim_target(&path) {
            return target;
        }
        return vec!["cmd.exe".into(), "/d".into(), "/c".into(), path.into()];
    }
    vec![path.into()]
}

/// The first PATH entry with the program, as Windows would run it (`.exe`, `.cmd`,
/// `.bat`: not npm's extensionless shell script, which only looks like a program).
fn find_on_path(name: &str) -> Option<PathBuf> {
    let exts: &[&str] = if cfg!(windows) { &["exe", "cmd", "bat"] } else { &[""] };
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        for ext in exts {
            let p = if ext.is_empty() { dir.join(name) } else { dir.join(format!("{name}.{ext}")) };
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// What an npm shim runs: `"%dp0%\node_modules\...\opencode.exe" %*` or
/// `"%_prog%" "%dp0%\node_modules\...\codex.js" %*` (with node).
pub fn shim_target(shim: &Path) -> Option<Vec<OsString>> {
    let text = std::fs::read_to_string(shim).ok()?;
    let dir = shim.parent()?;
    let quoted = text.split('"').skip(1).step_by(2).find(|s| s.contains("%dp0%") && s.contains("node_modules"))?;
    let rel = quoted.replace("%dp0%", "").trim_start_matches(['\\', '/']).to_string();
    let target = dir.join(rel);
    if !target.is_file() {
        return None;
    }
    let ext = target.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    match ext.as_str() {
        "exe" => Some(vec![target.into()]),
        "js" | "mjs" | "cjs" => {
            let node = Some(dir.join("node.exe")).filter(|p| p.is_file()).or_else(|| find_on_path("node"))?;
            Some(vec![node.into(), target.into()])
        }
        _ => None,
    }
}

/// Codex's hooks, as `-c` overrides: the events TaskTrail follows, each running
/// `tasktrail hook` (it reads `hook_event_name` from the payload, as for Claude).
pub fn codex_hooks(command: &str) -> Vec<String> {
    const EVENTS: [&str; 6] = ["SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "PermissionRequest", "Stop"];
    EVENTS
        .iter()
        .map(|e| {
            let matcher = if matches!(*e, "PreToolUse" | "PostToolUse" | "PermissionRequest") { "matcher=\"*\"," } else { "" };
            format!("hooks.{e}=[{{{matcher}hooks=[{{type=\"command\",command={},timeout=5}}]}}]", toml_string(command))
        })
        .collect()
}

fn toml_string(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_hooks_are_toml() {
        let h = codex_hooks("\"C:/x/tasktrail.exe\" hook");
        assert_eq!(h[0], r#"hooks.SessionStart=[{hooks=[{type="command",command="\"C:/x/tasktrail.exe\" hook",timeout=5}]}]"#);
        assert!(h[2].starts_with(r#"hooks.PreToolUse=[{matcher="*",hooks="#), "{}", h[2]);
    }

    #[test]
    fn npm_shims_run_their_target() {
        let dir = std::env::temp_dir().join(format!("tt-shim-{}", uuid::Uuid::new_v4().simple()));
        let bin = dir.join("node_modules").join("@x").join("cli").join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("tool.exe"), "").unwrap();
        let shim = dir.join("tool.cmd");
        std::fs::write(&shim, "@ECHO off\r\nSETLOCAL\r\nCALL :find_dp0\r\n\"%dp0%\\node_modules\\@x\\cli\\bin\\tool.exe\"   %*\r\n").unwrap();
        assert_eq!(shim_target(&shim), Some(vec![bin.join("tool.exe").into()]));
        // A plain .cmd (a test fake) has no target: cmd.exe runs it.
        std::fs::write(&shim, "@echo hi\r\n").unwrap();
        assert_eq!(shim_target(&shim), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

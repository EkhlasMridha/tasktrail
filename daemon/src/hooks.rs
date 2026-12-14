//! Claude Code hooks for TaskTrail's sessions (PLAN.md, 6.1 #6).
//!
//! Each Claude session starts with `--settings <file>`; the file adds hooks that run
//! `tasktrail hook`, which forwards the event to the daemon. The user's own settings and
//! hooks still apply.

use std::path::PathBuf;

use anyhow::{Context, Result};
use serde_json::{json, Value};

/// The hook events TaskTrail listens to.
const EVENTS: &[&str] = &["Notification", "PreToolUse", "PostToolUse", "UserPromptSubmit", "Stop"];

pub fn write_settings(session: &str) -> Result<PathBuf> {
    let dir = tasktrail_core::paths::daemon_dir().join("sessions").join(session);
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join("settings.json");
    std::fs::write(&path, serde_json::to_vec_pretty(&settings(&hook_command()))?)
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(path)
}

/// `"C:/.../tasktrail.exe" hook`: forward slashes and quotes work in both the bash and the
/// cmd shells Claude Code may run hooks with.
pub(crate) fn hook_command() -> String {
    let exe = tasktrail_core::paths::sibling_exe("tasktrail");
    format!("\"{}\" hook", exe.display().to_string().replace('\\', "/"))
}

fn settings(command: &str) -> Value {
    let mut hooks = serde_json::Map::new();
    for event in EVENTS {
        let mut entry = json!({ "hooks": [{ "type": "command", "command": command, "timeout": 5 }] });
        if matches!(*event, "PreToolUse" | "PostToolUse") {
            entry["matcher"] = json!("*");
        }
        hooks.insert(event.to_string(), json!([entry]));
    }
    json!({ "hooks": hooks })
}

/// A short line for the card: "Edit src/main.rs", "Bash: cargo test".
pub fn describe_tool(payload: &Value) -> String {
    let tool = payload["tool_name"].as_str().unwrap_or("tool");
    let input = &payload["tool_input"];
    let detail = ["file_path", "command", "pattern", "url", "description"]
        .iter()
        .find_map(|k| input[*k].as_str())
        .map(|s| s.lines().next().unwrap_or("").to_string());
    match detail {
        Some(d) if !d.is_empty() => {
            let d: String = d.chars().take(80).collect();
            format!("{tool}: {d}")
        }
        _ => tool.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_cover_every_event() {
        let s = settings("\"C:/x/tasktrail.exe\" hook");
        for e in EVENTS {
            assert_eq!(s["hooks"][e][0]["hooks"][0]["command"], "\"C:/x/tasktrail.exe\" hook");
        }
        assert_eq!(s["hooks"]["PreToolUse"][0]["matcher"], "*");
        assert!(s["hooks"]["Stop"][0].get("matcher").is_none());
    }

    #[test]
    fn tool_descriptions() {
        let p = json!({"tool_name": "Edit", "tool_input": {"file_path": "src/main.rs"}});
        assert_eq!(describe_tool(&p), "Edit: src/main.rs");
        let p = json!({"tool_name": "Bash", "tool_input": {"command": "cargo test\necho"}});
        assert_eq!(describe_tool(&p), "Bash: cargo test");
        assert_eq!(describe_tool(&json!({"tool_name": "TodoWrite"})), "TodoWrite");
    }
}

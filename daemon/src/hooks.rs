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

/// `guarded`: the agent works under the user's rules, so a `PreToolUse` hook that fails
/// stops the call instead of letting it run unchecked (PLAN.md, 23.3). `back_on`: it is told
/// as it resumes that it is back on its card.
pub fn write_settings(session: &str, guarded: bool, auto: bool, back_on: bool) -> Result<PathBuf> {
    let dir = tasktrail_core::paths::daemon_dir().join("sessions").join(session);
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join("settings.json");
    let stop_failure = crate::slim::has_stop_failure(crate::slim::claude_version());
    let mut v = settings(&hook_command(), guarded, auto, stop_failure);
    if back_on {
        v["hooks"]["SessionStart"][0]["matcher"] = json!("compact|resume");
    }
    std::fs::write(&path, serde_json::to_vec_pretty(&v)?)
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(path)
}

pub(crate) fn hook_command() -> String {
    tasktrail_core::agent_cli::hook_command()
}

/// `stop_failure`: the installed Claude Code has the `StopFailure` event (a turn that
/// ended on an error, such as the usage limit; PLAN-30.md, 30.17b).
fn settings(command: &str, guarded: bool, auto: bool, stop_failure: bool) -> Value {
    let mut hooks = serde_json::Map::new();
    let events = EVENTS.iter().copied().chain(stop_failure.then_some("StopFailure"));
    for event in events {
        let mut entry = json!({ "hooks": [{ "type": "command", "command": command, "timeout": 5 }] });
        if matches!(event, "PreToolUse" | "PostToolUse") {
            entry["matcher"] = json!("*");
        }
        if guarded && event == "PreToolUse" {
            entry["hooks"][0]["timeout"] = json!(10);
            entry["hooks"][0]["onFailure"] = json!("block");
        }
        hooks.insert(event.to_string(), json!([entry]));
    }
    if auto {
        // What still asks in that mode (the user's own `ask` rules, a removal it finds
        // dangerous) is answered by the hook, not by a prompt in the terminal.
        hooks.insert("PermissionRequest".into(), json!([{ "matcher": "*", "hooks": [{ "type": "command", "command": command, "timeout": 10 }] }]));
    }
    if guarded {
        // An agent whose conversation was compacted is told who it is again.
        hooks.insert("SessionStart".into(), json!([{ "matcher": "compact", "hooks": [{ "type": "command", "command": command, "timeout": 5 }] }]));
    }
    let mut v = json!({ "hooks": hooks });
    if auto {
        // Auto-approve runs without questions; the guard's deny still holds in this mode.
        v["permissions"] = json!({ "defaultMode": "bypassPermissions" });
        v["skipDangerousModePrompt"] = json!(true);
    }
    v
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
        let s = settings("\"C:/x/tasktrail.exe\" hook", false, false, false);
        for e in EVENTS {
            assert_eq!(s["hooks"][e][0]["hooks"][0]["command"], "\"C:/x/tasktrail.exe\" hook");
        }
        assert_eq!(s["hooks"]["PreToolUse"][0]["matcher"], "*");
        assert!(s["hooks"]["Stop"][0].get("matcher").is_none());
        assert!(s["hooks"]["PreToolUse"][0]["hooks"][0].get("onFailure").is_none());
        // Under rules, a check that fails stops the call.
        let g = settings("x", true, true, false);
        assert_eq!(g["hooks"]["PreToolUse"][0]["hooks"][0]["onFailure"], "block");
        assert!(g["hooks"]["PostToolUse"][0]["hooks"][0].get("onFailure").is_none());
        assert_eq!(g["permissions"]["defaultMode"], "bypassPermissions");
        assert_eq!(g["hooks"]["PermissionRequest"][0]["hooks"][0]["command"], "x", "the hook answers what still asks");
        assert!(s["hooks"].get("PermissionRequest").is_none(), "your own session asks you");
        assert_eq!(g["hooks"]["SessionStart"][0]["matcher"], "compact");
        assert!(s["hooks"].get("SessionStart").is_none(), "only for agents");
        assert!(settings("x", true, false, false).get("permissions").is_none());
        // StopFailure only for a Claude Code that has it (PLAN-30.md, 30.17b).
        assert!(s["hooks"].get("StopFailure").is_none());
        assert_eq!(settings("x", false, false, true)["hooks"]["StopFailure"][0]["hooks"][0]["command"], "x");
        assert!(crate::slim::has_stop_failure(crate::slim::parse_version("2.1.353 (Claude Code)")));
        assert!(!crate::slim::has_stop_failure(crate::slim::parse_version("1.0.90 (Claude Code)")));
        assert!(!crate::slim::has_stop_failure(None));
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

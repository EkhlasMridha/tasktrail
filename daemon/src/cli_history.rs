//! The agent CLIs' own files for a deleted card's sessions (PLAN-32, 32.3.6), and the trust
//! entry TaskTrail added for a deleted worktree folder.
//!
//! Only files that belong to the card's own sessions are touched, matched by the exact
//! session id from the card's records; folders are never deleted by pattern.
//!
//! - **Claude Code:** `<id>.jsonl` under `~/.claude/projects/*/` (the record's transcript
//!   path, else found by id), and entries named after the session id in Claude Code's own
//!   folders (`session-env`, `todos`, `file-history`, `shell-snapshots`, `sessions`; the
//!   list seen in a Claude Code 2.1.353 home folder, to confirm on Windows in phase 0). A
//!   project folder left empty goes too.
//! - **Codex:** the session's rollout file.
//! - **opencode:** `opencode session delete <id>` only when the installed opencode has that
//!   command; otherwise its copy stays and the job says so.
//!
//! Trust entries: TaskTrail marks a worktree trusted in Claude Code's config
//! (`~/.claude.json`, `projects."<path>"`); that entry goes with the folder when it holds
//! nothing you set there (allowed tools, MCP servers). Codex is trusted per run on its
//! command line, so its config has nothing to remove.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tasktrail_core::model::Provider;
use tracing::{info, warn};

/// One of the card's agent runs, as the CLI knows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CliSession {
    pub provider: Provider,
    /// The CLI's own session id.
    pub id: String,
    /// The transcript file the CLI's hooks named, if they did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript: Option<String>,
}

/// Claude Code's folders that hold entries named after a session id.
const CLAUDE_PER_SESSION: [&str; 5] = ["session-env", "todos", "file-history", "shell-snapshots", "sessions"];

/// A session id is safe to match on: long enough and plain (no path characters), so a
/// broken record can't match other sessions' files.
fn plain_id(id: &str) -> bool {
    id.len() >= 8 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn size_of(p: &Path) -> u64 {
    tasktrail_setup::remove_tree::count(p).1
}

/// Removes a file, a link, or a folder (without following links).
fn remove_entry(p: &Path) -> std::io::Result<()> {
    let m = std::fs::symlink_metadata(p)?;
    if m.is_dir() && !m.file_type().is_symlink() {
        std::fs::remove_dir_all(p)
    } else {
        std::fs::remove_file(p).or_else(|_| std::fs::remove_dir(p))
    }
}

/// Removes the CLIs' files for these sessions: bytes freed and notes.
pub(crate) fn remove(sessions: &[CliSession]) -> (u64, Vec<String>) {
    remove_in(sessions, &crate::providers::claude_home(), &crate::providers::codex_home())
}

fn remove_in(sessions: &[CliSession], claude_home: &Path, codex_home: &Path) -> (u64, Vec<String>) {
    let mut freed = 0;
    let mut notes = Vec::new();
    let mut removed = 0;
    let mut opencode_left = 0;
    for s in sessions.iter().filter(|s| plain_id(&s.id)) {
        let mut gone = |p: &Path, freed: &mut u64| {
            let size = size_of(p);
            match remove_entry(p) {
                Ok(()) => {
                    *freed += size;
                    removed += 1;
                }
                Err(e) => warn!(path = %p.display(), "agent CLI file not removed: {e}"),
            }
        };
        match s.provider {
            Provider::Claude => {
                let home = claude_home;
                for t in claude_transcripts(home, s) {
                    let dir = t.parent().map(Path::to_path_buf);
                    gone(&t, &mut freed);
                    // The project folder goes when nothing else is in it.
                    if let Some(d) = dir.filter(|d| d.starts_with(home.join("projects"))) {
                        if std::fs::read_dir(&d).is_ok_and(|mut r| r.next().is_none()) {
                            let _ = std::fs::remove_dir(&d);
                        }
                    }
                }
                for folder in CLAUDE_PER_SESSION {
                    let Ok(list) = std::fs::read_dir(home.join(folder)) else { continue };
                    for e in list.flatten() {
                        if e.file_name().to_string_lossy().contains(&s.id) {
                            gone(&e.path(), &mut freed);
                        }
                    }
                }
            }
            Provider::Codex => {
                if let Some(r) = crate::providers::codex_rollout_in(codex_home, &s.id) {
                    gone(&r, &mut freed);
                }
            }
            Provider::Opencode => {
                if opencode_delete(&s.id) {
                    removed += 1;
                } else {
                    opencode_left += 1;
                }
            }
        }
    }
    if removed > 0 {
        info!(removed, freed, "agent CLIs' files for a deleted card removed");
    }
    if opencode_left > 0 {
        notes.push(format!("opencode's own copy of {opencode_left} session{} stays: this opencode has no `session delete` command", if opencode_left == 1 { "" } else { "s" }));
    }
    (freed, notes)
}

/// The Claude Code transcripts of a session: the one its hooks named, and any `<id>.jsonl`
/// in Claude Code's project folders.
fn claude_transcripts(home: &Path, s: &CliSession) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = Vec::new();
    if let Some(t) = s.transcript.as_ref().map(PathBuf::from).filter(|p| p.is_file() && p.file_name().is_some_and(|n| n.to_string_lossy() == format!("{}.jsonl", s.id))) {
        v.push(t);
    }
    let file = format!("{}.jsonl", s.id);
    if let Ok(dirs) = std::fs::read_dir(home.join("projects")) {
        for d in dirs.flatten() {
            let p = d.path().join(&file);
            if p.is_file() && !v.contains(&p) {
                v.push(p);
            }
        }
    }
    v
}

/// `opencode session delete <id>`, when the installed opencode has it (checked with
/// `--help`). True when it ran and succeeded.
fn opencode_delete(id: &str) -> bool {
    let argv = tasktrail_core::agent_cli::argv(Provider::Opencode);
    let run = |args: &[&str]| -> bool {
        let mut c = tasktrail_core::proc::command(&argv[0]);
        c.args(&argv[1..]).args(args);
        tasktrail_core::proc::run(c, std::time::Duration::from_secs(20)).is_ok()
    };
    run(&["session", "delete", "--help"]) && run(&["session", "delete", id])
}

/// Keys in a Claude Code project entry that hold something the user set: with any of them
/// non-empty, the entry stays.
const CLAUDE_USER_KEYS: [&str; 5] = ["allowedTools", "mcpServers", "enabledMcpjsonServers", "disabledMcpjsonServers", "mcpContextUris"];

/// Whether a Claude Code project entry holds anything the user set.
fn holds_user_settings(entry: &serde_json::Value) -> bool {
    CLAUDE_USER_KEYS.iter().any(|k| match entry.get(*k) {
        Some(serde_json::Value::Array(a)) => !a.is_empty(),
        Some(serde_json::Value::Object(o)) => !o.is_empty(),
        Some(serde_json::Value::Null) | None => false,
        Some(_) => true,
    })
}

/// Removes the trust entry TaskTrail added for a deleted worktree folder from Claude Code's
/// config: read, change one key, write to a temporary name, rename. Skipped (logged) when
/// the file can't be read or written, for example while Claude Code holds it.
pub(crate) fn forget_trust(folder: &Path) {
    if let Ok(path) = crate::providers::claude_config_file() {
        forget_trust_in(&path, folder);
    }
}

fn forget_trust_in(path: &Path, folder: &Path) {
    let path = path.to_path_buf();
    let Ok(text) = std::fs::read_to_string(&path) else { return };
    let Ok(mut root) = serde_json::from_str::<serde_json::Value>(&text) else {
        warn!(file = %path.display(), "Claude Code's config not read: its trust entry for a deleted folder stays");
        return;
    };
    let key = crate::providers::trust_key(folder);
    let Some(projects) = root.get_mut("projects").and_then(|p| p.as_object_mut()) else { return };
    let Some(entry) = projects.get(&key) else { return };
    if holds_user_settings(entry) {
        info!(folder = key, "Claude Code's entry for a deleted folder holds your settings: kept");
        return;
    }
    projects.remove(&key);
    match serde_json::to_vec_pretty(&root).map_err(anyhow::Error::from).and_then(|b| tasktrail_core::store::write_atomic(&path, &b)) {
        Ok(()) => info!(folder = key, "Claude Code's trust entry for a deleted folder removed"),
        Err(e) => warn!(folder = key, "Claude Code's trust entry not removed (is the file in use?): {e:#}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_this_cards_sessions_and_trust_entries_go() {
        let root = std::env::temp_dir().join(format!("tt-cli-history-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let claude = root.join("claude");
        let mine = "11111111-aaaa-bbbb-cccc-000000000001";
        let other = "22222222-aaaa-bbbb-cccc-000000000002";
        let proj = claude.join("projects").join("-work-shop-feature-login");
        let shared = claude.join("projects").join("-work-shop");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::write(proj.join(format!("{mine}.jsonl")), "x".repeat(1000)).unwrap();
        std::fs::write(shared.join(format!("{other}.jsonl")), "keep").unwrap();
        for f in CLAUDE_PER_SESSION {
            std::fs::create_dir_all(claude.join(f)).unwrap();
        }
        std::fs::create_dir_all(claude.join("session-env").join(mine)).unwrap();
        std::fs::write(claude.join("session-env").join(mine).join("env"), "e").unwrap();
        std::fs::write(claude.join("todos").join(format!("{mine}-agent-{mine}.json")), "[]").unwrap();
        std::fs::write(claude.join("todos").join(format!("{other}-agent-{other}.json")), "[]").unwrap();
        // Codex.
        let codex = root.join("codex");
        let day = codex.join("sessions/2026/12/19");
        std::fs::create_dir_all(&day).unwrap();
        let cx = "33333333-aaaa-bbbb-cccc-000000000003";
        std::fs::write(day.join(format!("rollout-2026-12-19T09-00-00-{cx}.jsonl")), "r").unwrap();
        std::fs::write(day.join("rollout-2026-12-19T09-00-00-44444444-aaaa-bbbb-cccc-000000000004.jsonl"), "keep").unwrap();
        // Claude Code's config: the deleted folder's entry, and one you set things in.
        std::fs::write(
            claude.join(".claude.json"),
            serde_json::json!({ "numStartups": 3, "projects": {
                "/work/shop.feature-login": { "hasTrustDialogAccepted": true, "lastCost": 0.2, "allowedTools": [] },
                "/work/shop.feature-kept": { "hasTrustDialogAccepted": true, "allowedTools": ["Bash(yarn test)"] },
                "/work/shop": { "hasTrustDialogAccepted": true }
            }})
            .to_string(),
        )
        .unwrap();

        let sessions = vec![
            CliSession { provider: Provider::Claude, id: mine.into(), transcript: None },
            CliSession { provider: Provider::Codex, id: cx.into(), transcript: None },
            CliSession { provider: Provider::Claude, id: "../..".into(), transcript: None },
        ];
        let (freed, _) = remove_in(&sessions, &claude, &codex);
        assert!(freed >= 1000, "{freed}");
        assert!(!proj.exists(), "the empty project folder goes");
        assert!(shared.join(format!("{other}.jsonl")).exists());
        assert!(!claude.join("session-env").join(mine).exists());
        assert!(!claude.join("todos").join(format!("{mine}-agent-{mine}.json")).exists());
        assert!(claude.join("todos").join(format!("{other}-agent-{other}.json")).exists());
        assert!(!day.join(format!("rollout-2026-12-19T09-00-00-{cx}.jsonl")).exists());
        assert!(day.join("rollout-2026-12-19T09-00-00-44444444-aaaa-bbbb-cccc-000000000004.jsonl").exists());

        let config = claude.join(".claude.json");
        forget_trust_in(&config, Path::new("/work/shop.feature-login"));
        forget_trust_in(&config, Path::new("/work/shop.feature-kept"));
        let v: serde_json::Value = serde_json::from_slice(&std::fs::read(claude.join(".claude.json")).unwrap()).unwrap();
        assert!(v["projects"].get("/work/shop.feature-login").is_none());
        assert!(v["projects"].get("/work/shop.feature-kept").is_some(), "your allowed tools stay");
        assert!(v["projects"].get("/work/shop").is_some());
        assert_eq!(v["numStartups"], 3);
        let _ = std::fs::remove_dir_all(&root);
    }
}

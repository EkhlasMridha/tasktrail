//! Each agent session's context, kept next to its log (PLAN-30.md, 30.15a): the daemon
//! writes `sessions/<n>.context.md` from the CLI's transcript, without its tool calls.
//! This is the reading side: `tasktrail context`, the `team` lines and the agents' prompts.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

use crate::model::{utc_time, AgentRole, CardMeta, SessionRecord};
use crate::store::Store;

/// Where a session's context file is: `<n>.context.md` in the card's `sessions` folder.
pub fn file(sessions_dir: &Path, n: u32) -> PathBuf {
    sessions_dir.join(format!("{n}.context.md"))
}

/// The one line for a session that has no context file (it ran before they were written,
/// or its transcript couldn't be read): what its record says, and where its log is.
pub fn record_line(card: &CardMeta, s: &SessionRecord, sessions_dir: &Path) -> String {
    let mut parts = vec![format!("{} · {} · session {}", card.code(), s.role.name(), s.n), format!("{} UTC", utc_time(s.started_at))];
    parts.push(if s.model.is_empty() { s.provider.name().to_string() } else { format!("{} {}", s.provider.name(), s.model) });
    parts.push(s.outcome_text().to_string());
    if !s.moves.is_empty() {
        parts.push(format!("moved to {}", s.moves.join(", ")));
    }
    let log = sessions_dir.join(s.log_name());
    if log.is_file() {
        parts.push(format!("no context file: its output is in {}", slash(&log)));
    } else {
        parts.push("no context file and no log".to_string());
    }
    parts.join(" · ")
}

/// `tasktrail context`: the card's context files in order, one after another, for all its
/// sessions or the role's or one session's.
pub fn print(store: &Store, project: &str, card: &str, role: Option<AgentRole>, session: Option<u32>) -> Result<String> {
    let state = store.load(project).with_context(|| format!("reading project {project}"))?;
    let meta = state.cards.get(card).with_context(|| format!("no card {card} in project {project}"))?;
    render(meta, &store.sessions_dir(project, card), role, session)
}

/// The text `print` gives, from the card and its sessions folder.
pub fn render(meta: &CardMeta, sessions_dir: &Path, role: Option<AgentRole>, session: Option<u32>) -> Result<String> {
    let runs: Vec<&SessionRecord> = meta.sessions.iter().filter(|s| role.is_none_or(|r| s.role == r) && session.is_none_or(|n| s.n == n)).collect();
    if runs.is_empty() {
        match (role, session) {
            (_, Some(n)) => bail!("{} has no agent session {n}{}", meta.code(), role.map(|r| format!(" for the {}", r.name())).unwrap_or_default()),
            (Some(r), None) => bail!("the {} hasn't run on {} yet", r.name(), meta.code()),
            (None, None) => bail!("no agent has run on {} yet", meta.code()),
        }
    }
    let parts: Vec<String> = runs
        .iter()
        .map(|s| match std::fs::read_to_string(file(sessions_dir, s.n)) {
            Ok(text) => text.trim_end().to_string(),
            Err(_) => record_line(meta, s, sessions_dir),
        })
        .collect();
    let mut out = parts.join("\n\n---\n\n");
    out.push('\n');
    Ok(out)
}

/// The line an agent gets when it starts a new conversation on a card where its role ran
/// before (decision 10).
pub fn earlier_line(exe: &str, card: &CardMeta, role: AgentRole) -> String {
    let who = match role {
        AgentRole::Custom(name) if name.contains(' ') => format!("\"{name}\""),
        AgentRole::Custom(name) => name.to_string(),
        r => r.key().to_string(),
    };
    format!("Your earlier sessions on this card are in `{exe} context {} --role {who}`.", card.id)
}

/// The line a Worker gets when it starts in a conversation of its own after a Planner.
pub fn planner_line(exe: &str, card: &CardMeta) -> String {
    format!("How the Planner got to this plan is in `{exe} context {} --role planner`: read it only if the plan leaves something open.", card.id)
}

fn slash(p: &Path) -> String {
    p.display().to_string().replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AgentStatus, Provider};

    fn record(n: u32, role: AgentRole) -> SessionRecord {
        SessionRecord {
            n,
            guest: None,
            role,
            provider: Provider::Claude,
            model: "opus".into(),
            session_id: "abc".into(),
            started_at: 1_765_700_000 + u64::from(n) * 600,
            ended_at: Some(1_765_700_300 + u64::from(n) * 600),
            outcome: Some(AgentStatus::Done),
            last: None,
            resumed: false,
            blocked: 0,
            moves: vec![],
            transcript: None,
            usage: None,
            stats: None,
            start: None,
            round: None,
            instructions: None,
            start_reason: None,
            capabilities: None,
        }
    }

    #[test]
    fn context_prints_the_files_in_order_and_a_line_for_one_without() {
        let root = std::env::temp_dir().join(format!("tt-context-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut state = crate::project::ProjectState::new(crate::model::ProjectMeta {
            id: "p".into(),
            name: "p".into(),
            repo_path: "/r".into(),
            origin: None,
            created_at: 0,
            settings: Default::default(),
            last_prefix: None,
            last_source: None,
            last_env: None, worktree_tags: Default::default(),
        });
        let mut card = state.create_card_with_id("TT-1", "the task", 1, None).unwrap();
        card.sessions = vec![record(1, AgentRole::Planner), record(2, AgentRole::Worker), record(3, AgentRole::Worker)];
        std::fs::write(file(&root, 1), "# TT-1 · Planner · session 1\nplanned\n").unwrap();
        std::fs::write(file(&root, 3), "# TT-1 · Worker · session 3\nworked\n").unwrap();
        std::fs::write(root.join("2.log"), "output").unwrap();
        let all = render(&card, &root, None, None).unwrap();
        let (p, w2, w3) = (all.find("Planner · session 1").unwrap(), all.find("Worker · session 2").unwrap(), all.find("Worker · session 3").unwrap());
        assert!(p < w2 && w2 < w3, "{all}");
        assert!(all.contains("no context file: its output is in") && all.contains("2.log"), "{all}");
        let workers = render(&card, &root, Some(AgentRole::Worker), None).unwrap();
        assert!(!workers.contains("Planner") && workers.contains("session 3"), "{workers}");
        let one = render(&card, &root, None, Some(3)).unwrap();
        assert_eq!(one, "# TT-1 · Worker · session 3\nworked\n");
        assert!(render(&card, &root, Some(AgentRole::Reviewer), None).unwrap_err().to_string().contains("hasn't run"));
        assert!(earlier_line("tasktrail", &card, AgentRole::Worker).contains("`tasktrail context TT-1 --role worker`"));
        let _ = std::fs::remove_dir_all(&root);
    }
}

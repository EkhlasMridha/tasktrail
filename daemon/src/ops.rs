//! What the daemon is doing now, for `tasktrail daemon status`: open sessions, queued
//! Workers, check runs, workspaces being made, merges and waits. Finished work is left out.

use tasktrail_core::model::{ordinal, AgentStatus, CheckState};
use tasktrail_proto::RunningOp;

use crate::state::Daemon;

/// A session's state as the list shows it: an open session whose turn ended is still
/// running, so "done" reads as such.
fn session_state(status: &AgentStatus) -> String {
    match status {
        AgentStatus::Done => "turn done, open".into(),
        other => other.label(),
    }
}

/// Splits a `project/card` key.
fn split_key(key: &str) -> (String, Option<String>) {
    match key.split_once('/') {
        Some((project, card)) => (project.to_string(), Some(card.split('/').next().unwrap_or(card).to_string())),
        None => (key.to_string(), None),
    }
}

impl Daemon {
    /// A project's name, or its id when it isn't loaded.
    fn project_label(&self, id: &str) -> String {
        self.projects.get(id).map_or_else(|| id.to_string(), |p| p.state.meta.name.clone())
    }

    /// Everything running now, sorted by project, card and what it is.
    pub(crate) fn running_ops(&self) -> Vec<RunningOp> {
        let mut out: Vec<RunningOp> = Vec::new();
        let op = |project: Option<String>, card: Option<String>, what: &str, state: String, secs: Option<u64>| RunningOp {
            project: project.map(|p| self.project_label(&p)),
            card,
            what: what.to_string(),
            state,
            secs,
        };

        // Open sessions: card agents, Commit & log runs, dev servers, plain sessions.
        let commit_sessions: Vec<&String> = self.commit_runs.values().collect();
        for (id, s) in &self.sessions {
            if s.pty.is_none() || !s.info.status.is_running() {
                continue;
            }
            let link = self.agent_links.get(id);
            let project = link.map(|l| l.project.clone()).or_else(|| s.info.project.clone());
            let card = link.map(|l| l.card.clone()).or_else(|| s.info.card.clone());
            let what = if commit_sessions.contains(&id) {
                "Commit & log".to_string()
            } else if let Some(l) = link {
                l.role.name().to_string()
            } else if let Some(role) = s.info.role {
                role.name().to_string()
            } else if s.info.card.is_some() {
                "dev server".to_string()
            } else {
                format!("session \"{}\"", s.info.title)
            };
            let secs = s.working_since.map(|t| t.elapsed().as_secs());
            out.push(op(project, card, &what, session_state(&s.info.status), secs));
        }

        // Workers waiting for a free slot.
        for q in self.queue_list() {
            let state = format!("queued ({} in line)", ordinal(q.position));
            out.push(op(Some(q.project), Some(q.card), q.role.name(), state, None));
        }

        // Check runs, read from the cards.
        for (pid, p) in &self.projects {
            for (cid, c) in &p.state.cards {
                if c.checks.as_ref().is_some_and(|ch| ch.state == CheckState::Running) {
                    out.push(op(Some(pid.clone()), Some(cid.clone()), "checks", "running".into(), None));
                }
            }
        }

        // Workspaces being made (new, cloned or made again) and merges in progress.
        for key in &self.busy {
            let (project, card) = split_key(key);
            out.push(op(Some(project), card, "workspace or merge", "in progress".into(), None));
        }

        // "Resolve with Claude" runs (`project/card/branch`).
        for key in self.resolve_runs.keys() {
            let (project, card) = split_key(key);
            let branch = key.splitn(3, '/').nth(2).unwrap_or_default();
            let what = if branch.is_empty() { "resolve with Claude".to_string() } else { format!("resolve with Claude into {branch}") };
            out.push(op(Some(project), card, &what, "running".into(), None));
        }

        // Reviewers waiting for the card's Commit & log run to commit.
        for (key, since) in &self.review_after_commit {
            let (project, card) = split_key(key);
            out.push(op(Some(project), card, "Reviewer", "waiting for Commit & log".into(), Some(since.elapsed().as_secs())));
        }

        // Agents waiting for their card's missing worktree to be made again.
        for (key, after) in &self.after_remake {
            let (project, card) = split_key(key);
            out.push(op(Some(project), card, after.role.name(), "waiting for its worktree to be made again".into(), None));
        }

        if self.providers_waiting.is_some() {
            out.push(op(None, None, "agent CLI check", "running".into(), None));
        }

        out.sort_by(|a, b| (&a.project, &a.card, &a.what).cmp(&(&b.project, &b.card, &b.what)));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_split_into_project_and_card() {
        assert_eq!(split_key("p1/TT-3"), ("p1".to_string(), Some("TT-3".to_string())));
        assert_eq!(split_key("p1/TT-3/main"), ("p1".to_string(), Some("TT-3".to_string())));
        assert_eq!(split_key("p1"), ("p1".to_string(), None));
    }

    #[test]
    fn an_open_session_whose_turn_ended_reads_as_open() {
        assert_eq!(session_state(&AgentStatus::Done), "turn done, open");
        assert_eq!(session_state(&AgentStatus::WaitingForInput), "waiting for you");
    }
}

//! Shared worktrees (PLAN.md, 23.6): several cards work on one branch in one worktree.
//!
//! Only one agent works in a shared worktree at a time, across all boards. One that has to
//! wait joins the same queue as the Worker limit, in the same order; the next starts when
//! the worktree is free (the agent there done, or closed after a minute idle) and, after
//! another card's agent, has no uncommitted changes.

use std::path::Path;

use tasktrail_core::model::{AgentStatus, CardMeta, CardStage};

use crate::state::Daemon;

/// Every wait this module puts on a card ends with this, so it can take it off again.
pub(crate) const MARK: &str = "(shared worktree)";

/// Whether a card's wait text is one this module set.
pub(crate) fn is_worktree_wait(text: &str) -> bool {
    text.ends_with(MARK)
}

/// The other cards using `card`'s worktree that aren't done yet (not merged).
pub(crate) fn sharers_of(cards: &[&CardMeta], card: &CardMeta) -> Vec<CardMeta> {
    let Some(ws) = card.workspace.as_ref().filter(|w| !w.missing && !w.in_primary) else { return Vec::new() };
    cards
        .iter()
        .filter(|c| c.id != card.id && c.stage != CardStage::Merged)
        .filter(|c| c.workspace.as_ref().is_some_and(|w| !w.missing && w.same_worktree(ws)))
        .map(|c| (*c).clone())
        .collect()
}

/// The key of a worktree in [`Daemon::worktree_last`].
fn worktree_key(project: &str, worktree: &str) -> String {
    format!("{project}/{}", worktree.replace('\\', "/").trim_end_matches('/').to_lowercase())
}

/// Whether the worktree has uncommitted changes (untracked files count).
pub(crate) fn is_dirty(worktree: &str) -> bool {
    let dir = Path::new(worktree);
    if !dir.exists() {
        return false;
    }
    tasktrail_core::proc::git(dir, &["status", "--porcelain"]).is_ok_and(|o| !o.trim().is_empty())
}

/// Of the cards sharing a worktree, the one whose agent (Worker or Reviewer) started there
/// last. One still waiting in the queue hasn't started.
pub(crate) fn last_agent_card(cards: &[CardMeta]) -> Option<&str> {
    cards
        .iter()
        .flat_map(|c| c.agents.iter().filter(|a| a.role.uses_slot() && a.status != AgentStatus::Queued).map(move |a| (a.started_at, c.id.as_str())))
        .max_by_key(|(at, _)| *at)
        .map(|(_, id)| id)
}

/// What keeps an agent of `card` from starting in its shared worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Block {
    /// Another card's agent (or its Commit & log) works there now.
    Busy { card: String, code: String, role: &'static str, session: Option<String> },
    /// Another card's agent left uncommitted changes.
    Dirty { code: String },
    /// Another card waits for the worktree, ahead in the queue: it goes first.
    Ahead { code: String },
}

impl Block {
    pub(crate) fn text(&self) -> String {
        match self {
            Block::Busy { code, role, .. } => format!("waits for {code}'s {role} {MARK}"),
            Block::Dirty { code } => format!("waits on {code}'s uncommitted changes {MARK}"),
            Block::Ahead { code } => format!("waits for {code}, ahead in the queue {MARK}"),
        }
    }
}

impl Daemon {
    /// The project's cards that share `card`'s worktree, not done yet.
    pub(crate) fn sharers(&self, project: &str, card: &str) -> Vec<CardMeta> {
        let Some(p) = self.projects.get(project) else { return Vec::new() };
        let Some(me) = p.state.cards.get(card) else { return Vec::new() };
        let all: Vec<&CardMeta> = p.state.cards.values().collect();
        sharers_of(&all, me)
    }

    /// Why an agent of `card` can't start in its worktree now, if it can't.
    pub(crate) fn worktree_block(&self, project: &str, card: &str) -> Option<Block> {
        let sharers = self.sharers(project, card);
        if sharers.is_empty() {
            return None;
        }
        for other in &sharers {
            for role in other.agent_roles().into_iter().filter(|r| r.uses_slot()) {
                if let Some(id) = self.agent_session(&other.id, role).filter(|id| !self.stopped_agents.contains(id)) {
                    return Some(Block::Busy { card: other.id.clone(), code: other.code().to_string(), role: role.name(), session: Some(id) });
                }
            }
            let key = format!("{project}/{}", other.id);
            if self.commit_runs.get(&key).and_then(|c| self.sessions.get(c)).is_some_and(|s| s.pty.is_some()) {
                return Some(Block::Busy { card: other.id.clone(), code: other.code().to_string(), role: "Commit & log", session: None });
            }
        }
        let me = self.projects.get(project)?.state.cards.get(card)?.clone();
        let worktree = me.workspace.as_ref()?.worktree.clone();
        let mut all = sharers;
        all.push(me);
        let last = match self.worktree_last.get(&worktree_key(project, &worktree)) {
            Some(last) if all.iter().any(|c| &c.id == last) => last.clone(),
            _ => last_agent_card(&all)?.to_string(),
        };
        if last != card && is_dirty(&worktree) {
            let code = all.iter().find(|c| c.id == last).map(|c| c.code().to_string()).unwrap_or(last);
            return Some(Block::Dirty { code });
        }
        None
    }

    /// A sharing card already waiting in the queue for the worktree: a new agent of
    /// `card` lines up behind it (first come, first served).
    pub(crate) fn sharer_waiting(&self, project: &str, card: &str) -> Option<Block> {
        let sharers = self.sharers(project, card);
        let w = self.queue.iter().find(|w| w.project == project && sharers.iter().any(|s| s.id == w.card))?;
        let code = sharers.iter().find(|s| s.id == w.card).map(|s| s.code().to_string())?;
        Some(Block::Ahead { code })
    }

    /// The session holding a shared worktree, if it may be closed to make room: idle past
    /// the grace time and nobody looking at it.
    pub(crate) fn idle_holder(&self, block: &Block) -> Option<String> {
        let Block::Busy { session: Some(id), .. } = block else { return None };
        let s = self.sessions.get(id).filter(|s| s.pty.is_some() && s.info.status == AgentStatus::Idle)?;
        if self.is_watched(id) || s.last_sign.elapsed() < crate::queue::IDLE_GRACE {
            return None;
        }
        Some(id.clone())
    }

    /// Takes this module's wait off the card (its agent started, or it left the queue).
    /// Notes that an agent of `card` starts in its worktree now, if it shares it.
    pub(crate) fn note_worktree_start(&mut self, project: &str, card: &str) {
        if self.sharers(project, card).is_empty() {
            return;
        }
        let Some(ws) = self.projects.get(project).and_then(|p| p.state.cards.get(card)).and_then(|c| c.workspace.as_ref()) else { return };
        let key = worktree_key(project, &ws.worktree);
        self.worktree_last.insert(key, card.to_string());
    }

    pub(crate) fn clear_worktree_wait(&mut self, project: &str, card: &str) {
        let waits = self.projects.get(project).and_then(|p| p.state.cards.get(card)).and_then(|c| c.waits.clone());
        if waits.as_deref().is_some_and(is_worktree_wait) {
            self.set_waits(project, card, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tasktrail_core::model::{AgentRecord, AgentRole, Workspace, WorkspaceOrigin};
    use tasktrail_core::settings::SetupProvider;

    fn card(id: &str, tree: Option<&str>, stage: CardStage) -> CardMeta {
        let mut c: CardMeta = serde_json::from_value(serde_json::json!({
            "id": id, "title": "t", "stage": "work_in_progress", "home_board": "wip", "created_at": 0, "updated_at": 0
        }))
        .unwrap();
        c.stage = stage;
        c.workspace = tree.map(|t| Workspace {
            branch: "feature/x".into(),
            worktree: t.into(),
            origin: WorkspaceOrigin::Existing,
            fork_point: None,
            env: None,
            port: None,
            domain: None,
            host: None,
            host_unlisted: false,
            provider: SetupProvider::Builtin,
            installed: false,
            in_primary: false,
            created: true,
            missing: false,
            deps: None,
        });
        c
    }

    #[test]
    fn finds_the_cards_sharing_a_worktree() {
        let a = card("TT-A", Some("D:\\code\\app.x"), CardStage::WorkInProgress);
        let b = card("TT-B", Some("d:/code/app.x/"), CardStage::WorkInProgress);
        let done = card("TT-C", Some("D:\\code\\app.x"), CardStage::Merged);
        let other = card("TT-D", Some("D:\\code\\app.y"), CardStage::WorkInProgress);
        let none = card("TT-E", None, CardStage::Planning);
        let all = [&a, &b, &done, &other, &none];
        let ids = |v: Vec<CardMeta>| v.into_iter().map(|c| c.id).collect::<Vec<_>>();
        assert_eq!(ids(sharers_of(&all, &a)), ["TT-B"], "merged cards are done with it");
        assert!(sharers_of(&all, &other).is_empty());
        assert!(sharers_of(&all, &none).is_empty());
    }

    #[test]
    fn the_last_agent_is_the_latest_started() {
        let rec = |role, at| AgentRecord { role, provider: Default::default(), model: String::new(), session_id: String::new(), status: AgentStatus::Done, started_at: at };
        let mut a = card("TT-A", Some("x"), CardStage::WorkInProgress);
        let mut b = card("TT-B", Some("x"), CardStage::WorkInProgress);
        a.agents = vec![rec(AgentRole::Worker, 10), rec(AgentRole::Planner, 99)];
        b.agents = vec![rec(AgentRole::Reviewer, 20)];
        assert_eq!(last_agent_card(&[a.clone(), b.clone()]), Some("TT-B"), "the Planner doesn't work in the worktree");
        b.agents = vec![AgentRecord { status: AgentStatus::Queued, ..rec(AgentRole::Reviewer, 30) }];
        assert_eq!(last_agent_card(&[a, b]), Some("TT-A"), "a queued agent hasn't started");
        assert_eq!(Block::Dirty { code: "TT-A".into() }.text(), "waits on TT-A's uncommitted changes (shared worktree)");
        assert!(is_worktree_wait(&Block::Busy { card: "c".into(), code: "TT-A".into(), role: "Worker", session: None }.text()));
    }
}

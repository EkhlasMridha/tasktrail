//! The Worker limit (PLAN.md, 6.2 and section 22): at most `agents.max_workers` Workers
//! run at once, across all projects. One more waits in a queue on its card, ordered by
//! the card's priority, then first come first served. A Worker that has been idle a while
//! (its turn done, nobody looking at it) is closed to make room; `c` resumes it later.
//!
//! Planners, Commit & log, the fetcher and the resolver don't count: they are short, or
//! the user is right there with them.

use std::time::Duration;

use tasktrail_core::model::{now, AgentRecord, AgentRole, AgentStatus, CheckState, Priority};
use tasktrail_proto::{CardId, DaemonMsg, ProjectId, QueuedAgent, SessionId};
use tracing::{info, warn};

use crate::agents::Started;
use crate::projects::timeline;
use crate::state::Daemon;

/// An idle Worker is closed for a waiting one only after this long with no sign of work,
/// so a checks retry or a quick follow-up prompt doesn't lose it.
pub(crate) const IDLE_GRACE: Duration = Duration::from_secs(60);

/// A Worker waiting for a slot.
#[derive(Debug, Clone)]
pub(crate) struct Waiting {
    pub project: ProjectId,
    pub card: CardId,
    pub role: AgentRole,
    pub cols: u16,
    pub rows: u16,
    /// When it joined (first come first served among equal priorities).
    pub seq: u64,
    /// The card's agent record before it was queued, put back if it leaves the queue.
    pub previous: Option<AgentRecord>,
}

/// The order the queue starts in: highest priority first, then the earliest to join.
/// `priority` is looked up now, so a changed priority moves a card at once.
pub(crate) fn order(waiting: &[Waiting], priority: impl Fn(&Waiting) -> Priority) -> Vec<usize> {
    let mut idx: Vec<usize> = (0..waiting.len()).collect();
    idx.sort_by(|&a, &b| priority(&waiting[b]).cmp(&priority(&waiting[a])).then(waiting[a].seq.cmp(&waiting[b].seq)));
    idx
}

/// Of the idle Workers that may be closed (with how long each has been idle), the one
/// idle longest, once past the grace time.
pub(crate) fn pick_idle(candidates: &[(SessionId, Duration)], grace: Duration) -> Option<SessionId> {
    candidates.iter().filter(|(_, idle)| *idle >= grace).max_by_key(|(_, idle)| *idle).map(|(id, _)| id.clone())
}

impl Daemon {
    /// How many Workers may run at once (`None`: no limit).
    pub(crate) fn worker_limit(&self) -> Option<usize> {
        self.store.global_settings().agents.limit()
    }

    /// Workers running now. One TaskTrail is stopping already counts as gone, so its slot
    /// is free at once.
    pub(crate) fn workers_running(&self) -> usize {
        let running = self
            .agent_links
            .iter()
            .filter(|(id, l)| {
                l.role.uses_slot() && !self.stopped_agents.contains(*id) && self.sessions.get(*id).is_some_and(|s| s.pty.is_some())
            })
            .count();
        // One being prepared off the loop holds its slot (PLAN-34 34.3.3 item 1).
        running + self.preparing.keys().filter(|(_, _, role)| role.uses_slot()).count()
    }

    fn has_free_slot(&self) -> bool {
        self.worker_limit().is_none_or(|limit| self.workers_running() < limit)
    }

    /// The card's place in the queue (1: next), if it waits.
    pub(crate) fn queue_position(&self, project: &str, card: &str) -> Option<u32> {
        self.queue_order().iter().position(|&i| self.queue[i].project == project && self.queue[i].card == card).map(|p| p as u32 + 1)
    }

    fn queue_order(&self) -> Vec<usize> {
        order(&self.queue, |w| self.card_priority(&w.project, &w.card))
    }

    fn card_priority(&self, project: &str, card: &str) -> Priority {
        self.projects.get(project).and_then(|p| p.state.cards.get(card)).map(|c| c.priority).unwrap_or_default()
    }

    /// Puts a Worker in the queue (once) and keeps "queued" on its card. Returns its place.
    pub(crate) fn enqueue(&mut self, waiting: Waiting, record: AgentRecord, why: &str) -> u32 {
        let (project, card) = (waiting.project.clone(), waiting.card.clone());
        if let Some(pos) = self.queue_position(&project, &card) {
            return pos;
        }
        self.queue_seq += 1;
        let seq = self.queue_seq;
        self.queue.push(Waiting { seq, ..waiting });
        let who = waiting.role.name();
        info!(project, card, role = who, "queued: {why}");
        timeline(&self.store, &project, &card, now(), "agent", &format!("{who} queued: {why}"));
        if let Err(e) = self.save_agent(&project, &card, AgentRecord { status: AgentStatus::Queued, ..record }) {
            warn!(card, "queued status not saved: {e:#}");
        }
        self.broadcast_queue();
        self.queue_position(&project, &card).unwrap_or(1)
    }

    /// Takes a card out of the queue. With `restore`, its card gets back the agent record
    /// it had before (the card is still there); without, the card is gone.
    pub(crate) fn dequeue(&mut self, project: &str, card: &str, restore: bool) -> bool {
        let Some(i) = self.queue.iter().position(|w| w.project == project && w.card == card) else { return false };
        let w = self.queue.remove(i);
        if restore {
            self.put_back(&w);
        }
        self.clear_worktree_wait(project, card);
        self.broadcast_queue();
        true
    }

    /// The card's agent record as it was before it joined the queue.
    fn put_back(&mut self, w: &Waiting) {
        let store = self.store.clone();
        let Ok(p) = self.project_mut(&w.project) else { return };
        let Some(c) = p.state.cards.get_mut(&w.card) else { return };
        c.agents.retain(|a| a.role != w.role);
        if let Some(prev) = w.previous.clone() {
            c.agents.push(prev);
            c.agents.sort_by_key(|a| a.role);
        }
        let meta = c.clone();
        if let Err(e) = store.save_card(&w.project, &meta) {
            warn!(card = w.card, "not saved: {e:#}");
        }
        self.notify(&w.project, &[DaemonMsg::CardChanged { project: w.project.clone(), card: meta }]);
    }

    /// The user took the card out of the queue (`c` on a queued card, then yes).
    pub(crate) fn leave_queue(&mut self, project: &str, card: &str) -> anyhow::Result<()> {
        if !self.dequeue(project, card, true) {
            anyhow::bail!("{card} isn't waiting for a slot");
        }
        timeline(&self.store, project, card, now(), "agent", "left the queue");
        self.notify(project, &[DaemonMsg::Notice { text: format!("{card} left the queue: its Worker won't start by itself") }]);
        self.pump_queue();
        Ok(())
    }

    /// The card's priority (`!` cycles it): a waiting Worker moves in the queue at once.
    pub(crate) fn set_card_priority(&mut self, project: &str, card: &str, priority: Priority) -> anyhow::Result<()> {
        let store = self.store.clone();
        let p = self.project_mut(project)?;
        let c = p.state.cards.get_mut(card).ok_or_else(|| anyhow::anyhow!("no card {card}"))?;
        if c.priority == priority {
            return Ok(());
        }
        c.priority = priority;
        c.updated_at = now();
        let meta = c.clone();
        store.save_card(project, &meta)?;
        timeline(&store, project, card, meta.updated_at, "priority", priority.label());
        self.notify(project, &[DaemonMsg::CardChanged { project: project.into(), card: meta }]);
        if self.queue.iter().any(|w| w.project == project && w.card == card) {
            self.broadcast_queue();
        }
        Ok(())
    }

    /// An idle Worker that may be closed for a waiting one: idle past the grace time,
    /// no window showing it, its checks and Commit & log done. The one idle longest.
    fn idle_worker_to_close(&self) -> Option<SessionId> {
        let candidates: Vec<(SessionId, Duration)> = self
            .agent_links
            .iter()
            .filter(|(id, l)| l.role.uses_slot() && !self.stopped_agents.contains(*id))
            .filter_map(|(id, l)| {
                let s = self.sessions.get(id).filter(|s| s.pty.is_some() && s.info.status == AgentStatus::Idle)?;
                if self.is_watched(id) {
                    return None;
                }
                let card = self.projects.get(&l.project).and_then(|p| p.state.cards.get(&l.card));
                if card.and_then(|c| c.checks.as_ref()).is_some_and(|c| c.state == CheckState::Running) {
                    return None;
                }
                let key = format!("{}/{}", l.project, l.card);
                if self.commit_runs.get(&key).and_then(|c| self.sessions.get(c)).is_some_and(|c| c.pty.is_some()) {
                    return None;
                }
                Some((id.clone(), s.last_sign.elapsed()))
            })
            .collect();
        pick_idle(&candidates, IDLE_GRACE)
    }

    /// Closes the idle Worker idle longest, if there is one, to make room for `for_card`.
    fn close_idle_worker(&mut self, for_card: &str) -> bool {
        let Some(id) = self.idle_worker_to_close() else { return false };
        let Some(link) = self.agent_links.get(&id).cloned() else { return false };
        let who = link.role.name();
        info!(card = link.card, session = id, for_card, role = who, "closing an idle agent to make room");
        self.stop_agent(&link.card, link.role);
        timeline(&self.store, &link.project, &link.card, now(), "agent", &format!("idle {who} closed to make room for {for_card}; c resumes it"));
        self.notify(&link.project, &[DaemonMsg::Notice {
            text: format!("{}'s idle {who} closed to make room for {for_card}; c resumes it", link.card),
        }]);
        true
    }

    /// Starts waiting Workers while there is room (closing idle ones for them), in queue
    /// order. Runs whenever a slot may have come free or the order may have changed.
    /// A card whose shared worktree is taken (PLAN.md, 23.6) keeps its place and lets the
    /// ones after it go first; one idle a minute in that worktree is closed for it.
    pub(crate) fn pump_queue(&mut self) {
        let _timed = tasktrail_core::metrics::timer("pump_queue");
        let mut changed = false;
        let mut skipped: Vec<(ProjectId, CardId)> = Vec::new();
        loop {
            let order = self.queue_order();
            let Some(&next) = order.iter().find(|&&i| !skipped.contains(&(self.queue[i].project.clone(), self.queue[i].card.clone()))) else { break };
            let (project, card) = (self.queue[next].project.clone(), self.queue[next].card.clone());
            // A card waiting for the same shared worktree is ahead of it: it goes first.
            let sharers = self.sharers(&project, &card);
            if let Some(ahead) = skipped.iter().find(|(p, c)| *p == project && sharers.iter().any(|s| s.id == *c)) {
                let code = sharers.iter().find(|s| s.id == ahead.1).map(|s| s.code().to_string()).unwrap_or_default();
                self.set_waits(&project, &card, Some(crate::shared::Block::Ahead { code }.text()));
                skipped.push((project, card));
                continue;
            }
            // Its CLI is at its usage limit: it waits for the user's answer (switch, or wait
            // for the reset), and starts at the reset (PLAN-30.md, 30.17b).
            let role = self.queue.iter().find(|w| w.project == project && w.card == card).map(|w| w.role);
            let provider = role.and_then(|r| {
                let c = self.projects.get(&project)?.state.cards.get(&card)?;
                Some(c.providers.get(&r).copied().unwrap_or(self.store.global_settings().provider))
            });
            if let Some(limit) = provider.and_then(|p| self.limits.get(&p).map(|l| (p, l.resets_at, l.resets.clone()))) {
                let text = tasktrail_core::model::limit_text(limit.0, limit.1, limit.2.as_deref(), tasktrail_core::model::now());
                self.set_waits(&project, &card, Some(format!("waits: {text} (O switches it)")));
                skipped.push((project, card));
                continue;
            }
            if let Some(block) = self.worktree_block(&project, &card) {
                if let Some(id) = self.idle_holder(&block) {
                    self.close_holder(&id, &card);
                }
                // Closing it may leave uncommitted changes: look again.
                if let Some(block) = self.worktree_block(&project, &card) {
                    self.set_waits(&project, &card, Some(block.text()));
                    skipped.push((project, card));
                    continue;
                }
            }
            if !self.has_free_slot() && !self.close_idle_worker(&card) {
                break;
            }
            let Some(next) = self.queue.iter().position(|w| w.project == project && w.card == card) else { break };
            let w = self.queue.remove(next);
            changed = true;
            match self.start_agent(&w.project, &w.card, w.role, w.cols, w.rows, true) {
                Ok(Started::Session(id)) => {
                    let Some(info) = self.sessions.get(&id).map(|s| s.info.clone()) else { continue };
                    self.broadcast_ui(&DaemonMsg::SessionChanged { info });
                    self.notify(&w.project, &[DaemonMsg::Notice { text: format!("{}'s {} started: a slot came free", w.card, w.role.name()) }]);
                    self.toast(crate::watch::Toast::Finished, &id, "Started: it was waiting for a free slot");
                }
                Ok(Started::Queued(_) | Started::Remaking { .. } | Started::Making | Started::Preparing) => {}
                Err(e) => {
                    let who = w.role.name();
                    warn!(card = w.card, "the queued {who} didn't start: {e:#}");
                    self.put_back(&w);
                    timeline(&self.store, &w.project, &w.card, now(), "agent", &format!("the queued {who} didn't start: {e:#}"));
                    self.notify(&w.project, &[DaemonMsg::Notice { text: format!("{}'s queued {who} didn't start: {e:#}", w.card) }]);
                }
            }
        }
        if changed {
            self.broadcast_queue();
        }
    }

    /// Closes the idle agent holding a shared worktree another card waits for.
    fn close_holder(&mut self, id: &SessionId, for_card: &str) {
        let Some(link) = self.agent_links.get(id).cloned() else { return };
        let who = link.role.name();
        info!(card = link.card, session = id, for_card, role = who, "closing an idle agent in a shared worktree");
        self.stop_agent(&link.card, link.role);
        timeline(&self.store, &link.project, &link.card, now(), "agent", &format!("idle {who} closed: {for_card} waits for the shared worktree; c resumes it"));
        self.notify(&link.project, &[DaemonMsg::Notice {
            text: format!("{}'s idle {who} closed: {for_card} waits for the shared worktree; c resumes it", link.card),
        }]);
    }

    /// The queue as it stands, in order.
    pub(crate) fn queue_list(&self) -> Vec<QueuedAgent> {
        self.queue_order()
            .into_iter()
            .enumerate()
            .map(|(pos, i)| {
                let w = &self.queue[i];
                QueuedAgent { project: w.project.clone(), card: w.card.clone(), role: w.role, position: pos as u32 + 1 }
            })
            .collect()
    }

    /// Every window gets the queue (cards from any project wait in the same one).
    pub(crate) fn broadcast_queue(&mut self) {
        let list = self.queue_list();
        self.broadcast_ui(&DaemonMsg::Queue { list });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(card: &str, seq: u64) -> Waiting {
        Waiting { project: "p".into(), card: card.into(), role: AgentRole::Worker, cols: 80, rows: 24, seq, previous: None }
    }

    #[test]
    fn the_queue_goes_by_priority_then_first_come() {
        let q = vec![w("A", 1), w("B", 2), w("C", 3), w("D", 4)];
        let prio = |x: &Waiting| match x.card.as_str() {
            "C" => Priority::High,
            "A" => Priority::Low,
            _ => Priority::Normal,
        };
        let names: Vec<&str> = order(&q, prio).into_iter().map(|i| q[i].card.as_str()).collect();
        assert_eq!(names, ["C", "B", "D", "A"]);
        let fifo: Vec<&str> = order(&q, |_| Priority::Normal).into_iter().map(|i| q[i].card.as_str()).collect();
        assert_eq!(fifo, ["A", "B", "C", "D"], "all the same priority: first come first served");
    }

    #[test]
    fn the_worker_idle_longest_is_closed_after_the_grace_time() {
        let s = |id: &str, secs: u64| (id.to_string(), Duration::from_secs(secs));
        assert_eq!(pick_idle(&[s("s1", 30), s("s2", 59)], IDLE_GRACE), None, "both just finished");
        assert_eq!(pick_idle(&[s("s1", 300), s("s2", 61), s("s3", 10)], IDLE_GRACE).as_deref(), Some("s1"));
        assert_eq!(pick_idle(&[], IDLE_GRACE), None);
    }
}

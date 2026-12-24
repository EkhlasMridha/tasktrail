//! Keeping card agents honest: an agent that runs but shows no sign of work is "starting",
//! then "no activity" (stalled), not "working"; the time agents spend working is added up
//! on the card for the worklog; worktree folders that went away are flagged; and Windows
//! notifications go out by kind, as the user's settings allow.

use std::time::{Duration, Instant};

use tasktrail_core::model::AgentStatus;
use tasktrail_proto::{DaemonMsg, SessionId};
use tracing::{info, warn};

use crate::state::{Daemon, Event};

/// How often the watchdog looks.
pub(crate) const TICK: Duration = Duration::from_secs(15);
/// An agent started with a prompt shows its first hook event well within this.
pub(crate) const START_LIMIT: Duration = Duration::from_secs(90);
/// A working agent with no hook event for this long may be stuck.
pub(crate) const QUIET_LIMIT: Duration = Duration::from_secs(15 * 60);
/// Worktree folders are checked every this many ticks.
const FOLDER_EVERY: u64 = 4;

/// What a notification is about: each kind can be turned off in the settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Toast {
    NeedsYou,
    Finished,
    Problem,
}

/// Why an agent is stalled, for its tile.
pub(crate) fn stall_reason(status: &AgentStatus, quiet: Duration) -> Option<String> {
    match status {
        AgentStatus::Starting if quiet >= START_LIMIT => Some("the agent hasn't started (no prompt received?)".into()),
        AgentStatus::Working if quiet >= QUIET_LIMIT => Some(format!("no activity for {} min", quiet.as_secs() / 60)),
        _ => None,
    }
}

impl Daemon {
    /// Starts the watchdog's timer; it runs as long as the daemon does.
    pub(crate) fn start_watchdog(&self) {
        let events = self.events.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(TICK);
            tick.tick().await;
            loop {
                tick.tick().await;
                if events.send(Event::Watchdog).await.is_err() {
                    break;
                }
            }
        });
    }

    pub(crate) fn on_watchdog(&mut self) {
        self.watch_ticks += 1;
        // A usage limit on an agent's screen (PLAN-30.md, 30.17b), before it looks stuck.
        self.check_limits_on_screen();
        let stalled: Vec<(SessionId, String)> = self
            .agent_links
            .keys()
            .filter_map(|id| {
                let s = self.sessions.get(id).filter(|s| s.pty.is_some())?;
                stall_reason(&s.info.status, s.last_sign.elapsed()).map(|why| (id.clone(), why))
            })
            .collect();
        for (id, why) in stalled {
            let Some(s) = self.sessions.get_mut(&id) else { continue };
            let old = std::mem::replace(&mut s.info.status, AgentStatus::Stalled);
            s.info.last_event = Some(why.clone());
            let info = s.info.clone();
            warn!(session = id, reason = why, "agent stalled");
            self.agent_time(&id, &old);
            self.broadcast_ui(&DaemonMsg::SessionChanged { info });
            self.on_agent_status(&id);
            self.toast(Toast::Problem, &id, &why);
        }
        self.check_guards();
        self.flush_raw_logs();
        // A Reviewer that has waited for the user long enough gives the browser up.
        self.refresh_browser();
        // Idle Workers past their grace time can make room for waiting ones.
        self.pump_queue();
        // A Reviewer waiting for Commit & log isn't left waiting.
        self.check_review_waits();
        // The times VivaOS didn't take yet.
        self.retry_worklogs();
        if self.watch_ticks % FOLDER_EVERY == 1 {
            let projects: Vec<String> = self.projects.keys().cloned().collect();
            for p in projects {
                self.check_worktrees(&p);
            }
        }
    }

    /// A session's status changed from `old`: working time starts or ends.
    pub(crate) fn agent_time(&mut self, session: &SessionId, old: &AgentStatus) {
        let Some(s) = self.sessions.get_mut(session) else { return };
        let working = s.info.status == AgentStatus::Working;
        if working && s.working_since.is_none() {
            s.working_since = Some(Instant::now());
            return;
        }
        if working || *old != AgentStatus::Working {
            return;
        }
        let Some(since) = s.working_since.take() else { return };
        let secs = since.elapsed().as_secs();
        if secs == 0 {
            return;
        }
        let Some(link) = self.agent_links.get(session).cloned() else { return };
        let store = self.store.clone();
        let Ok(p) = self.project_mut(&link.project) else { return };
        let Some(c) = p.state.cards.get_mut(&link.card) else { return };
        // One given the card on a board without an agent isn't the task's time.
        if c.sessions.iter().any(|s| s.n == link.run && s.guest.is_some()) {
            return;
        }
        c.worked_secs += secs;
        let meta = c.clone();
        if let Err(e) = store.save_card(&link.project, &meta) {
            warn!(card = link.card, "working time not saved: {e:#}");
        }
        self.notify(&link.project, &[DaemonMsg::CardChanged { project: link.project.clone(), card: meta }]);
    }

    /// Flags cards whose worktree folder is gone (and clears the flag when it is back).
    pub(crate) fn check_worktrees(&mut self, project: &str) {
        let _timed = tasktrail_core::metrics::timer("check_worktrees");
        let store = self.store.clone();
        let Ok(p) = self.project_mut(project) else { return };
        let mut changed = Vec::new();
        for c in p.state.cards.values_mut() {
            let Some(ws) = c.workspace.as_mut() else { continue };
            let missing = !std::path::Path::new(&ws.worktree).exists();
            if ws.missing != missing {
                ws.missing = missing;
                if let Err(e) = store.save_card(project, c) {
                    warn!(card = c.id, "not saved: {e:#}");
                }
                changed.push(c.clone());
            }
        }
        for card in changed {
            info!(card = card.id, missing = card.workspace.as_ref().is_some_and(|w| w.missing), "worktree folder checked");
            self.notify(project, &[DaemonMsg::CardChanged { project: project.into(), card }]);
        }
    }

    /// A Windows notification about a session, unless its kind is off or the user is
    /// looking at that session.
    pub(crate) fn toast(&mut self, kind: Toast, session: &SessionId, text: &str) {
        let n = self.store.global_settings().notifications;
        let on = match kind {
            Toast::NeedsYou => n.needs_you,
            Toast::Finished => n.finished,
            Toast::Problem => n.problems,
        };
        if !on {
            return;
        }
        if self.is_watched(session) {
            info!(session, "notification skipped: the user is watching this session");
            return;
        }
        let title = self.sessions.get(session).map(|s| s.info.title.clone()).unwrap_or_default();
        let events = self.events.clone();
        let id = session.clone();
        crate::notify::show(&title, text, move || {
            let _ = events.blocking_send(Event::NotificationClicked { session: id.clone() });
        });
    }
}

pub(crate) use tasktrail_core::model::duration_text;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_agents_are_stalled_only_after_their_limit() {
        assert_eq!(stall_reason(&AgentStatus::Starting, Duration::from_secs(10)), None);
        assert!(stall_reason(&AgentStatus::Starting, START_LIMIT).unwrap().contains("hasn't started"));
        assert_eq!(stall_reason(&AgentStatus::Working, Duration::from_secs(60)), None);
        assert_eq!(stall_reason(&AgentStatus::Working, QUIET_LIMIT).as_deref(), Some("no activity for 15 min"));
        assert_eq!(stall_reason(&AgentStatus::WaitingForInput, QUIET_LIMIT * 4), None, "waiting for the user is not stuck");
        assert_eq!(stall_reason(&AgentStatus::Idle, QUIET_LIMIT * 4), None);
    }

    #[test]
    fn durations_read_in_hours_and_minutes() {
        assert_eq!(duration_text(59), "1m");
        assert_eq!(duration_text(25 * 60), "25m");
        assert_eq!(duration_text(3600), "1h");
        assert_eq!(duration_text(85 * 60 + 1), "1h 26m");
    }
}

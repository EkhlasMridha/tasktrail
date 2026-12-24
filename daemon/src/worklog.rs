//! The task's time in VivaOS (PLAN.md, 42): each time a card reaches Ready to merge, by an
//! agent or by hand and whatever the review did, its VivaOS worklog is set to the task's
//! time. TaskTrail does it itself, so it doesn't depend on a Commit & log run having
//! something to commit. What VivaOS didn't take stays due on the card, and is tried again.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tasktrail_core::model::{duration_text, now, utc_time, CardMeta, WorklogEntry, READY};
use tasktrail_core::settings::Adapter;
use tasktrail_core::tasktime::{BufferTable, TaskTime};
use tasktrail_proto::DaemonMsg;
use tasktrail_vivaos::worklog::{self, How, Logged, TaskLog};
use tasktrail_vivaos::ADAPTER;
use tracing::{info, warn};

use crate::projects::timeline;
use crate::state::{Daemon, Event};
use crate::tracker::TrackerEvent;

/// A card's worklog on its way to VivaOS.
pub(crate) struct Try {
    /// Failed tries so far.
    failed: u32,
    /// When to try again; `None` while one runs.
    next: Option<Instant>,
}

/// How long after the nth failed try the next one is.
fn wait_after(failed: u32) -> Duration {
    Duration::from_secs(60 * match failed {
        0 | 1 => 5,
        2 => 15,
        3 => 30,
        _ => 60,
    })
}

/// The minutes the card's worklog should have, once its task has ended.
fn minutes_of(card: &CardMeta, table: &BufferTable) -> Option<u32> {
    card.ended_at?;
    let total = TaskTime::of(card, table, now())?.total;
    u32::try_from(total / 60).ok().filter(|m| *m > 0)
}

impl Daemon {
    /// Whether TaskTrail itself logs this card's time: a VivaOS task, not a clone.
    fn logs_in_vivaos(&self, project: &str, card: &CardMeta) -> bool {
        let on = self.projects.get(project).is_some_and(|p| p.state.meta.settings.adapter == Adapter::Vivaos);
        on && crate::tasktime::logs_time(card) && card.tracker.as_ref().is_some_and(|t| t.adapter == ADAPTER)
    }

    /// The card reached Ready to merge: its time goes to VivaOS. `false`: it isn't
    /// TaskTrail's to log.
    pub(crate) fn log_task_time(&mut self, project: &str, card: &str) -> bool {
        let Some(meta) = self.projects.get(project).and_then(|p| p.state.cards.get(card)).cloned() else { return false };
        if !self.logs_in_vivaos(project, &meta) {
            return false;
        }
        self.edit_card(project, card, |c| !std::mem::replace(&mut c.worklog_due, true));
        self.put_worklog(project, card);
        self.commit_leftovers(project, &meta);
        true
    }

    fn put_worklog(&mut self, project: &str, card: &str) {
        let key = format!("{project}/{card}");
        // One at a time per card: when it is done, a time that changed meanwhile is put too.
        if self.worklog_tries.get(&key).is_some_and(|t| t.next.is_none()) {
            return;
        }
        let Some(p) = self.projects.get(project) else { return };
        let Some(c) = p.state.cards.get(card) else { return };
        let (Some(minutes), Some(t)) = (minutes_of(c, &p.state.meta.settings.worklog.buffer), c.tracker.clone()) else { return };
        let log = TaskLog {
            item: tasktrail_vivaos::ItemRef { code: t.code.trim().to_uppercase(), project: t.project, id: t.id.unwrap_or_default() },
            minutes,
            note: c.title.chars().take(500).collect(),
            since: utc_time(c.started_at.unwrap_or_default()).chars().take(10).collect(),
            ours: c.worklog.as_ref().map(|w| (w.entry.clone(), w.minutes)),
        };
        let repo = PathBuf::from(&p.state.meta.repo_path);
        let model = self.store.global_settings().models.fetcher;
        let events = self.events.clone();
        let failed = self.worklog_tries.get(&key).map_or(0, |t| t.failed);
        self.worklog_tries.insert(key, Try { failed, next: None });
        info!(project, card, minutes, "the task's time goes to VivaOS");
        let (project, card) = (project.to_string(), card.to_string());
        tokio::task::spawn_blocking(move || {
            let result = worklog::put(|| crate::slim::vivaos_claude(&repo), &repo, &log, &model).map_err(|e| format!("{e:#}"));
            let _ = events.blocking_send(Event::Tracker(TrackerEvent::TimeLogged { project, card, minutes, result }));
        });
    }

    pub(crate) fn on_time_logged(&mut self, project: &str, card: &str, minutes: u32, result: Result<Logged, String>) {
        let key = format!("{project}/{card}");
        let Some(meta) = self.projects.get(project).and_then(|p| p.state.cards.get(card)).cloned() else {
            self.worklog_tries.remove(&key);
            return;
        };
        let code = meta.code().to_string();
        let mins = |m: u32| duration_text(u64::from(m) * 60);
        let done = match result {
            Ok(done) => done,
            Err(e) => {
                let failed = self.worklog_tries.get(&key).map_or(0, |t| t.failed) + 1;
                self.worklog_tries.insert(key, Try { failed, next: Some(Instant::now() + wait_after(failed)) });
                warn!(project, card, failed, "time not logged in VivaOS: {e}");
                // Said once; the next tries are quiet until one works.
                if failed == 1 {
                    timeline(&self.store, project, card, now(), "worklog", &format!("{} not logged in VivaOS yet, it is tried again by itself: {e}", mins(minutes)));
                    self.notify(project, &[DaemonMsg::Notice { text: format!("{code}: time not logged in VivaOS yet (tried again by itself): {e}") }]);
                }
                return;
            }
        };
        self.worklog_tries.remove(&key);
        let text = match done.how {
            How::Added => format!("{} logged in VivaOS", mins(done.minutes)),
            How::Updated(from) => format!("VivaOS worklog updated: {} → {}", mins(from), mins(done.minutes)),
            How::Kept => format!("VivaOS has {} logged already: left as it is", mins(done.total)),
        };
        // The time moved on while this was on its way (a new size, one more round).
        let changed = self.projects.get(project).and_then(|p| minutes_of(&meta, &p.state.meta.settings.worklog.buffer)).is_some_and(|m| m != minutes);
        self.edit_card(project, card, |c| {
            if let (false, Some(entry)) = (done.how == How::Kept, done.entry.clone()) {
                c.worklog = Some(WorklogEntry { entry, minutes: done.minutes });
            }
            c.logged_secs = u64::from(done.total) * 60;
            c.worklog_due = changed;
            true
        });
        timeline(&self.store, project, card, now(), "worklog", &text);
        self.notify(project, &[DaemonMsg::Notice { text: format!("{code}: {text}") }]);
        if changed {
            self.put_worklog(project, card);
        }
    }

    /// Every watchdog tick: the times VivaOS didn't take (also from before a restart).
    pub(crate) fn retry_worklogs(&mut self) {
        let due: Vec<(String, String)> = self
            .projects
            .iter()
            .flat_map(|(p, l)| l.state.cards.values().filter(|c| c.worklog_due && c.ended_at.is_some()).map(move |c| (p.clone(), c.id.clone())))
            .filter(|(p, c)| self.worklog_tries.get(&format!("{p}/{c}")).is_none_or(|t| t.next.is_some_and(|at| at <= Instant::now())))
            .collect();
        for (project, card) in due {
            if self.projects[&project].state.cards.get(&card).is_some_and(|c| self.logs_in_vivaos(&project, c)) {
                self.put_worklog(&project, &card);
            }
        }
    }

    /// A card that came to Ready to merge with changes not committed: Commit & log commits
    /// them, as it did when it still logged the time.
    fn commit_leftovers(&mut self, project: &str, card: &CardMeta) {
        let on = self.projects.get(project).is_some_and(|p| p.state.meta.settings.commit.action().is_some());
        let Some(tree) = card.workspace.as_ref().map(|w| w.worktree.clone()).filter(|_| on) else { return };
        let events = self.events.clone();
        let (project, card) = (project.to_string(), card.id.clone());
        tokio::task::spawn_blocking(move || {
            let dirty = tasktrail_core::proc::git(Path::new(&tree), &["status", "--porcelain"]).is_ok_and(|o| !o.trim().is_empty());
            if dirty {
                let _ = events.blocking_send(Event::Tracker(TrackerEvent::Leftovers { project, card }));
            }
        });
    }

    pub(crate) fn on_leftovers(&mut self, project: &str, card: &str) {
        let still = self.projects.get(project).and_then(|p| p.state.cards.get(card)).is_some_and(|c| c.home_board == READY);
        if !still {
            return;
        }
        if let Err(e) = self.start_commit_log(project, card, 120, 30, "Ready to merge with changes not committed", crate::tasktime::LogTime::NoTime) {
            warn!(card, "commit & log didn't start: {e:#}");
            timeline(&self.store, project, card, now(), "commit-log", &format!("the changes left in the worktree weren't committed: {e:#}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_worklog_is_the_whole_task_once_it_ended() {
        let table = BufferTable::default();
        let mut c = CardMeta { id: "ST-1".into(), started_at: Some(0), logged_secs: 9000, ..Default::default() };
        assert_eq!(minutes_of(&c, &table), None, "it still runs");
        c.ended_at = Some(3600);
        assert_eq!(minutes_of(&c, &table), Some(75), "1 h + the M buffer, whatever was logged");
        assert!(wait_after(1) < wait_after(2) && wait_after(9) == Duration::from_secs(3600));
    }
}

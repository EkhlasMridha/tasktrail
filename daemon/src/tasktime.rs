//! The task's time (PLAN-29, 29.8): its start and end and its waits, kept up to date each
//! time a card changes; the size the agents and the user set; and the time Commit & log
//! is given to log.

use anyhow::{bail, Context, Result};
use tasktrail_core::model::{now, AgentRole, CardMeta};
use tasktrail_core::tasktime::{self, BufferTable, SizeSet, TaskSize, TaskTime};
use tasktrail_proto::{CardId, DaemonMsg};
use tracing::warn;

use crate::projects::timeline;
use crate::state::{ClientId, Daemon};

/// What a Commit & log run is told about time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LogTime {
    /// `--no-time`: commit only.
    NoTime,
    /// `--time 4h00m`: log this much.
    Time(u64),
}

impl LogTime {
    /// The words after the skill's task id.
    pub(crate) fn flag(self) -> String {
        match self {
            LogTime::NoTime => "--no-time".into(),
            LogTime::Time(secs) => format!("--time {}", tasktime::flag_text(secs)),
        }
    }

    /// `TASKTRAIL_LOG_TIME` for a command action: "4h00m", or "0".
    pub(crate) fn env(self) -> String {
        match self {
            LogTime::NoTime => "0".into(),
            LogTime::Time(secs) => tasktime::flag_text(secs),
        }
    }
}

/// The card that logs the time of this card's tracker task: itself when it has the
/// tracker link; a clone never logs (one card logs per VivaOS task).
pub(crate) fn logs_time(card: &CardMeta) -> bool {
    card.tracker.is_some() && card.cloned_from.is_none()
}

/// What a run by hand (`L`) logs: what is left, or nothing.
pub(crate) fn time_left(card: &CardMeta, table: &BufferTable, at: u64) -> LogTime {
    match TaskTime::of(card, table, at) {
        Some(t) if logs_time(card) && t.to_log > 0 => LogTime::Time(t.to_log),
        _ => LogTime::NoTime,
    }
}

impl Daemon {
    /// Brings the cards in `msgs` up to date (start, end, waits) and saves the ones that
    /// changed. Returns the messages with the new copies, and the cards that just reached
    /// Ready to merge.
    pub(crate) fn track_times(&mut self, project: &str, msgs: &[DaemonMsg]) -> (Vec<DaemonMsg>, Vec<CardId>) {
        let at = now();
        let store = self.store.clone();
        let mut ended = Vec::new();
        let Some(p) = self.projects.get_mut(project) else { return (msgs.to_vec(), ended) };
        let table = p.state.meta.settings.worklog.buffer;
        let mut out = Vec::with_capacity(msgs.len());
        for m in msgs {
            let DaemonMsg::CardChanged { card, .. } = m else {
                out.push(m.clone());
                continue;
            };
            let Some(c) = p.state.cards.get_mut(&card.id) else {
                out.push(m.clone());
                continue;
            };
            let t = tasktime::track(c, at);
            if !t.changed {
                out.push(m.clone());
                continue;
            }
            if let Err(e) = store.save_card(project, c) {
                warn!(card = c.id, "time not saved: {e:#}");
            }
            if t.started {
                let first = c.sessions.iter().min_by_key(|s| s.started_at).map(|s| s.role.name()).unwrap_or_else(|| "Work in Progress".into());
                timeline(&store, project, &c.id, c.started_at.unwrap_or(at), "time", &format!("task started ({first})"));
            }
            if t.ended {
                let span = TaskTime::of(c, &table, at).map(|t| tasktime::span_text(t.span)).unwrap_or_default();
                timeline(&store, project, &c.id, at, "time", &format!("task ended (Ready to merge): {span}"));
                ended.push(c.id.clone());
            }
            out.push(DaemonMsg::CardChanged { project: project.into(), card: c.clone() });
        }
        (out, ended)
    }

    /// The card reached Ready to merge: its time goes to VivaOS (worklog.rs). For a project
    /// without the adapter its log action gets the time, if there is any to log and this is
    /// the card that logs it.
    pub(crate) fn on_task_ended(&mut self, project: &str, card: &str) {
        if self.log_task_time(project, card) {
            return;
        }
        let Some(p) = self.projects.get(project) else { return };
        let Some(meta) = p.state.cards.get(card) else { return };
        if p.state.meta.settings.commit.action().is_none() {
            return;
        }
        let LogTime::Time(secs) = time_left(meta, &p.state.meta.settings.worklog.buffer, now()) else {
            // No time to log: what is left uncommitted is still committed, or the next card
            // in a shared worktree would wait for it.
            let meta = meta.clone();
            self.commit_leftovers(project, &meta);
            return;
        };
        if let Err(e) = self.start_commit_log(project, card, 120, 30, "Ready to merge: logging the task's time", LogTime::Time(secs)) {
            warn!(card, "commit & log didn't start for the time: {e:#}");
            timeline(&self.store, project, card, now(), "commit-log", &format!("the time wasn't logged: {e:#}"));
        }
    }

    /// `tasktrail agent size m "why"`.
    pub(crate) fn agent_set_size(&mut self, project: &str, card: &str, role: AgentRole, size: &str, why: &str) -> Result<String> {
        let Some(size) = TaskSize::parse(size) else {
            bail!("Give a size: s, m, l or xl, then why in a few words, like `tasktrail agent size m \"two files, one new message\"`.");
        };
        let current = self.projects.get(project).and_then(|p| p.state.cards.get(card)).with_context(|| format!("the card {card} is gone"))?.size.clone();
        let set = tasktime::agent_size(current.as_ref(), &role, size, why).map_err(anyhow::Error::msg)?;
        if current.as_ref() == Some(&set) {
            return Ok(format!("Noted: the size stays {}.", set.size.label()));
        }
        let text = format!("size {} by the {}{}", set.size.label(), set.by, if set.why.is_empty() { String::new() } else { format!(": {}", set.why) });
        let label = set.size.label();
        self.edit_card(project, card, |c| {
            c.size = Some(set);
            true
        });
        timeline(&self.store, project, card, now(), "time", &text);
        Ok(format!("Noted: the task is size {label}."))
    }

    /// `z` and `b` in the card's time panel, and `tasktrail task logged`.
    pub(crate) fn on_time_message(&mut self, client: ClientId, msg: tasktrail_proto::ClientMsg) {
        use tasktrail_proto::ClientMsg;
        let r: Result<()> = match msg {
            ClientMsg::SetCardSize { project, card, size } => {
                let set = size.map(|size| SizeSet { size, by: "you".into(), why: String::new() });
                let what = match &set {
                    Some(s) => format!("size {} by you", s.size.label()),
                    None => "size cleared".into(),
                };
                match self.edit_card(&project, &card, |c| {
                    c.size = set;
                    true
                }) {
                    Some(_) => {
                        timeline(&self.store, &project, &card, now(), "time", &what);
                        Ok(())
                    }
                    None => Err(anyhow::anyhow!("no card {card}")),
                }
            }
            ClientMsg::SetCardBuffer { project, card, minutes } => {
                let what = match minutes {
                    Some(m) => format!("buffer typed: {}", tasktime::span_text(u64::from(m) * 60)),
                    None => "buffer from the size again".into(),
                };
                match self.edit_card(&project, &card, |c| {
                    c.buffer_override = minutes;
                    true
                }) {
                    Some(_) => {
                        timeline(&self.store, &project, &card, now(), "time", &what);
                        Ok(())
                    }
                    None => Err(anyhow::anyhow!("no card {card}")),
                }
            }
            ClientMsg::AddLogged { project, card, minutes } => self.add_logged(&project, &card, minutes).map(|notes| {
                self.send(client, &DaemonMsg::Notice { text: notes.join("; ") });
            }),
            _ => Ok(()),
        };
        if let Err(e) = r {
            self.send(client, &DaemonMsg::Error { message: format!("{e:#}") });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tasktrail_core::model::Tracker;

    #[test]
    fn only_the_card_with_the_tracker_link_logs() {
        let h = 3600;
        let mut c = CardMeta { id: "TK-0084".into(), started_at: Some(0), ended_at: Some(4 * h), ..Default::default() };
        let table = BufferTable::default();
        assert_eq!(time_left(&c, &table, 0), LogTime::NoTime, "no tracker task");
        c.tracker = Some(Tracker { adapter: "vivaos".into(), code: "TK-0084".into(), project: "Financfy".into(), kind: Default::default(), id: None, fetched_at: None });
        assert_eq!(time_left(&c, &table, 0), LogTime::Time(4 * h + 50 * 60), "4 h + the M buffer, 48 m rounded up");
        c.logged_secs = 10 * h;
        assert_eq!(time_left(&c, &table, 0), LogTime::NoTime, "nothing left to log");
        c.logged_secs = 0;
        c.cloned_from = Some("TT-3".into());
        assert_eq!(time_left(&c, &table, 0), LogTime::NoTime, "a clone never logs");
        assert_eq!(LogTime::Time(4 * h).flag(), "--time 4h00m");
        assert_eq!(LogTime::NoTime.flag(), "--no-time");
        assert_eq!(LogTime::NoTime.env(), "0");
    }
}

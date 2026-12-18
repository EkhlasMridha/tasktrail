//! Agents carry on after the daemon stops (a crash, a restart, the machine going down):
//! each agent records where it is in its work (`tasktrail agent state`), and when the
//! daemon starts again it starts every agent that was running then, in its own
//! conversation, telling the ones that were mid-work what they last recorded.

use std::path::{Path, PathBuf};

use anyhow::Result;
use tasktrail_core::model::{now, AgentRole, AgentStatus, CardStage};
use tracing::{info, warn};

use crate::agents::Started;
use crate::projects::timeline;
use crate::state::Daemon;

/// The terminal size of an agent started again; a window that opens it resizes it.
const COLS: u16 = 120;
const ROWS: u16 = 30;
/// The longest progress note kept.
const STATE_MAX: usize = 4000;

/// Where an agent's progress note is: `worker.state.md` in the card's folder.
pub(crate) fn state_file(card_dir: &Path, role: AgentRole) -> PathBuf {
    let name = tasktrail_core::agent_files::file_name(role);
    card_dir.join(name.replace(".md", ".state.md"))
}

/// The agent's last progress note, if it left one.
pub(crate) fn read_state(card_dir: &Path, role: AgentRole) -> Option<String> {
    let text = std::fs::read_to_string(state_file(card_dir, role)).ok()?;
    Some(text.trim().to_string()).filter(|t| !t.is_empty())
}

/// What an agent that was working is told when it is started again.
pub(crate) fn carry_on_prompt(state: Option<&str>) -> String {
    let last = match state {
        Some(s) => format!("What you last recorded with `tasktrail agent state`:\n\n{s}\n\n"),
        None => "You recorded no progress with `tasktrail agent state` before it stopped.\n\n".to_string(),
    };
    format!(
        "TaskTrail stopped unexpectedly while you were working on this task, and has started you again in the same \
         conversation. {last}Check what is already done (the files, `git status`, your plan or brief), then carry on \
         from where you were. Keep recording your progress as you go."
    )
}

/// Was running when the daemon stopped: its process was open.
fn was_running(status: &AgentStatus) -> bool {
    matches!(status, AgentStatus::Working | AgentStatus::Starting | AgentStatus::Stalled | AgentStatus::WaitingForInput | AgentStatus::Idle | AgentStatus::Queued)
}

/// Was in the middle of its work (not waiting for the user or idle): it is told to carry on.
fn was_working(status: &AgentStatus) -> bool {
    matches!(status, AgentStatus::Working | AgentStatus::Starting | AgentStatus::Stalled)
}

impl Daemon {
    /// The agent's own instructions file in the editor; an empty one is made first, as
    /// empty means TaskTrail's own instructions (the folder's README says how it works).
    pub(crate) fn open_agent_file(&mut self, client: crate::state::ClientId, role: AgentRole) -> Result<()> {
        let data = self.store.data_dir().to_path_buf();
        tasktrail_core::agent_files::ensure(&data)?;
        let path = tasktrail_core::agent_files::path(&data, role);
        if !path.exists() {
            std::fs::write(&path, "")?;
        }
        let editor = self.store.global_settings().editor;
        tasktrail_setup::dev::open_editor(&editor, &path.display().to_string())?;
        let text = match tasktrail_core::agent_files::read(&data, role) {
            Some(_) => format!("{} opened: it is the {}'s job from its next start", path.display(), role.name()),
            None => format!("{} opened: write the {}'s steps there (empty keeps TaskTrail's own; README.md next to it explains)", path.display(), role.name()),
        };
        self.send(client, &tasktrail_proto::DaemonMsg::Notice { text });
        Ok(())
    }

    /// `tasktrail agent state "…"`: the agent's progress, kept in the card's folder (and
    /// on its history) for a later start.
    pub(crate) fn agent_set_state(&mut self, project: &str, card: &str, role: AgentRole, text: &str) -> Result<String> {
        let text = text.trim();
        if text.is_empty() {
            anyhow::bail!("Say where you are, like `tasktrail agent state \"plan written; checking the API next\"`.");
        }
        let text: String = text.chars().take(STATE_MAX).collect();
        let dir = self.store.card_dir(project, card);
        std::fs::create_dir_all(&dir)?;
        tasktrail_core::store::write_atomic(&state_file(&dir, role), format!("{text}\n").as_bytes())?;
        let short: String = text.chars().take(160).collect();
        timeline(&self.store, project, card, now(), "progress", &format!("{}: {short}", role.name()));
        Ok("Noted. If TaskTrail has to start you again, it gives you this back.".into())
    }

    /// At start: the agents that were running when the daemon last stopped start again,
    /// unless the user turned it off. Their projects are opened for it, and stay open
    /// while their agents run. An agent whose card has moved off its board stays stopped.
    /// A Reviewer that was waiting for Commit & log starts in any case: that is the
    /// workflow, not a resume.
    pub(crate) fn resume_after_restart(&mut self) {
        let resume = self.store.global_settings().agents.resume_after_restart;
        for entry in self.store.projects() {
            if self.projects.contains_key(&entry.id) {
                continue;
            }
            let state = match self.store.load(&entry.id) {
                Ok(s) => s,
                Err(e) => {
                    warn!(project = entry.id, "not read for restarting its agents: {e:#}");
                    continue;
                }
            };
            // What was running, read before opening the project marks it interrupted.
            let mut runs: Vec<(String, AgentRole, bool)> = Vec::new();
            if resume {
                for c in state.cards.values() {
                    for a in c.agents.iter().filter(|a| was_running(&a.status)) {
                        runs.push((c.id.clone(), a.role, was_working(&a.status)));
                    }
                }
            }
            let reviews: Vec<String> = state.cards.values().filter(|c| c.waits.as_deref().is_some_and(crate::review::waits_for_commit)).map(|c| c.id.clone()).collect();
            if runs.is_empty() && reviews.is_empty() {
                continue;
            }
            let id = self.adopt(state).state.meta.id.clone();
            for (card, role, working) in runs {
                self.restart_agent(&id, &card, role, working);
            }
            for card in reviews {
                if self.agent_session(&card, AgentRole::Reviewer).is_none() {
                    self.review_after_wait(&id, &card, Some("TaskTrail restarted while the Reviewer waited for Commit & log: the Reviewer starts"));
                }
            }
        }
    }

    fn restart_agent(&mut self, project: &str, card: &str, role: AgentRole, working: bool) {
        let Some(c) = self.projects.get(project).and_then(|p| p.state.cards.get(card)).cloned() else { return };
        let skip = |me: &mut Daemon, why: &str| {
            info!(project, card, role = role.name(), why, "not started again");
            timeline(&me.store, project, card, now(), "agent", &format!("the {} was running when TaskTrail stopped; not started again: {why}", role.name()));
        };
        // Starting it elsewhere would move the card: the user's last move stands.
        if c.home_board != role.board() {
            return skip(self, "the card is on another board now");
        }
        if role == AgentRole::Planner && c.stage != CardStage::Planning {
            return skip(self, "planning is locked once the work has begun (c, then p plans again)");
        }
        let dir = self.store.card_dir(project, card);
        if working {
            self.followups.insert((card.to_string(), role), carry_on_prompt(read_state(&dir, role).as_deref()));
        }
        match self.start_agent(project, card, role, COLS, ROWS, false) {
            Ok(started) => {
                let how = match started {
                    Started::Session(_) => "started again in its own conversation",
                    Started::Queued(_) => "waits for a slot to start again",
                    Started::Remaking { .. } => "starts again once its worktree is made again",
                    Started::Making => "starts again once its worktree is made",
                };
                info!(project, card, role = role.name(), how, "agent after a restart");
                timeline(&self.store, project, card, now(), "agent", &format!("the {} was running when TaskTrail stopped: {how}", role.name()));
            }
            Err(e) => {
                self.followups.remove(&(card.to_string(), role));
                skip(self, &format!("{e:#}"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_progress_note_goes_back_to_the_agent() {
        let dir = std::env::temp_dir().join(format!("tt-state-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(state_file(&dir, AgentRole::Worker), dir.join("worker.state.md"));
        assert!(read_state(&dir, AgentRole::Worker).is_none());
        std::fs::write(state_file(&dir, AgentRole::Worker), "step 2 of 4 done\n").unwrap();
        let p = carry_on_prompt(read_state(&dir, AgentRole::Worker).as_deref());
        assert!(p.contains("step 2 of 4 done") && p.contains("carry on"), "{p}");
        assert!(carry_on_prompt(None).contains("recorded no progress"));
        assert!(was_running(&AgentStatus::WaitingForInput) && !was_working(&AgentStatus::WaitingForInput));
        assert!(!was_running(&AgentStatus::Done) && !was_running(&AgentStatus::Interrupted));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

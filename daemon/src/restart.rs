//! Agents carry on after the daemon stops (a crash, a restart, the machine going down):
//! each agent records where it is in its work (`tasktrail agent state`), and when the
//! daemon starts again it starts every agent that was running then, in its own
//! conversation, telling the ones that were mid-work what they last recorded.

use std::path::{Path, PathBuf};

use anyhow::Result;
use tasktrail_core::model::{now, AgentAction, AgentRole, AgentStatus, CardStage, CheckState};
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

/// How many of an agent's last steps the daemon's own note keeps.
const STEPS_KEPT: usize = 10;

/// Where the daemon's own note on an agent is: `worker.auto-state.md` in the card's folder.
pub(crate) fn auto_state_file(card_dir: &Path, role: AgentRole) -> PathBuf {
    let name = tasktrail_core::agent_files::file_name(role);
    card_dir.join(name.replace(".md", ".auto-state.md"))
}

/// The daemon's own last note on the agent, if it kept one.
pub(crate) fn read_auto_state(card_dir: &Path, role: AgentRole) -> Option<String> {
    let text = std::fs::read_to_string(auto_state_file(card_dir, role)).ok()?;
    Some(text.trim().to_string()).filter(|t| !t.is_empty())
}

/// What the daemon notes of an agent's work from its hooks (PLAN-30, 30.2): its last
/// to-do list and its last steps, so that the agent needn't record them itself.
#[derive(Default, Debug)]
pub(crate) struct AutoNote {
    todos: Option<String>,
    steps: std::collections::VecDeque<String>,
    /// The commands and tools it used, for the source of a review's evidence.
    used: std::collections::VecDeque<String>,
}

/// Commands and tools remembered per session.
const USED_KEPT: usize = 400;

impl AutoNote {
    /// One tool call (a `PreToolUse` payload).
    pub(crate) fn add(&mut self, payload: &serde_json::Value) {
        if let Some(todos) = todo_list(payload) {
            self.todos = Some(todos);
        }
        let input = &payload["tool_input"];
        let used = input["command"].as_str().or_else(|| payload["tool_name"].as_str()).unwrap_or_default();
        if !used.is_empty() && !self.used.iter().any(|u| u == used) {
            if self.used.len() == USED_KEPT {
                self.used.pop_front();
            }
            self.used.push_back(used.to_string());
        }
        if self.steps.len() == STEPS_KEPT {
            self.steps.pop_front();
        }
        self.steps.push_back(crate::hooks::describe_tool(payload));
    }

    /// The commands and tools the session used.
    pub(crate) fn used(&self) -> Vec<String> {
        self.used.iter().cloned().collect()
    }

    /// The note as written to `<role>.auto-state.md`.
    pub(crate) fn text(&self, at: u64) -> String {
        let mut out = format!("TaskTrail's note of your last steps (as of {} UTC).\n", tasktrail_core::model::utc_time(at));
        if let Some(t) = &self.todos {
            out.push_str("\nYour to-do list:\n");
            out.push_str(t);
            out.push('\n');
        }
        out.push_str("\nYour last steps, oldest first:\n");
        for s in &self.steps {
            out.push_str(&format!("- {s}\n"));
        }
        out
    }
}

/// A to-do list tool's input (Claude's `TodoWrite`, opencode's `todowrite`) as lines.
fn todo_list(payload: &serde_json::Value) -> Option<String> {
    let tool = payload["tool_name"].as_str()?;
    if !tool.eq_ignore_ascii_case("todowrite") {
        return None;
    }
    let todos = payload["tool_input"]["todos"].as_array()?;
    let lines: Vec<String> = todos
        .iter()
        .filter_map(|t| {
            let what = t["content"].as_str().or_else(|| t["text"].as_str())?.trim();
            let mark = match t["status"].as_str().unwrap_or("") {
                "completed" | "done" => "[x]",
                "in_progress" => "[~]",
                "cancelled" => "[-]",
                _ => "[ ]",
            };
            Some(format!("- {mark} {}", what.chars().take(200).collect::<String>()))
        })
        .collect();
    Some(lines.join("\n")).filter(|l| !l.is_empty())
}

/// What an agent that was working is told when it is started again: its own note first,
/// then the daemon's.
pub(crate) fn carry_on_prompt(state: Option<&str>, auto: Option<&str>) -> String {
    let own = match state {
        Some(s) => format!("What you last recorded with `tasktrail agent state`:\n\n{s}\n\n"),
        None => "You recorded no progress with `tasktrail agent state` before it stopped.\n\n".to_string(),
    };
    let theirs = auto.map(|a| format!("{a}\n\n")).unwrap_or_default();
    format!(
        "TaskTrail stopped unexpectedly while you were working on this task, and has started you again in the same \
         conversation. {own}{theirs}Check what is already done (the files, `git status`, your plan or brief), then carry on \
         from where you were."
    )
}

impl Daemon {
    /// An agent is about to run a tool: add it to the daemon's note and write the note.
    pub(crate) fn note_step(&mut self, session: &tasktrail_proto::SessionId, payload: &serde_json::Value) {
        let Some(link) = self.agent_links.get(session) else { return };
        let path = auto_state_file(&self.store.card_dir(&link.project, &link.card), link.role);
        let note = self.auto_notes.entry(session.clone()).or_default();
        note.add(payload);
        if let Err(e) = std::fs::write(&path, note.text(now())) {
            warn!(path = %path.display(), "writing the progress note: {e:#}");
        }
    }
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
        // Every agent to resume, across projects, first (PLAN-34 34.3.6 item 3): then the
        // ones that were running start, oldest first, and take their slots as if they had
        // never stopped; then the ones that waited go back in the queue in their old order.
        let order = crate::queue::read_queue_order();
        let seq_of = |project: &str, card: &str, role: AgentRole| order.waiting.iter().find(|e| e.project == project && e.card == card && e.role == role).map(|e| e.seq);
        let mut running: Vec<(u64, String, String, AgentRole, bool)> = Vec::new();
        let mut queued: Vec<(u64, u64, String, String, AgentRole)> = Vec::new();
        let mut reviews: Vec<(String, String)> = Vec::new();
        // What the workflow was in the middle of, with no agent running for it.
        let mut verdicts: Vec<(String, String)> = Vec::new();
        let mut checks: Vec<(String, String)> = Vec::new();
        let mut steps: Vec<(String, String)> = Vec::new();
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
            let mut runs = 0;
            if resume {
                for c in state.cards.values() {
                    // One whose verdict is carried out below is done. A Worker still gets the
                    // checks' failures, if it has its conversation (a new one would start over).
                    let done = |a: &tasktrail_core::model::AgentRecord| c.verdict.as_ref().is_some_and(|v| v.role == a.role && !matches!(v.request, AgentAction::Stay { .. }));
                    for a in c.agents.iter().filter(|a| was_running(&a.status) && (!done(a) || (a.role == state.agent_for(AgentRole::Worker) && crate::agents::resumable(c, a.provider, &a.session_id)))) {
                        runs += 1;
                        if a.status == AgentStatus::Queued {
                            // Not in the saved order (an older daemon's): after those that are,
                            // by when the card's agent record was made.
                            let seq = seq_of(&entry.id, &c.id, a.role).unwrap_or(u64::MAX);
                            queued.push((seq, a.started_at, entry.id.clone(), c.id.clone(), a.role));
                        } else {
                            running.push((a.started_at, entry.id.clone(), c.id.clone(), a.role, was_working(&a.status) && c.verdict.as_ref().is_none_or(|v| v.role != a.role)));
                        }
                    }
                }
            }
            let waiting: Vec<String> = state.cards.values().filter(|c| c.waits.as_deref().is_some_and(crate::review::waits_for_commit)).map(|c| c.id.clone()).collect();
            let on_board = |c: &tasktrail_core::model::CardMeta, role: AgentRole| c.works_here(role);
            // The checks of an approved card run again when its approval is carried out.
            let approving = |c: &tasktrail_core::model::CardMeta| c.verdict.as_ref().is_some_and(|v| v.request == AgentAction::Approve);
            let pending: Vec<String> = state.cards.values().filter(|c| c.verdict.is_some()).map(|c| c.id.clone()).collect();
            let checking: Vec<String> = state.cards.values().filter(|c| c.checks.as_ref().is_some_and(|k| k.state == CheckState::Running) && !approving(c)).map(|c| c.id.clone()).collect();
            let untold: Vec<String> = state.cards.values().filter(|c| c.waits.is_none() && c.next_steps.keys().any(|r| on_board(c, *r))).map(|c| c.id.clone()).collect();
            if runs == 0 && waiting.is_empty() && pending.is_empty() && checking.is_empty() && untold.is_empty() {
                continue;
            }
            let id = self.adopt(state).state.meta.id.clone();
            let with = |cards: Vec<String>| cards.into_iter().map(|c| (id.clone(), c)).collect::<Vec<_>>();
            reviews.extend(with(waiting));
            verdicts.extend(with(pending));
            checks.extend(with(checking));
            steps.extend(with(untold));
        }
        running.sort_by(|a, b| a.0.cmp(&b.0).then(a.2.cmp(&b.2)));
        queued.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then(a.3.cmp(&b.3)));
        for (_, project, card, role, working) in running {
            self.restart_agent(&project, &card, role, working);
        }
        for (_, _, project, card, role) in queued {
            self.restart_agent(&project, &card, role, false);
        }
        for (project, card) in verdicts {
            self.carry_out_after_restart(&project, &card);
        }
        for (project, card) in checks {
            self.rerun_checks(&project, &card);
        }
        // An agent that was to be told something and isn't back by now.
        for (project, card) in steps {
            let Some(c) = self.projects.get(&project).and_then(|p| p.state.cards.get(&card)) else { continue };
            let Some((role, text)) = c.next_steps.iter().find(|(r, _)| c.works_here(**r)).map(|(r, t)| (*r, t.clone())) else { continue };
            let queued = self.queue.iter().any(|w| w.project == project && w.card == card);
            if queued || c.waits.is_some() || self.agent_session(&card, role).is_some() {
                continue;
            }
            timeline(&self.store.clone(), &project, &card, now(), "agent", &format!("TaskTrail stopped before it could give the {} its next step", role.name()));
            let board = c.home_board.clone();
            self.arrive(&project, &card, &board, Some(text), resume);
        }
        for (project, card) in reviews {
            if self.agent_session(&card, self.agent_for(&project, AgentRole::Reviewer)).is_none() {
                self.review_after_wait(&project, &card, Some("TaskTrail restarted while the Reviewer waited for Commit & log: the Reviewer starts"));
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
        if !c.works_here(role) {
            return skip(self, "the card is on another board now");
        }
        if self.job_of(project, card, role) == AgentRole::Planner && c.stage != CardStage::Planning {
            return skip(self, "planning is locked once the work has begun (c, then p plans again)");
        }
        let dir = self.store.card_dir(project, card);
        if working {
            let carry_on = carry_on_prompt(read_state(&dir, role).as_deref(), read_auto_state(&dir, role).as_deref());
            // What it hadn't been told yet comes with it.
            let text = match c.next_steps.get(&role) {
                Some(step) => format!("{carry_on}\n\n{step}"),
                None => carry_on,
            };
            self.followups.insert((card.to_string(), role), text);
        }
        match self.start_agent(project, card, role, COLS, ROWS, false) {
            Ok(started) => {
                let how = match started {
                    Started::Session(_) => "started again in its own conversation",
                    Started::Queued(_) => "waits for a slot to start again",
                    Started::Remaking { .. } => "starts again once its worktree is made again",
                    Started::Making => "starts again once its worktree is made",
                    Started::Preparing => "starts again once its prompt is ready",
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
        let p = carry_on_prompt(read_state(&dir, AgentRole::Worker).as_deref(), None);
        assert!(p.contains("step 2 of 4 done") && p.contains("carry on"), "{p}");
        assert!(carry_on_prompt(None, None).contains("recorded no progress"));
        assert!(was_running(&AgentStatus::WaitingForInput) && !was_working(&AgentStatus::WaitingForInput));
        assert!(!was_running(&AgentStatus::Done) && !was_running(&AgentStatus::Interrupted));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_daemon_notes_the_last_steps_and_the_todo_list() {
        let mut note = AutoNote::default();
        for (tool, input) in [
            ("Read", serde_json::json!({"file_path": "src/main.rs"})),
            ("Edit", serde_json::json!({"file_path": "src/lib.rs"})),
            ("Bash", serde_json::json!({"command": "cargo test\nmore"})),
            ("Grep", serde_json::json!({"pattern": "fn main"})),
            ("Write", serde_json::json!({"file_path": "notes.md"})),
        ] {
            note.add(&serde_json::json!({"tool_name": tool, "tool_input": input}));
        }
        let t = note.text(0);
        assert!(t.contains("- Read: src/main.rs\n- Edit: src/lib.rs\n- Bash: cargo test\n- Grep: fn main\n- Write: notes.md"), "{t}");
        assert!(!t.contains("to-do") && t.contains("1970-01-01 00:00"), "{t}");
        note.add(&serde_json::json!({"tool_name": "TodoWrite", "tool_input": {"todos": [
            {"content": "Add the column", "status": "completed"},
            {"content": "Write the tests", "status": "in_progress"},
            {"content": "Update the docs", "status": "pending"},
        ]}}));
        let t = note.text(0);
        assert!(t.contains("- [x] Add the column\n- [~] Write the tests\n- [ ] Update the docs"), "{t}");
        for i in 0..20 {
            note.add(&serde_json::json!({"tool_name": "Bash", "tool_input": {"command": format!("step {i}")}}));
        }
        assert_eq!(note.steps.len(), STEPS_KEPT);
        assert_eq!(note.steps.back().map(String::as_str), Some("Bash: step 19"));
        assert!(note.text(0).contains("Write the tests"), "the to-do list stays");
    }

    #[test]
    fn a_restart_gives_the_agents_note_then_the_daemons() {
        let dir = std::env::temp_dir().join(format!("tt-auto-state-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(auto_state_file(&dir, AgentRole::Worker), dir.join("worker.auto-state.md"));
        std::fs::write(state_file(&dir, AgentRole::Worker), "tests written, docs next").unwrap();
        let mut note = AutoNote::default();
        note.add(&serde_json::json!({"tool_name": "Bash", "tool_input": {"command": "cargo test"}}));
        std::fs::write(auto_state_file(&dir, AgentRole::Worker), note.text(0)).unwrap();
        let p = carry_on_prompt(read_state(&dir, AgentRole::Worker).as_deref(), read_auto_state(&dir, AgentRole::Worker).as_deref());
        let (own, auto) = (p.find("tests written").unwrap(), p.find("- Bash: cargo test").unwrap());
        assert!(own < auto, "{p}");
        let p = carry_on_prompt(None, read_auto_state(&dir, AgentRole::Worker).as_deref());
        assert!(p.contains("recorded no progress") && p.contains("cargo test"), "{p}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

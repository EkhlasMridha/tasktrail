//! The daemon's side of the agent rules (PLAN.md, 23.3). `tasktrail hook` checks each
//! tool call itself; the daemon writes down what was stopped, tells the user when an agent
//! keeps running into its rules, and stops an agent whose calls aren't being checked.

use std::time::{Duration, Instant};

use tasktrail_core::model::{now, AgentStatus};
use tasktrail_core::rules;
use tasktrail_proto::{DaemonMsg, ProjectId, Provider, RulesFile, RulesView, SessionId};
use tracing::warn;

use crate::projects::timeline;
use crate::state::Daemon;
use crate::watch::Toast;

/// After this many stopped calls in one turn, the user hears of it.
pub(crate) const BLOCKS_TO_TELL: u32 = 3;

/// A Codex agent that shows no hook event in this time runs without TaskTrail's hooks.
const CODEX_HOOKS_WITHIN: Duration = Duration::from_secs(60);

/// For one session: is it under rules, and is the rule check running.
#[derive(Debug, Clone)]
pub(crate) struct GuardWatch {
    pub(crate) on: bool,
    pub(crate) started: Instant,
    /// Any hook event came.
    pub(crate) hooks: bool,
    /// A `PreToolUse` came: the rule check runs.
    pub(crate) checked: bool,
    /// Calls stopped since the agent's turn began.
    pub(crate) blocks: u32,
    /// A tool ran before any rule check came: since when (looked at again after 2 s).
    pub(crate) unchecked_since: Option<Instant>,
}

/// How long a `PostToolUse` waits for its `PreToolUse` before the agent counts as
/// running unchecked.
pub(crate) const LATE_CHECK: Duration = Duration::from_secs(2);

/// Why an agent whose calls aren't being checked is stopped.
pub(crate) const UNCHECKED: &str = "its tools ran without TaskTrail's rule check, so TaskTrail stopped it. \
                            Start it again; if this happens again, the agent CLI isn't running TaskTrail's hooks.";

impl GuardWatch {
    pub(crate) fn new(on: bool) -> GuardWatch {
        GuardWatch { on, started: Instant::now(), hooks: false, checked: false, blocks: 0, unchecked_since: None }
    }

    /// Follows a hook event. `Err`: the agent's calls run without the rule check, so it
    /// has to stop (why, for the user).
    pub(crate) fn on_hook(&mut self, event: &str, blocked: bool) -> Result<(), String> {
        self.hooks = true;
        match event {
            "PreToolUse" => {
                self.checked = true;
                self.unchecked_since = None;
                if blocked {
                    self.blocks += 1;
                }
            }
            "PermissionRequest" if blocked => self.blocks += 1,
            // A tool ran, but its check hasn't come: it may still be on its way (each hook is
            // its own process, and they can arrive out of order). The daemon looks again in
            // 2 s, and stops the agent only if it still hasn't (PLAN-34 34.3.5 item 3).
            "PostToolUse" if self.on && !self.checked => {
                self.unchecked_since.get_or_insert_with(Instant::now);
            }
            "UserPromptSubmit" | "Stop" => self.blocks = 0,
            _ => {}
        }
        Ok(())
    }
}

/// A file's text; one that isn't there is empty.
fn text_of(path: &std::path::Path) -> String {
    std::fs::read(path).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default()
}

impl Daemon {
    /// The rules files for the Rules tab.
    pub(crate) fn rules_view(&self, project: Option<ProjectId>) -> RulesView {
        let data = self.store.data_dir();
        let mut view = RulesView {
            global_path: rules::global_path(data).display().to_string(),
            project_path: project.as_deref().map(|p| rules::project_path(data, p).display().to_string()),
            project,
            ..Default::default()
        };
        let mut errors = vec![];
        match rules::read_global(data) {
            Ok(g) => view.global = g,
            Err(e) => errors.push(format!("{e:#}")),
        }
        if let Some(p) = &view.project {
            match rules::read(&rules::project_path(data, p)) {
                Ok(r) => view.project_rules = r.unwrap_or_default(),
                Err(e) => errors.push(format!("{e:#}")),
            }
        }
        if !errors.is_empty() {
            view.error = Some(errors.join("; "));
        }
        view.problems = view.global.problems().into_iter().chain(view.project_rules.problems()).collect();
        view
    }

    fn rules_file(&self, project: Option<&str>) -> std::path::PathBuf {
        let data = self.store.data_dir();
        project.map_or_else(|| rules::global_path(data), |p| rules::project_path(data, p))
    }

    /// Keeps the files as a window gets to see them now.
    pub(crate) fn note_rules(&mut self, project: Option<&str>) {
        for path in [Some(self.rules_file(None)), project.map(|p| self.rules_file(Some(p)))].into_iter().flatten() {
            let text = text_of(&path);
            self.rules_shown.insert(path, text);
        }
    }

    /// A rules file in the editor. It opens when it doesn't read too: that is when it is
    /// fixed by hand.
    pub(crate) fn open_rules_file(&mut self, client: crate::state::ClientId, project: Option<String>) -> anyhow::Result<()> {
        let path = self.rules_file(project.as_deref());
        if !path.exists() {
            match &project {
                Some(_) => rules::write(&path, &rules::RulesFile::default())?,
                None => rules::read_global(self.store.data_dir()).map(|_| ())?,
            }
            self.note_rules(project.as_deref());
        }
        tasktrail_setup::dev::open_editor(&self.store.global_settings().editor, &path.display().to_string())?;
        let text = format!("{} opened: what you save there counts from each agent's next step", path.display());
        self.send(client, &DaemonMsg::Notice { text });
        Ok(())
    }

    /// Saves a rules file from the Rules tab; every window gets the new rules. A running
    /// agent works under them from its next step.
    pub(crate) fn set_rules(&mut self, client: crate::state::ClientId, project: Option<ProjectId>, file: &RulesFile) -> anyhow::Result<()> {
        let path = self.rules_file(project.as_deref());
        // The window has the file as it was: saving would undo what was changed by hand.
        let shown = self.rules_shown.get(&path);
        if shown.is_some_and(|shown| *shown != text_of(&path)) {
            self.note_rules(project.as_deref());
            let view = self.rules_view(project);
            self.broadcast_ui(&DaemonMsg::Rules(Box::new(view)));
            self.send(client, &DaemonMsg::Notice { text: format!("Not saved: {} was changed outside TaskTrail. It is shown as it is now; make your change again.", path.display()) });
            return Ok(());
        }
        self.save_rules(project, file)
    }

    /// Writes a rules file made from the one on disk.
    pub(crate) fn save_rules(&mut self, project: Option<ProjectId>, file: &RulesFile) -> anyhow::Result<()> {
        rules::write(&self.rules_file(project.as_deref()), file)?;
        self.note_rules(project.as_deref());
        let view = self.rules_view(project.clone());
        self.broadcast_ui(&DaemonMsg::Rules(Box::new(view)));
        // The user's agents may have come or gone: their boards follow.
        let ids: Vec<String> = match project {
            Some(p) => vec![p],
            None => self.projects.keys().cloned().collect(),
        };
        for id in ids {
            self.sync_agent_boards(&id);
        }
        if self.settle_links() {
            self.send_config(None)?;
        }
        Ok(())
    }

    /// A call was stopped by a rule: it goes on the card's timeline, and the user hears of
    /// an agent that keeps running into its rules.
    pub(crate) fn on_blocked(&mut self, session: &SessionId, what: &str) {
        let Some(link) = self.agent_links.get(session).cloned() else { return };
        if self.browser_asked(session, what) {
            return;
        }
        self.count_block(session);
        timeline(&self.store, &link.project, &link.card, now(), "rule", &format!("{} stopped: {what}", link.role.name()));
        let blocks = self.sessions.get(session).map(|s| s.guard.blocks).unwrap_or(0);
        if blocks == BLOCKS_TO_TELL {
            let text = format!("The {} ran into your rules {blocks} times this turn (last: {what})", link.role.name());
            self.toast(Toast::Problem, session, &text);
        }
    }

    /// Stops an agent whose calls aren't checked against its rules.
    pub(crate) fn stop_unchecked(&mut self, session: &SessionId, why: &str) {
        let Some(s) = self.sessions.get_mut(session) else { return };
        if let Some(pty) = s.pty.as_mut() {
            pty.stop();
        }
        s.guard.on = false; // Said once.
        s.info.last_event = Some(format!("Stopped: {why}"));
        let info = s.info.clone();
        warn!(session, why, "agent stopped: its rules aren't checked");
        self.stopped_agents.insert(session.clone());
        self.broadcast_ui(&DaemonMsg::SessionChanged { info });
        if let Some(link) = self.agent_links.get(session).cloned() {
            timeline(&self.store, &link.project, &link.card, now(), "rule", &format!("{} stopped: {why}", link.role.name()));
            self.toast(Toast::Problem, session, &format!("TaskTrail stopped the {}: {why}", link.role.name()));
        }
    }

    /// The watchdog's look at the rule check: a Codex agent that started with a prompt
    /// and sent no hook event runs without TaskTrail's hooks (Codex asks the user to
    /// trust them once).
    pub(crate) fn check_guards(&mut self) {
        let unchecked: Vec<SessionId> = self
            .agent_links
            .keys()
            .filter(|id| {
                self.sessions.get(*id).is_some_and(|s| {
                    s.pty.is_some()
                        && s.guard.on
                        && !s.guard.hooks
                        && s.info.provider == Some(Provider::Codex)
                        && matches!(s.info.status, AgentStatus::Starting | AgentStatus::Stalled)
                        && s.guard.started.elapsed() >= CODEX_HOOKS_WITHIN
                })
            })
            .cloned()
            .collect();
        for id in unchecked {
            self.stop_unchecked(
                &id,
                "Codex ran without TaskTrail's hooks, so your rules weren't checked. \
                 Run `tasktrail codex-hooks` once, trust the hooks there with /hooks, then start the agent again.",
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tool_that_ran_unchecked_stops_the_agent() {
        // A PostToolUse before its PreToolUse waits for it (PLAN-34 34.3.5): the daemon
        // stops the agent only if none came within 2 s.
        let mut g = GuardWatch::new(true);
        assert!(g.on_hook("UserPromptSubmit", false).is_ok());
        assert!(g.on_hook("PostToolUse", false).is_ok());
        assert!(g.unchecked_since.is_some() && !g.checked);
        g.on_hook("PreToolUse", false).unwrap();
        assert!(g.unchecked_since.is_none() && g.checked, "the late check came: nothing stops");
        let mut g = GuardWatch::new(true);
        g.on_hook("PreToolUse", false).unwrap();
        assert!(g.on_hook("PostToolUse", false).is_ok());
        // Without rules nothing is checked, and nothing stops.
        let mut g = GuardWatch::new(false);
        assert!(g.on_hook("PostToolUse", false).is_ok());
    }

    #[test]
    fn blocks_count_per_turn() {
        let mut g = GuardWatch::new(true);
        for _ in 0..3 {
            g.on_hook("PreToolUse", true).unwrap();
        }
        g.on_hook("PreToolUse", false).unwrap();
        assert_eq!(g.blocks, 3);
        g.on_hook("Stop", false).unwrap();
        assert_eq!(g.blocks, 0);
    }
}

//! Card agents (PLAN.md, Steps 3 and 5): the Planner on Planning cards, the Worker in
//! Work in Progress. Each is a Claude session the daemon owns; its status is kept on the
//! card so it shows on the board and can be resumed after the daemon restarts.

use anyhow::{bail, Context, Result};
use tasktrail_core::model::{now, AgentRecord, AgentRole, AgentStatus, CardMeta, CardStage, REVIEW, WIP};
use tasktrail_proto::{CardId, ClientMsg, DaemonMsg, ProjectId, SessionId};
use tracing::{info, warn};

use crate::projects::timeline;
use crate::state::{ClaudeLaunch, ClientId, Daemon, Event, SessionExtra};

/// Which card agent a session is.
#[derive(Debug, Clone)]
pub struct AgentLink {
    pub project: ProjectId,
    pub card: CardId,
    pub role: AgentRole,
}

/// A Worker's turn, as its hooks tell it: what moves its card between Work in Progress
/// and Review.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Turn {
    /// The user sent it a prompt: it works again.
    Started,
    /// It stopped and waits for the user (the `Stop` hook, or a clean exit).
    Finished,
}

impl Daemon {
    pub(crate) fn on_agent_message(&mut self, client: ClientId, msg: ClientMsg) {
        let result = match msg {
            ClientMsg::StartAgent { project, card, role, cols, rows } => {
                self.start_agent(&project, &card, role, cols, rows).map(|id| {
                    let info = self.sessions[&id].info.clone();
                    self.send(client, &DaemonMsg::SessionStarted { info: info.clone() });
                    let others: Vec<ClientId> =
                        self.ui_clients().into_iter().filter(|c| *c != client).collect();
                    self.send_to(&others, &DaemonMsg::SessionChanged { info });
                })
            }
            ClientMsg::SetCardModel { project, card, role, model } => self.set_card_model(&project, &card, role, model),
            ClientMsg::SetCardBrief { project, card, brief } => self.set_card_brief(&project, &card, brief),
            _ => Ok(()),
        };
        if let Err(e) = result {
            self.send(client, &DaemonMsg::Error { message: format!("{e:#}") });
        }
    }

    /// The live session of a card's agent.
    pub(crate) fn agent_session(&self, card: &str, role: AgentRole) -> Option<SessionId> {
        self.agent_links
            .iter()
            .find(|(id, l)| l.card == card && l.role == role && self.sessions.get(*id).is_some_and(|s| s.pty.is_some()))
            .map(|(id, _)| id.clone())
    }

    /// Starts (or resumes) a card's agent; a running one is returned as it is.
    pub(crate) fn start_agent(&mut self, project: &str, card: &str, role: AgentRole, cols: u16, rows: u16) -> Result<SessionId> {
        let stage = self.project_mut(project)?.state.cards.get(card).map(|c| c.stage);
        if role == AgentRole::Planner && stage.is_some_and(|s| s != CardStage::Planning) {
            bail!("planning is locked while {card} is past Planning: the Worker works from the plan as it was");
        }
        if let Some(id) = self.agent_session(card, role) {
            return Ok(id);
        }
        let global = self.store.global_settings();
        let store = self.store.clone();
        let p = self.project_mut(project)?;
        let meta = p.state.cards.get(card).cloned().with_context(|| format!("no card {card}"))?;
        let repo = p.state.meta.repo_path.clone();
        let dir = store.card_dir(project, card);
        let (cwd, prompt) = match role {
            AgentRole::Planner => {
                if meta.stage != CardStage::Planning {
                    bail!("planning is locked while {card} is past Planning: the Worker works from the plan as it was");
                }
                (repo, planner_prompt(&meta, &dir))
            }
            AgentRole::Worker => {
                let Some(ws) = meta.workspace.clone() else {
                    bail!("{card} has no workspace yet: move it to Work in Progress first");
                };
                // The brief is fixed when the Worker first starts (PLAN.md, Step 5).
                let brief = dir.join("brief.md");
                if !brief.exists() {
                    let text = store.read_plan(project, card).unwrap_or_else(|| store.read_story(project, card));
                    let text = if text.trim().is_empty() { meta.title.clone() } else { text };
                    tasktrail_core::store::write_atomic(&brief, text.as_bytes())?;
                }
                let prompt = worker_prompt(&meta, &ws, &brief);
                (ws.worktree.clone(), prompt)
            }
        };
        // The brief goes first, so the agent reads the story with it in mind.
        let prompt = with_brief(meta.brief.as_deref(), global.default_brief_text(), prompt);
        let model = meta.models.get(&role).cloned().unwrap_or_else(|| match role {
            AgentRole::Planner => global.models.planner.clone(),
            AgentRole::Worker => global.models.worker.clone(),
        });
        let previous = meta.agent(role).cloned();
        let resume = previous.as_ref().is_some_and(|a| a.model == model);
        let session_id = match (&previous, resume) {
            (Some(a), true) => a.claude_session_id.clone(),
            _ => uuid::Uuid::new_v4().to_string(),
        };
        let mut args = vec!["--model".to_string(), model.clone(), "--add-dir".into(), dir.display().to_string()];
        if !resume {
            args.push(prompt);
        }
        let title = format!("{card} {} · {}", role.name(), meta.title);
        let extra = SessionExtra {
            env: vec![("TASKTRAIL_CARD".into(), card.to_string())],
            card: Some(card.to_string()),
            role: Some(role),
            claude: Some(ClaudeLaunch { session_id: session_id.clone(), resume, args }),
        };
        let id = self.start_session(None, Some(cwd), title, cols, rows, extra)?;
        self.agent_links.insert(id.clone(), AgentLink { project: project.into(), card: card.into(), role });
        info!(project, card, role = role.name(), session = id, resume, "agent started");

        let record = AgentRecord { role, model, claude_session_id: session_id, status: AgentStatus::Working, started_at: now() };
        let what = if resume { "resumed" } else { "started" };
        timeline(&store, project, card, record.started_at, "agent", &format!("{} {what} ({})", role.name(), record.model));
        self.save_agent(project, card, record)?;
        Ok(id)
    }

    /// The card's own brief; an empty one goes back to the default.
    fn set_card_brief(&mut self, project: &str, card: &str, brief: Option<String>) -> Result<()> {
        let store = self.store.clone();
        let p = self.project_mut(project)?;
        let c = p.state.cards.get_mut(card).with_context(|| format!("no card {card}"))?;
        let brief = brief.map(|b| b.trim().to_string()).filter(|b| !b.is_empty());
        if c.brief == brief {
            return Ok(());
        }
        c.brief = brief;
        c.updated_at = now();
        let meta = c.clone();
        store.save_card(project, &meta)?;
        let what = if meta.brief.is_some() { "agent brief set" } else { "agent brief cleared (the default applies)" };
        timeline(&store, project, card, meta.updated_at, "brief", what);
        self.notify(project, &[DaemonMsg::CardChanged { project: project.into(), card: meta }]);
        Ok(())
    }

    /// Keeps the card's record for the role (one per role) and tells the windows.
    fn save_agent(&mut self, project: &str, card: &str, record: AgentRecord) -> Result<()> {
        let store = self.store.clone();
        let p = self.project_mut(project)?;
        let c = p.state.cards.get_mut(card).with_context(|| format!("no card {card}"))?;
        c.agents.retain(|a| a.role != record.role);
        c.agents.push(record);
        c.agents.sort_by_key(|a| a.role);
        let meta = c.clone();
        store.save_card(project, &meta)?;
        self.notify(project, &[DaemonMsg::CardChanged { project: project.into(), card: meta }]);
        Ok(())
    }

    /// A card agent's session changed status (a hook event or its exit): the card keeps
    /// the status that matters after a restart. A Planner that stops may have a new plan.
    pub(crate) fn on_agent_status(&mut self, session: &SessionId) {
        let (Some(link), Some(s)) = (self.agent_links.get(session).cloned(), self.sessions.get(session)) else { return };
        let stopped_by_us = self.stopped_agents.contains(session);
        let status = match &s.info.status {
            AgentStatus::Exited { .. } if stopped_by_us => AgentStatus::Done,
            AgentStatus::Exited { code: 0 } => AgentStatus::Done,
            AgentStatus::Exited { .. } => AgentStatus::Failed,
            other => other.clone(),
        };
        let stopped = matches!(s.info.status, AgentStatus::Idle | AgentStatus::Exited { .. });
        let Ok(p) = self.project_mut(&link.project) else { return };
        let Some(record) = p.state.cards.get(&link.card).and_then(|c| c.agent(link.role)).cloned() else { return };
        if record.status != status {
            if let Err(e) = self.save_agent(&link.project, &link.card, AgentRecord { status, ..record }) {
                warn!(card = link.card, "agent status not saved: {e:#}");
            }
        }
        if stopped && link.role == AgentRole::Planner {
            self.pick_up_plan(&link.project, &link.card);
        }
    }

    /// Reads the plan the Planner wrote and tells the windows when it changed.
    fn pick_up_plan(&mut self, project: &str, card: &str) {
        let store = self.store.clone();
        let Some(plan) = store.read_plan(project, card) else { return };
        let key = format!("{project}/{card}");
        if self.plans_seen.get(&key) == Some(&plan) {
            return;
        }
        self.plans_seen.insert(key, plan.clone());
        timeline(&store, project, card, now(), "planned", "the Planner wrote the plan");
        self.notify(project, &[DaemonMsg::PlanChanged { project: project.into(), card: card.into(), plan }]);
    }

    /// The card's model for a role; the last model picked becomes the role's default
    /// (PLAN.md, Step 9). `None` goes back to the default.
    fn set_card_model(&mut self, project: &str, card: &str, role: AgentRole, model: Option<String>) -> Result<()> {
        let model = model.map(|m| m.trim().to_string()).filter(|m| !m.is_empty());
        let store = self.store.clone();
        if let Some(m) = &model {
            let mut global = store.global_settings();
            let slot = match role {
                AgentRole::Planner => &mut global.models.planner,
                AgentRole::Worker => &mut global.models.worker,
            };
            if slot != m {
                *slot = m.clone();
                store.save_global_settings(&global)?;
                self.send_config(None)?;
            }
        }
        let p = self.project_mut(project)?;
        let c = p.state.cards.get_mut(card).with_context(|| format!("no card {card}"))?;
        match model {
            Some(m) => c.models.insert(role, m),
            None => c.models.remove(&role),
        };
        let meta = c.clone();
        store.save_card(project, &meta)?;
        self.notify(project, &[DaemonMsg::CardChanged { project: project.into(), card: meta }]);
        Ok(())
    }

    /// Stops a card's running agent; its exit then counts as done, not failed.
    pub(crate) fn stop_agent(&mut self, card: &str, role: AgentRole) {
        if let Some(id) = self.agent_session(card, role) {
            if let Some(pty) = self.sessions.get_mut(&id).and_then(|s| s.pty.as_mut()) {
                info!(card, session = id, role = role.name(), "stopping the agent");
                let _ = pty.killer.kill();
                self.stopped_agents.insert(id);
            }
        }
    }

    /// Moving a card into Work in Progress hands it to the Worker (PLAN.md, Step 5): the
    /// Planner stops (planning is locked) and the Worker starts.
    pub(crate) fn hand_to_worker(&mut self, project: &str, card: &str) {
        self.stop_agent(card, AgentRole::Planner);
        let ready = self.projects.get(project).and_then(|p| p.state.cards.get(card)).is_some_and(|c| {
            c.stage == CardStage::WorkInProgress && c.workspace.is_some() && c.agent(AgentRole::Worker).is_none()
        });
        if !ready {
            return;
        }
        match self.start_agent(project, card, AgentRole::Worker, 120, 30) {
            Ok(id) => {
                let info = self.sessions[&id].info.clone();
                self.broadcast_ui(&DaemonMsg::SessionChanged { info });
            }
            Err(e) => {
                warn!(card, "the Worker didn't start: {e:#}");
                self.notify(project, &[DaemonMsg::Notice { text: format!("{card}: the Worker didn't start: {e:#}") }]);
            }
        }
    }

    /// The Review board follows the Worker (as Vibe Kanban's "In Review"): a card in Work
    /// in Progress whose Worker finished its turn moves to Review, and back when the user
    /// prompts the Worker again. Cards the user put anywhere else stay where they are.
    pub(crate) fn on_worker_turn(&mut self, session: &SessionId, turn: Turn) {
        let Some(link) = self.agent_links.get(session).cloned() else { return };
        if link.role != AgentRole::Worker {
            return;
        }
        let home = self.projects.get(&link.project).and_then(|p| p.state.cards.get(&link.card)).map(|c| c.home_board.clone());
        let (from, to) = match turn {
            Turn::Finished => (WIP, REVIEW),
            Turn::Started => (REVIEW, WIP),
        };
        if home.as_deref() != Some(from) {
            return;
        }
        info!(card = link.card, ?turn, "the Worker's turn moves the card to {to}");
        if let Err(e) = self.move_card(&link.project, &link.card, to, None) {
            warn!(card = link.card, "not moved to {to}: {e:#}");
            return;
        }
        if turn == Turn::Finished && !self.is_watched(session) {
            let title = self.sessions.get(session).map(|s| s.info.title.clone()).unwrap_or_else(|| link.card.clone());
            let events = self.events.clone();
            let id = session.clone();
            crate::notify::show(&title, "The Worker finished: ready for review", move || {
                let _ = events.blocking_send(Event::NotificationClicked { session: id.clone() });
            });
        }
    }

    /// Agents that were running when the daemon last stopped show as Interrupted.
    pub(crate) fn mark_interrupted(&mut self, project: &str) {
        let store = self.store.clone();
        let live: Vec<(CardId, AgentRole)> = self
            .agent_links
            .iter()
            .filter(|(id, l)| l.project == project && self.sessions.get(*id).is_some_and(|s| s.pty.is_some()))
            .map(|(_, l)| (l.card.clone(), l.role))
            .collect();
        let Some(p) = self.projects.get_mut(project) else { return };
        for c in p.state.cards.values_mut() {
            let mut changed = false;
            for a in &mut c.agents {
                let running = matches!(a.status, AgentStatus::Working | AgentStatus::WaitingForInput | AgentStatus::Idle | AgentStatus::Queued);
                if running && !live.contains(&(c.id.clone(), a.role)) {
                    a.status = AgentStatus::Interrupted;
                    changed = true;
                }
            }
            if changed {
                if let Err(e) = store.save_card(project, c) {
                    warn!(card = c.id, "not saved: {e:#}");
                }
            }
        }
    }

    /// The project has a running agent: it stays in memory with no window open.
    pub(crate) fn has_live_agents(&self, project: &str) -> bool {
        self.agent_links
            .iter()
            .any(|(id, l)| l.project == project && self.sessions.get(id).is_some_and(|s| s.pty.is_some()))
    }
}

/// The card's brief (else the default one) before the agent's prompt.
fn with_brief(own: Option<&str>, default: Option<&str>, prompt: String) -> String {
    match own.filter(|b| !b.trim().is_empty()).or(default) {
        Some(b) => format!("{}\n\n---\n\n{prompt}", b.trim()),
        None => prompt,
    }
}

fn planner_prompt(card: &CardMeta, dir: &std::path::Path) -> String {
    let story = dir.join("story.md");
    let plan = dir.join("plan.md");
    format!(
        "You are the Planner for task {id} \"{title}\". The original story is in {story} (leave it unchanged). \
         Rewrite it into a clear plan of what will actually be done: scope, steps, files likely touched, open questions. \
         Read the code to make the plan concrete, but change no code and make no commits. \
         Write the plan as Markdown to {plan}, replacing the whole file each time. \
         Then wait: the user will tell you what to add, drop, split or change, and you update {plan} again.",
        id = card.id,
        title = card.title.replace('"', "'"),
        story = story.display(),
        plan = plan.display(),
    )
}

fn worker_prompt(card: &CardMeta, ws: &tasktrail_core::model::Workspace, brief: &std::path::Path) -> String {
    let mut run = String::new();
    if let Some(url) = ws.url() {
        run = format!(" Its dev server runs on {url} (PORT is set).");
    }
    format!(
        "You are the Worker for task {id} \"{title}\". Your brief is in {brief}: do that work in this worktree, \
         on branch {branch}.{run} Commit your work on this branch with clear messages as you go \
         (TaskTrail tags them with the task id). When you are done, say what you changed and what is left.",
        id = card.id,
        title = card.title.replace('"', "'"),
        brief = brief.display(),
        branch = ws.branch,
    )
}

#[cfg(test)]
mod tests {
    use super::with_brief;

    #[test]
    fn the_brief_comes_before_the_prompt() {
        assert_eq!(with_brief(Some(" Keep the API. "), Some("default"), "Plan it.".into()), "Keep the API.\n\n---\n\nPlan it.");
        assert_eq!(with_brief(Some("  "), Some("Be brief."), "Plan it.".into()), "Be brief.\n\n---\n\nPlan it.");
        assert_eq!(with_brief(None, None, "Plan it.".into()), "Plan it.");
    }
}

//! Switching a card's agent to another CLI at any time (PLAN-30.md, 30.17a): from the
//! board (`o`), the Run agent panel or `tasktrail task switch`. The agent's work is carried
//! over: its next conversation starts with the hand-over (`context::handover`), or, back on
//! a CLI that still has its conversation, resumes it with what happened meanwhile.

use anyhow::{bail, Context, Result};
use tasktrail_core::model::{now, AgentRecord, AgentRole, AgentStatus, CardMeta, CliSwitch, Provider, SwitchReason};
use tasktrail_proto::{DaemonMsg, SessionId};
use tracing::{info, warn};

use crate::projects::timeline;
use crate::state::Daemon;

/// The terminal size an agent started again after a switch opens at.
const COLS: u16 = 120;
const ROWS: u16 = 30;

/// A switch that waits for the running agent's turn to end (decision 22).
#[derive(Debug, Clone)]
pub(crate) struct PendingSwitch {
    pub(crate) provider: Provider,
    pub(crate) model: Option<String>,
    pub(crate) reason: SwitchReason,
}

/// The agent a switch is for when none is named (decision 23): the running one, else the
/// one whose board the card is on, else the last that ran, else the Worker.
pub(crate) fn next_role(meta: &CardMeta, running: &[AgentRole], board_roles: &[AgentRole]) -> AgentRole {
    if let Some(r) = running.first() {
        return *r;
    }
    if let Some(g) = meta.guest_here().filter(|g| !g.done) {
        return g.role;
    }
    if let Some(r) = board_roles.iter().find(|r| r.board() == meta.home_board) {
        return *r;
    }
    meta.sessions.last().map(|s| s.role).unwrap_or(AgentRole::Worker)
}

/// "All agents of this card": every agent that ran on it, and the next one.
pub(crate) fn all_roles(meta: &CardMeta, next: AgentRole) -> Vec<AgentRole> {
    let mut out: Vec<AgentRole> = Vec::new();
    for r in meta.agents.iter().map(|a| a.role).chain(meta.sessions.iter().map(|s| s.role)).chain(std::iter::once(next)) {
        if !out.contains(&r) {
            out.push(r);
        }
    }
    out
}

impl Daemon {
    /// The card's agents that are running now, without one that TaskTrail is stopping.
    fn running_roles(&self, meta: &CardMeta) -> Vec<AgentRole> {
        meta.agent_roles().into_iter().filter(|r| self.agent_session(&meta.id, *r).is_some_and(|id| !self.stopped_agents.contains(&id))).collect()
    }

    /// Switches one agent of a card (or all of them) to `provider`, carrying its work over.
    /// Returns what it did, one line per agent: the board, the panel and the command line
    /// all show it as it is.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn switch_agent(
        &mut self,
        project: &str,
        card: &str,
        role: Option<AgentRole>,
        all: bool,
        provider: Provider,
        model: Option<String>,
        now: bool,
        reason: SwitchReason,
    ) -> Result<String> {
        let meta = self.projects.get(project).and_then(|p| p.state.cards.get(card)).cloned().with_context(|| format!("no card {card}"))?;
        if let Some(problem) = self.providers.as_ref().and_then(|list| list.iter().find(|p| p.provider == provider)).and_then(|p| p.problem.clone()) {
            bail!("{} doesn't run here: {problem}", provider.name());
        }
        let model = model.map(|m| m.trim().to_string()).filter(|m| !m.is_empty());
        if let Some(why) = model.as_deref().and_then(tasktrail_core::settings::model_problem) {
            bail!("the model: {why}");
        }
        let mut board_roles = AgentRole::BUILT_IN.to_vec();
        board_roles.extend(self.custom_agents(project).iter().map(|a| a.role()));
        let next = role.unwrap_or_else(|| next_role(&meta, &self.running_roles(&meta), &board_roles));
        let roles = if all { all_roles(&meta, next) } else { vec![next] };
        let mut lines = Vec::new();
        for r in roles {
            match self.switch_one(project, card, r, provider, model.clone(), now, reason) {
                Ok(line) => lines.push(line),
                Err(e) if all => lines.push(format!("{}: {e:#}", r.name())),
                Err(e) => return Err(e),
            }
        }
        Ok(lines.join("\n"))
    }

    #[allow(clippy::too_many_arguments)]
    fn switch_one(&mut self, project: &str, card: &str, role: AgentRole, provider: Provider, model: Option<String>, now: bool, reason: SwitchReason) -> Result<String> {
        let code = self.projects.get(project).and_then(|p| p.state.cards.get(card)).map(|c| c.code().to_string()).unwrap_or_else(|| card.to_string());
        let who = role.name();
        let session = self.agent_session(card, role);
        if let Some(id) = &session {
            // A second press while the switch waits for the turn's end: at once (decision 22).
            if let Some(p) = self.pending_switches.get(id).cloned() {
                if p.provider == provider {
                    return self.switch_running(project, card, role, id, provider, model.or(p.model), p.reason, true);
                }
            }
        }
        let global = self.store.global_settings();
        let meta = self.projects.get(project).and_then(|p| p.state.cards.get(card)).cloned().with_context(|| format!("no card {card}"))?;
        let current = meta.providers.get(&role).copied().unwrap_or(global.provider);
        let current_model = meta.models.get(&role).cloned().or_else(|| global.default_model(current, role)).unwrap_or_default();
        let new_model = model.clone().or_else(|| global.default_model(provider, role)).unwrap_or_default();
        if current == provider && current_model == new_model {
            bail!("the {who} on {code} is on {} already", describe(provider, &new_model));
        }
        let Some(id) = session else {
            self.apply_switch(project, card, role, provider, model, reason, false)?;
            let queued = self.queue.iter().any(|w| w.project == project && w.card == card && w.role == role);
            let to = describe(provider, &new_model);
            return Ok(if queued {
                format!("The {who} on {code} switched to {to}: it keeps its place in the queue and starts there with the hand-over.")
            } else {
                format!("The {who} on {code} switched to {to}: its next start is there, with the hand-over.")
            });
        };
        let mid_turn = self.sessions.get(&id).is_some_and(|s| matches!(s.info.status, AgentStatus::Working | AgentStatus::Starting));
        if mid_turn && !now {
            self.pending_switches.insert(id.clone(), PendingSwitch { provider, model, reason });
            if let Some(s) = self.sessions.get_mut(&id) {
                s.info.last_event = Some(format!("switches to {} after this turn", provider.name()));
                let info = s.info.clone();
                self.broadcast_ui(&DaemonMsg::SessionChanged { info });
            }
            timeline(&self.store, project, card, tasktrail_core::model::now(), "agent", &format!("{who}: switches from {} to {} after this turn ({})", current.name(), provider.name(), reason.text(current)));
            return Ok(format!("The {who} on {code} is in the middle of a turn: it switches to {} when the turn ends. Switch again (or add --now) to switch at once.", provider.name()));
        }
        self.switch_running(project, card, role, &id, provider, model, reason, mid_turn)
    }

    /// A running agent switches now: its context is written, its terminal closes, and it
    /// starts again on the new CLI once it has ended.
    #[allow(clippy::too_many_arguments)]
    fn switch_running(&mut self, project: &str, card: &str, role: AgentRole, id: &SessionId, provider: Provider, model: Option<String>, reason: SwitchReason, cut_off: bool) -> Result<String> {
        let code = self.projects.get(project).and_then(|p| p.state.cards.get(card)).map(|c| c.code().to_string()).unwrap_or_else(|| card.to_string());
        let cut_off = cut_off && self.sessions.get(id).is_some_and(|s| matches!(s.info.status, AgentStatus::Working | AgentStatus::Starting));
        self.pending_switches.remove(id);
        // The last turn goes into its context file before the terminal closes.
        self.write_context(id);
        self.apply_switch(project, card, role, provider, model, reason, cut_off)?;
        let size = self.sessions.get(id).map(|s| (s.cols(), s.rows())).unwrap_or((COLS, ROWS));
        self.switch_restarts.insert(id.clone(), size);
        self.stop_agent(card, role);
        let cut = if cut_off { ", cutting its turn off (what it wrote stays in the worktree)" } else { "" };
        Ok(format!("The {} on {code} switched to {}{cut}: it starts there now with the hand-over.", role.name(), provider.name()))
    }

    /// The card's role moves to the new CLI and model, and its next start gets the
    /// hand-over. Back to the CLI it came from, it resumes that conversation when it can.
    #[allow(clippy::too_many_arguments)]
    fn apply_switch(&mut self, project: &str, card: &str, role: AgentRole, provider: Provider, model: Option<String>, reason: SwitchReason, cut_off: bool) -> Result<()> {
        let global = self.store.global_settings();
        let default = global.provider;
        let mut said = String::new();
        let changed = self.edit_card(project, card, |c| {
            let from = c.providers.get(&role).copied().unwrap_or(default);
            let from_model = c.models.get(&role).cloned().or_else(|| global.default_model(from, role)).unwrap_or_default();
            let from_session = c.agent(role).filter(|a| a.provider == from).map(|a| a.session_id.clone()).unwrap_or_default();
            let earlier = c.switches.get(&role).cloned();
            let last_session = c.sessions.iter().filter(|s| s.role == role).map(|s| s.n).max();
            if provider == default {
                c.providers.remove(&role);
            } else {
                c.providers.insert(role, provider);
            }
            match &model {
                Some(m) => {
                    c.models.insert(role, m.clone());
                }
                None => {
                    c.models.remove(&role);
                }
            }
            let to_model = c.models.get(&role).cloned().or_else(|| global.default_model(provider, role)).unwrap_or_default();
            // Back to the CLI it came from, on the same model: its conversation there.
            let back = earlier.as_ref().filter(|e| e.from == provider && e.from_model == to_model && !e.from_session.is_empty());
            if let Some(e) = back {
                c.agents.retain(|a| a.role != role);
                c.agents.push(AgentRecord { role, provider, model: to_model.clone(), session_id: e.from_session.clone(), status: AgentStatus::Interrupted, started_at: now() });
                c.agents.sort_by_key(|a| a.role);
            }
            c.switches.insert(role, CliSwitch { from, from_model, from_session, to: provider, reason, at: now(), last_session, cut_off, pending: true });
            said = format!("{}: switched from {} to {} ({})", role.name(), from.name(), provider.name(), reason.text(from));
            c.updated_at = now();
            true
        });
        if changed.is_none() {
            bail!("no card {card}");
        }
        info!(project, card, role = role.name(), to = provider.key(), "agent switched to another CLI");
        timeline(&self.store, project, card, now(), "agent", &said);
        Ok(())
    }

    /// An agent's turn ended: a switch that waited for it happens now.
    pub(crate) fn switch_at_turn_end(&mut self, session: &SessionId) {
        let Some(p) = self.pending_switches.get(session).cloned() else { return };
        let Some(link) = self.agent_links.get(session).cloned() else {
            self.pending_switches.remove(session);
            return;
        };
        if self.agent_session(&link.card, link.role).as_ref() != Some(session) {
            // The turn's end stopped it (the card moved on): the switch is for its next start.
            self.pending_switches.remove(session);
            if let Err(e) = self.apply_switch(&link.project, &link.card, link.role, p.provider, p.model, p.reason, false) {
                warn!(card = link.card, "switch not made: {e:#}");
            }
            return;
        }
        if let Err(e) = self.switch_running(&link.project, &link.card, link.role, session, p.provider, p.model, p.reason, false) {
            warn!(card = link.card, "switch not made: {e:#}");
        }
    }

    /// An agent stopped for a switch has ended: it starts again on its new CLI.
    pub(crate) fn after_switch_exit(&mut self, session: &SessionId) {
        let Some((cols, rows)) = self.switch_restarts.remove(session) else { return };
        let asked = self.restart_asked.remove(session);
        let Some(link) = self.agent_links.get(session).cloned() else { return };
        match self.start_agent(&link.project, &link.card, link.role, cols, rows, false) {
            Ok(crate::agents::Started::Session(id)) => {
                if let Some(info) = self.sessions.get(&id).map(|s| s.info.clone()) {
                    // The one who asked hears that it started, the command line included.
                    if let Some(client) = asked {
                        self.send(client, &DaemonMsg::SessionStarted { info: info.clone() });
                    }
                    self.broadcast_ui(&DaemonMsg::SessionChanged { info });
                }
            }
            Ok(crate::agents::Started::Preparing) => {
                if let Some(p) = self.preparing.get_mut(&(link.project.clone(), link.card.clone(), link.role)) {
                    p.client = asked;
                }
            }
            Ok(_) => {}
            Err(e) => {
                warn!(card = link.card, "the switched agent didn't start: {e:#}");
                timeline(&self.store, &link.project, &link.card, now(), "agent", &format!("the {} didn't start on its new CLI: {e:#}", link.role.name()));
            }
        }
    }
}

fn describe(provider: Provider, model: &str) -> String {
    if model.is_empty() {
        provider.name().to_string()
    } else {
        format!("{} {model}", provider.name())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tasktrail_core::model::SessionRecord;

    fn card() -> CardMeta {
        CardMeta { id: "TT-1".into(), home_board: "review".into(), ..Default::default() }
    }

    fn run(n: u32, role: AgentRole) -> SessionRecord {
        SessionRecord {
            n,
            guest: None,
            role,
            provider: Provider::Claude,
            model: String::new(),
            session_id: String::new(),
            started_at: 0,
            ended_at: Some(1),
            outcome: None,
            last: None,
            resumed: false,
            blocked: 0,
            moves: vec![],
            transcript: None,
            usage: None,
            stats: None,
            start: None,
            round: None,
            instructions: None,
            start_reason: None,
            capabilities: None,
        }
    }

    #[test]
    fn a_switch_is_for_the_running_agent_else_the_cards_next_one() {
        let mut c = card();
        let roles = AgentRole::BUILT_IN.to_vec();
        assert_eq!(next_role(&c, &[AgentRole::Worker], &roles), AgentRole::Worker, "the running one first");
        assert_eq!(next_role(&c, &[], &roles), AgentRole::Reviewer, "the card is on Review");
        c.home_board = "ready".into();
        c.sessions = vec![run(1, AgentRole::Planner), run(2, AgentRole::Worker)];
        assert_eq!(next_role(&c, &[], &roles), AgentRole::Worker, "on a board with no agent: the last that ran");
        assert_eq!(all_roles(&c, AgentRole::Reviewer), vec![AgentRole::Planner, AgentRole::Worker, AgentRole::Reviewer]);
    }
}

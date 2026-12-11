//! Card agents in the client: opening the Planner or Worker, and choosing its model.

use tasktrail_proto::{AgentRole, CardId, CardStage, ClientMsg, SessionInfo};

use super::{App, Dialog, Effect};
use crate::keys::{Key, KeyCode};

/// Offered in the model chooser after the role's default.
pub const MODELS: [&str; 3] = ["opus", "sonnet", "haiku"];

impl App {
    /// The card's live agent sessions, oldest first.
    pub fn agent_sessions(&self, card: &str) -> Vec<&SessionInfo> {
        self.sessions.iter().filter(|s| s.card.as_deref() == Some(card) && s.role.is_some() && s.status.is_running()).collect()
    }

    /// The role a card's agent has now: Planner while planning, Worker after.
    pub fn agent_role(&self, card: &str) -> AgentRole {
        let planning = self.model().and_then(|m| m.cards.get(card)).is_none_or(|c| c.stage == CardStage::Planning);
        if planning {
            AgentRole::Planner
        } else {
            AgentRole::Worker
        }
    }

    /// Opens the card's agent: the running session, or starts / resumes it.
    pub(super) fn open_agent(&mut self, card: CardId) -> Vec<Effect> {
        let role = self.agent_role(&card);
        let running = self.agent_sessions(&card).into_iter().find(|s| s.role == Some(role)).map(|s| s.id.clone());
        if let Some(id) = running {
            return self.open_session(id);
        }
        let Some(project) = self.project_id() else { return vec![] };
        if role == AgentRole::Worker && self.model().and_then(|m| m.cards.get(&card)).is_some_and(|c| c.workspace.is_none()) {
            self.message = Some(format!("{card} has no workspace yet: w picks its branch"));
            return vec![];
        }
        let (cols, rows) = self.term_area;
        self.message = Some(format!("{card}: starting the {}…", role.name()));
        vec![Effect::Send(ClientMsg::StartAgent { project, card, role, cols, rows })]
    }

    /// The default model of a role, as the global settings say.
    pub fn default_model(&self, role: AgentRole) -> Option<String> {
        let models = &self.config.as_ref()?.settings.models;
        Some(match role {
            AgentRole::Planner => models.planner.clone(),
            AgentRole::Worker => models.worker.clone(),
        })
    }

    pub(super) fn pick_model(&mut self, card: CardId) {
        let role = self.agent_role(&card);
        let current = self.model().and_then(|m| m.cards.get(&card)).and_then(|c| c.models.get(&role).cloned());
        let index = current.and_then(|m| MODELS.iter().position(|x| *x == m)).map(|i| i + 1).unwrap_or(0);
        self.dialog = Some(Dialog::PickModel { card, role, index });
    }

    pub(super) fn on_key_model_dialog(&mut self, key: Key) -> Vec<Effect> {
        let Some(Dialog::PickModel { card, role, index }) = &mut self.dialog else { return vec![] };
        match key.code {
            KeyCode::Esc => self.dialog = None,
            KeyCode::Up => *index = index.saturating_sub(1),
            KeyCode::Down => *index = (*index + 1).min(MODELS.len()),
            KeyCode::Enter => {
                let (card, role, index) = (card.clone(), *role, *index);
                self.dialog = None;
                let Some(project) = self.project_id() else { return vec![] };
                let model = index.checked_sub(1).map(|i| MODELS[i].to_string());
                let what = model.clone().unwrap_or_else(|| "the default model".into());
                self.message = Some(format!("{card}: the {} uses {what} from its next start", role.name()));
                return vec![Effect::Send(ClientMsg::SetCardModel { project, card, role, model })];
            }
            _ => {}
        }
        vec![]
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::open_app;
    use super::*;

    fn sent(effects: &[Effect]) -> Vec<&ClientMsg> {
        effects.iter().filter_map(|e| if let Effect::Send(m) = e { Some(m) } else { None }).collect()
    }

    #[test]
    fn c_starts_the_planner_then_opens_it() {
        let (mut app, _) = open_app(&["a"]);
        let card = app.selected_card().unwrap();
        let effects = app.on_key(Key::plain(KeyCode::Char('c')));
        assert!(matches!(sent(&effects)[..], [ClientMsg::StartAgent { role: AgentRole::Planner, .. }]), "{effects:?}");

        // Running now: c opens it instead of starting another.
        app.on_daemon(tasktrail_proto::DaemonMsg::SessionChanged {
            info: SessionInfo {
                id: "s1".into(),
                title: "a".into(),
                status: tasktrail_proto::AgentStatus::Working,
                last_event: None,
                claude_session_id: None,
                card: Some(card.clone()),
                role: Some(AgentRole::Planner),
            },
        });
        assert_eq!(app.columns()[0].cards[0].agent, Some((AgentRole::Planner, tasktrail_proto::AgentStatus::Working)));
        let effects = app.on_key(Key::plain(KeyCode::Char('c')));
        assert!(matches!(sent(&effects)[..], [ClientMsg::Attach { .. }, ..]), "{effects:?}");
    }

    #[test]
    fn the_model_chooser_sets_the_cards_model() {
        let (mut app, _) = open_app(&["a"]);
        app.on_key(Key::plain(KeyCode::Enter));
        app.on_key(Key::plain(KeyCode::Char('M')));
        app.on_key(Key::plain(KeyCode::Down));
        app.on_key(Key::plain(KeyCode::Down));
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        let [ClientMsg::SetCardModel { role, model, .. }] = sent(&effects)[..] else { panic!("{effects:?}") };
        assert_eq!((*role, model.as_deref()), (AgentRole::Planner, Some("sonnet")));
    }
}

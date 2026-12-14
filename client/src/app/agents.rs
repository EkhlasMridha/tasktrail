//! Card agents in the client: the Run agent panel (role, model and brief in one place),
//! opening a running agent, and the brief templates kept in the global settings.

use tasktrail_proto::{AgentRole, BriefTemplate, CardId, CardStage, ClientMsg, SessionInfo};

use super::busy::Until;
use super::{App, Dialog, Effect};
use crate::keys::{Key, KeyCode, Mods};
use crate::text::{TextArea, TextInput};

/// Offered in the model chooser after the role's default.
pub const MODELS: [&str; 3] = ["opus", "sonnet", "haiku"];

/// The Run agent panel's fields, top to bottom.
pub const PANEL_MODEL: usize = 0;
pub const PANEL_TEMPLATE: usize = 1;
pub const PANEL_BRIEF: usize = 2;

/// Starting a card's agent (`c`) or editing its brief (`p`): who runs, on which model,
/// and the brief its first prompt starts with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentForm {
    pub card: CardId,
    pub role: AgentRole,
    pub field: usize,
    /// 0 is the role's default, then [`MODELS`].
    pub model: usize,
    /// The saved brief the text came from; `None` once the text is the card's own.
    pub template: Option<String>,
    pub brief: TextArea,
    /// Naming the brief to save it as a template.
    pub naming: Option<TextInput>,
    /// Delete was pressed once on the template.
    pub confirm_delete: bool,
    /// Why the agent can't start now (the brief can still be saved).
    pub blocked: Option<String>,
    /// As the panel opened, to send only what changed.
    model0: usize,
    brief0: String,
}

impl AgentForm {
    pub const RUN: Key = Key { code: KeyCode::Char('r'), mods: Mods { ctrl: true, alt: false, shift: false } };
    pub const SAVE: Key = Key { code: KeyCode::Char('s'), mods: Mods { ctrl: true, alt: false, shift: false } };
    pub const SAVE_TEMPLATE: Key = Key { code: KeyCode::Char('t'), mods: Mods { ctrl: true, alt: false, shift: false } };
    pub const DEFAULT: Key = Key { code: KeyCode::Char('d'), mods: Mods { ctrl: true, alt: false, shift: false } };

    pub fn model_name(&self) -> Option<&'static str> {
        self.model.checked_sub(1).map(|i| MODELS[i])
    }
}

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

    /// `c`: the card's running agent, else the Run agent panel.
    pub(super) fn agent_key(&mut self, card: CardId) -> Vec<Effect> {
        let role = self.agent_role(&card);
        if let Some(id) = self.agent_sessions(&card).into_iter().find(|s| s.role == Some(role)).map(|s| s.id.clone()) {
            return self.open_session(id);
        }
        self.open_agent_panel(card, PANEL_MODEL)
    }

    /// The saved briefs.
    pub fn brief_templates(&self) -> &[BriefTemplate] {
        self.config.as_ref().map(|c| c.settings.briefs.as_slice()).unwrap_or_default()
    }

    pub fn default_brief(&self) -> Option<&str> {
        self.config.as_ref().and_then(|c| c.settings.default_brief.as_deref())
    }

    /// Opens the Run agent panel on `field` (the brief for `p`).
    pub(super) fn open_agent_panel(&mut self, card: CardId, field: usize) -> Vec<Effect> {
        let Some(meta) = self.model().and_then(|m| m.cards.get(&card)).cloned() else { return vec![] };
        let role = self.agent_role(&card);
        let model = meta.models.get(&role).and_then(|m| MODELS.iter().position(|x| x == m)).map_or(0, |i| i + 1);
        let blocked = match role {
            AgentRole::Worker if meta.workspace.is_none() => Some("no workspace yet: w picks its branch first".to_string()),
            _ => None,
        };
        // The card's own brief, else the default one.
        let (text, template) = match meta.brief.clone().filter(|b| !b.trim().is_empty()) {
            Some(own) => {
                let from = self.brief_templates().iter().find(|t| t.text == own).map(|t| t.name.clone());
                (own, from)
            }
            None => match self.default_brief().and_then(|d| self.brief_templates().iter().find(|t| t.name == d)) {
                Some(t) => (t.text.clone(), Some(t.name.clone())),
                None => (String::new(), None),
            },
        };
        self.dialog = Some(Dialog::Agent(Box::new(AgentForm {
            card,
            role,
            field,
            model,
            template,
            brief: TextArea::new(&text),
            naming: None,
            confirm_delete: false,
            blocked,
            model0: model,
            brief0: meta.brief.unwrap_or_default(),
        })));
        if self.config.is_none() {
            return vec![Effect::Send(ClientMsg::GetConfig)];
        }
        vec![]
    }

    pub(super) fn on_key_agent_panel(&mut self, key: Key) -> Vec<Effect> {
        let templates: Vec<BriefTemplate> = self.brief_templates().to_vec();
        let Some(Dialog::Agent(f)) = self.dialog.as_mut() else { return vec![] };
        if let Some(name) = &mut f.naming {
            match key.code {
                KeyCode::Esc => f.naming = None,
                KeyCode::Enter => {
                    let name = name.text().trim().to_string();
                    if name.is_empty() {
                        return vec![];
                    }
                    let text = f.brief.text().trim().to_string();
                    f.naming = None;
                    f.template = Some(name.clone());
                    return self.edit_templates(|briefs, _| match briefs.iter_mut().find(|b| b.name.eq_ignore_ascii_case(&name)) {
                        Some(b) => b.text = text,
                        None => briefs.push(BriefTemplate { name, text }),
                    });
                }
                _ => {
                    name.on_key(&key);
                }
            }
            return vec![];
        }
        if key.code != KeyCode::Delete {
            f.confirm_delete = false;
        }
        match key {
            k if k == AgentForm::RUN => return self.finish_agent_panel(true),
            k if k == AgentForm::SAVE => return self.finish_agent_panel(false),
            k if k == AgentForm::SAVE_TEMPLATE => {
                if f.brief.text().trim().is_empty() {
                    self.message = Some("write the brief first, then save it as a template".into());
                    return vec![];
                }
                f.naming = Some(TextInput::new(f.template.as_deref().unwrap_or("")));
                return vec![];
            }
            k if k == AgentForm::DEFAULT => {
                let Some(name) = f.template.clone() else {
                    self.message = Some("choose a saved brief first (← → on Template)".into());
                    return vec![];
                };
                return self.edit_templates(|_, default| *default = if default.as_deref() == Some(name.as_str()) { None } else { Some(name) });
            }
            _ => {}
        }
        let choices = templates.len() + 1;
        match key.code {
            KeyCode::Esc => self.dialog = None,
            KeyCode::Tab => f.field = (f.field + 1) % 3,
            KeyCode::BackTab => f.field = (f.field + 2) % 3,
            KeyCode::Enter if f.field != PANEL_BRIEF => return self.finish_agent_panel(true),
            KeyCode::Up if f.field != PANEL_BRIEF => f.field = f.field.saturating_sub(1),
            KeyCode::Down if f.field != PANEL_BRIEF => f.field += 1,
            KeyCode::Left | KeyCode::Right if f.field == PANEL_MODEL => {
                let d = if key.code == KeyCode::Left { MODELS.len() } else { 1 };
                f.model = (f.model + d) % (MODELS.len() + 1);
            }
            KeyCode::Left | KeyCode::Right if f.field == PANEL_TEMPLATE => {
                // (own brief), then each saved one; choosing one puts its text in.
                let at = f.template.as_ref().and_then(|n| templates.iter().position(|t| t.name == *n)).map_or(0, |i| i + 1);
                let next = if key.code == KeyCode::Left { (at + choices - 1) % choices } else { (at + 1) % choices };
                match next.checked_sub(1).and_then(|i| templates.get(i)) {
                    Some(t) => {
                        f.template = Some(t.name.clone());
                        f.brief = TextArea::new(&t.text);
                    }
                    None => {
                        f.template = None;
                        f.brief = TextArea::new(&f.brief0);
                    }
                }
            }
            KeyCode::Delete if f.field == PANEL_TEMPLATE => {
                let Some(name) = f.template.clone() else { return vec![] };
                if !f.confirm_delete {
                    f.confirm_delete = true;
                    self.message = Some(format!("Delete again to remove the saved brief \"{name}\" (cards keep their own text)"));
                    return vec![];
                }
                f.confirm_delete = false;
                f.template = None;
                self.message = Some(format!("Removed the saved brief \"{name}\""));
                return self.edit_templates(|briefs, default| {
                    briefs.retain(|b| b.name != name);
                    if default.as_deref() == Some(name.as_str()) {
                        *default = None;
                    }
                });
            }
            // Edited: it is the card's own brief now.
            _ if f.field == PANEL_BRIEF
                && f.brief.on_key(&key)
                && f.template.as_ref().is_some_and(|n| templates.iter().find(|t| t.name == *n).is_none_or(|t| t.text != f.brief.text())) =>
            {
                f.template = None;
            }
            _ => {}
        }
        vec![]
    }

    /// Changes the saved briefs (and the default) in the global settings.
    fn edit_templates(&mut self, change: impl FnOnce(&mut Vec<BriefTemplate>, &mut Option<String>)) -> Vec<Effect> {
        let Some(config) = self.config.as_mut() else {
            self.message = Some("the settings haven't loaded yet: try again in a moment".into());
            return vec![];
        };
        let mut settings = config.settings.clone();
        change(&mut settings.briefs, &mut settings.default_brief);
        if let Some(p) = settings.problems().into_iter().next() {
            self.message = Some(p);
            return vec![];
        }
        // Shown at once; the daemon's Config confirms it.
        config.settings = settings.clone();
        vec![Effect::Send(ClientMsg::SetGlobalSettings { settings: Box::new(settings) })]
    }

    /// Saves what changed in the panel and, with `run`, starts the agent.
    fn finish_agent_panel(&mut self, run: bool) -> Vec<Effect> {
        let Some(Dialog::Agent(f)) = &self.dialog else { return vec![] };
        let Some(project) = self.project_id() else { return vec![] };
        if run {
            if let Some(why) = &f.blocked {
                self.message = Some(format!("The {} can't start: {why}", f.role.name()));
                return vec![];
            }
        }
        let f = f.clone();
        let mut out = Vec::new();
        if f.model != f.model0 {
            out.push(Effect::Send(ClientMsg::SetCardModel { project: project.clone(), card: f.card.clone(), role: f.role, model: f.model_name().map(str::to_string) }));
        }
        // The default brief, untouched, stays the default (it follows later changes).
        let text = f.brief.text().trim().to_string();
        let default_text = self.default_brief().and_then(|d| self.brief_templates().iter().find(|t| t.name == d)).map(|t| t.text.trim().to_string());
        let own = if f.brief0.trim().is_empty() && default_text.as_deref() == Some(text.as_str()) { String::new() } else { text };
        if own != f.brief0.trim() {
            out.push(Effect::Send(ClientMsg::SetCardBrief { project: project.clone(), card: f.card.clone(), brief: (!own.is_empty()).then_some(own) }));
        }
        self.dialog = None;
        if run {
            let (cols, rows) = self.term_area;
            self.focus = Some(f.card.clone());
            self.set_busy(&f.card, format!("starting the {}…", f.role.name()), Until::Session);
            out.push(Effect::Send(ClientMsg::StartAgent { project, card: f.card, role: f.role, cols, rows }));
        } else {
            self.message = Some(format!("{}: brief saved; the {} starts with it", f.card, f.role.name()));
        }
        out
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
        // c opens the Run agent panel; Enter runs it.
        app.on_key(Key::plain(KeyCode::Char('c')));
        assert!(matches!(&app.dialog, Some(Dialog::Agent(f)) if f.role == AgentRole::Planner));
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        assert!(matches!(sent(&effects)[..], [ClientMsg::StartAgent { role: AgentRole::Planner, .. }]), "{effects:?}");
        assert_eq!(app.columns()[0].cards[0].busy.as_deref(), Some("starting the Planner…"), "on the tile, not the status bar");
        assert!(app.message.is_none());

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
        assert!(app.columns()[0].cards[0].busy.is_none(), "started: the tile shows the agent now");
        let effects = app.on_key(Key::plain(KeyCode::Char('c')));
        assert!(matches!(sent(&effects)[..], [ClientMsg::Attach { .. }, ..]), "{effects:?}");
    }

    fn config(app: &mut App, briefs: &[(&str, &str)], default: Option<&str>) {
        let settings = tasktrail_proto::GlobalSettings {
            briefs: briefs.iter().map(|(n, t)| BriefTemplate { name: n.to_string(), text: t.to_string() }).collect(),
            default_brief: default.map(str::to_string),
            ..Default::default()
        };
        app.on_daemon(tasktrail_proto::DaemonMsg::Config { settings, groups: Default::default(), profiles: vec![] });
    }

    fn panel(app: &App) -> &AgentForm {
        let Some(Dialog::Agent(f)) = &app.dialog else { panic!("{:?}", app.dialog) };
        f
    }

    #[test]
    fn the_panel_sets_model_and_brief_then_runs() {
        let (mut app, _) = open_app(&["a"]);
        config(&mut app, &[("Careful", "Read the tests first.")], None);
        app.on_key(Key::plain(KeyCode::Char('p')));
        assert_eq!(panel(&app).field, PANEL_BRIEF, "p goes straight to the brief");
        app.on_paste("Keep the API.".into());
        app.on_key(Key::plain(KeyCode::Tab)); // model
        app.on_key(Key::plain(KeyCode::Right)); // opus
        let effects = app.on_key(AgentForm::RUN);
        let msgs = sent(&effects);
        assert!(matches!(msgs[0], ClientMsg::SetCardModel { model: Some(m), .. } if m == "opus"), "{msgs:?}");
        assert!(matches!(msgs[1], ClientMsg::SetCardBrief { brief: Some(b), .. } if b == "Keep the API."), "{msgs:?}");
        assert!(matches!(msgs[2], ClientMsg::StartAgent { .. }), "{msgs:?}");

        // A saved brief fills the text; Ctrl+S saves without running.
        app.on_key(Key::plain(KeyCode::Char('p')));
        app.on_key(Key::plain(KeyCode::BackTab)); // template
        app.on_key(Key::plain(KeyCode::Right));
        assert_eq!((panel(&app).template.as_deref(), panel(&app).brief.text()), (Some("Careful"), "Read the tests first.".to_string()));
        let effects = app.on_key(AgentForm::SAVE);
        assert!(matches!(sent(&effects)[..], [ClientMsg::SetCardBrief { brief: Some(b), .. }] if b == "Read the tests first."), "{effects:?}");
        assert!(app.dialog.is_none());
    }

    #[test]
    fn briefs_become_templates_and_a_default() {
        let (mut app, _) = open_app(&["a"]);
        config(&mut app, &[], None);
        app.on_key(Key::plain(KeyCode::Char('p')));
        app.on_paste("Small commits.".into());
        app.on_key(AgentForm::SAVE_TEMPLATE);
        app.on_paste("Tidy".into());
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        let [ClientMsg::SetGlobalSettings { settings }] = sent(&effects)[..] else { panic!("{effects:?}") };
        assert_eq!(settings.briefs, vec![BriefTemplate { name: "Tidy".into(), text: "Small commits.".into() }]);
        let effects = app.on_key(AgentForm::DEFAULT);
        let [ClientMsg::SetGlobalSettings { settings }] = sent(&effects)[..] else { panic!("{effects:?}") };
        assert_eq!(settings.default_brief.as_deref(), Some("Tidy"));
        app.on_key(Key::plain(KeyCode::Esc));

        // A card without its own brief opens with the default; running keeps it the default.
        app.on_key(Key::plain(KeyCode::Char('c')));
        assert_eq!(panel(&app).brief.text(), "Small commits.");
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        assert!(matches!(sent(&effects)[..], [ClientMsg::StartAgent { .. }]), "{effects:?}");

        // Delete twice removes it, and the default with it.
        app.on_key(Key::plain(KeyCode::Char('p')));
        app.on_key(Key::plain(KeyCode::BackTab));
        assert!(app.on_key(Key::plain(KeyCode::Delete)).is_empty());
        let effects = app.on_key(Key::plain(KeyCode::Delete));
        let [ClientMsg::SetGlobalSettings { settings }] = sent(&effects)[..] else { panic!("{effects:?}") };
        assert!(settings.briefs.is_empty() && settings.default_brief.is_none());
    }

    #[test]
    fn a_worker_without_a_workspace_cant_run() {
        let (mut app, mut p) = open_app(&["a"]);
        let card = app.selected_card().unwrap();
        p.cards.get_mut(&card).unwrap().stage = CardStage::WorkInProgress;
        app.on_daemon(tasktrail_proto::DaemonMsg::CardChanged { project: "p".into(), card: p.cards[&card].clone() });
        app.on_key(Key::plain(KeyCode::Char('c')));
        assert_eq!(panel(&app).role, AgentRole::Worker);
        assert!(app.on_key(Key::plain(KeyCode::Enter)).is_empty());
        assert!(app.message.as_deref().unwrap().contains("no workspace"));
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

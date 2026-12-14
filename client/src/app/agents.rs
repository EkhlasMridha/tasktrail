//! Card agents in the client: the Run agent panel (role, provider, model and brief in one
//! place), opening a running agent, and the brief templates kept in the global settings.

use tasktrail_proto::{AgentRole, BriefTemplate, CardId, CardMeta, CardStage, ClientMsg, Provider, ProviderInfo, SessionInfo};

use super::busy::Until;
use super::{App, Dialog, Effect};
use crate::keys::{Key, KeyCode, Mods};
use crate::text::{TextArea, TextInput};

/// Claude's model aliases, offered until the daemon says what is installed.
pub const MODELS: [&str; 3] = ["opus", "sonnet", "haiku"];

/// The Run agent panel's fields, top to bottom.
pub const PANEL_PROVIDER: usize = 0;
pub const PANEL_MODEL: usize = 1;
pub const PANEL_TEMPLATE: usize = 2;
pub const PANEL_BRIEF: usize = 3;
const PANEL_FIELDS: usize = 4;

/// Starting a card's agent (`c`) or editing its brief (`p`): who runs, with which CLI and
/// model, and the brief its first prompt starts with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentForm {
    pub card: CardId,
    pub role: AgentRole,
    pub field: usize,
    /// The CLI that runs it (PLAN.md, section 19).
    pub provider: Provider,
    /// The model; empty: the provider's default.
    pub model: TextInput,
    /// What was typed on the Model row: ← → go through the provider's models that
    /// contain it.
    pub query: String,
    /// The saved brief the text came from; `None` once the text is the card's own.
    pub template: Option<String>,
    pub brief: TextArea,
    /// Naming the brief to save it as a template.
    pub naming: Option<TextInput>,
    /// Delete was pressed once on the template.
    pub confirm_delete: bool,
    /// Why the agent can't start now, whatever the provider (the brief can still be saved).
    pub blocked: Option<String>,
    /// As the panel opened, to send only what changed.
    provider0: Provider,
    model0: String,
    brief0: String,
}

impl AgentForm {
    pub const RUN: Key = Key { code: KeyCode::Char('r'), mods: Mods { ctrl: true, alt: false, shift: false } };
    pub const SAVE: Key = Key { code: KeyCode::Char('s'), mods: Mods { ctrl: true, alt: false, shift: false } };
    pub const SAVE_TEMPLATE: Key = Key { code: KeyCode::Char('t'), mods: Mods { ctrl: true, alt: false, shift: false } };
    pub const DEFAULT: Key = Key { code: KeyCode::Char('d'), mods: Mods { ctrl: true, alt: false, shift: false } };

    /// The model asked for; `None`: the provider's default.
    pub fn model_name(&self) -> Option<String> {
        Some(self.model.text().trim().to_string()).filter(|m| !m.is_empty())
    }
}

/// What starting the card's agent will do with its earlier session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunKind {
    /// No earlier session.
    New,
    /// Same CLI and model: it continues where it was.
    Resume,
    /// An earlier session on another CLI or model: a new one starts.
    Fresh(Provider),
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
        self.open_agent_panel(card, PANEL_PROVIDER)
    }

    /// The saved briefs.
    pub fn brief_templates(&self) -> &[BriefTemplate] {
        self.config.as_ref().map(|c| c.settings.briefs.as_slice()).unwrap_or_default()
    }

    pub fn default_brief(&self) -> Option<&str> {
        self.config.as_ref().and_then(|c| c.settings.default_brief.as_deref())
    }

    /// The provider that runs the card's agent for the role: the card's own, else the
    /// default one.
    pub fn card_provider(&self, card: &CardMeta, role: AgentRole) -> Provider {
        card.providers.get(&role).copied().unwrap_or_else(|| self.default_provider())
    }

    pub fn default_provider(&self) -> Provider {
        self.config.as_ref().map(|c| c.settings.provider).unwrap_or_default()
    }

    /// The installed CLI, once the daemon checked.
    pub fn provider_info(&self, provider: Provider) -> Option<&ProviderInfo> {
        self.providers.as_ref()?.iter().find(|p| p.provider == provider)
    }

    /// Models to offer for a provider (Claude's aliases until the daemon answers).
    pub fn model_choices(&self, provider: Provider) -> Vec<String> {
        match self.provider_info(provider) {
            Some(info) => info.models.clone(),
            None if provider == Provider::Claude => MODELS.iter().map(|m| m.to_string()).collect(),
            None => vec![],
        }
    }

    /// Why a provider can't run (not installed); `None` while unknown or when it runs.
    pub fn provider_problem(&self, provider: Provider) -> Option<String> {
        self.provider_info(provider).and_then(|i| i.problem.clone())
    }

    /// Asks the daemon which CLIs are installed: once, and again (in the background)
    /// while one is missing, so a CLI installed meanwhile shows up without a restart.
    fn want_providers(&self) -> Vec<Effect> {
        match &self.providers {
            None => vec![Effect::Send(ClientMsg::ListProviders { refresh: false })],
            Some(list) if list.iter().any(|p| !p.installed()) => vec![Effect::Send(ClientMsg::ListProviders { refresh: true })],
            Some(_) => vec![],
        }
    }

    /// What `c` will do with the card's earlier session for the panel's choice.
    pub fn run_kind(&self, f: &AgentForm) -> RunKind {
        let Some(prev) = self.model().and_then(|m| m.cards.get(&f.card)).and_then(|c| c.agent(f.role)) else { return RunKind::New };
        let model = f.model_name().or_else(|| self.default_model(f.provider, f.role)).unwrap_or_default();
        if prev.provider == f.provider && prev.model == model && !prev.session_id.is_empty() {
            RunKind::Resume
        } else {
            RunKind::Fresh(prev.provider)
        }
    }

    /// Opens the Run agent panel on `field` (the brief for `p`).
    pub(super) fn open_agent_panel(&mut self, card: CardId, field: usize) -> Vec<Effect> {
        let Some(meta) = self.model().and_then(|m| m.cards.get(&card)).cloned() else { return vec![] };
        let role = self.agent_role(&card);
        let provider = self.card_provider(&meta, role);
        let model = meta.models.get(&role).cloned().unwrap_or_default();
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
            provider,
            model: TextInput::new(&model),
            query: String::new(),
            template,
            brief: TextArea::new(&text),
            naming: None,
            confirm_delete: false,
            blocked,
            provider0: provider,
            model0: model,
            brief0: meta.brief.unwrap_or_default(),
        })));
        let mut out = self.want_providers();
        if self.config.is_none() {
            out.push(Effect::Send(ClientMsg::GetConfig));
        }
        out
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
            KeyCode::Tab => f.field = (f.field + 1) % PANEL_FIELDS,
            KeyCode::BackTab => f.field = (f.field + PANEL_FIELDS - 1) % PANEL_FIELDS,
            KeyCode::Enter if f.field != PANEL_BRIEF => return self.finish_agent_panel(true),
            KeyCode::Up if f.field != PANEL_BRIEF => f.field = f.field.saturating_sub(1),
            KeyCode::Down if f.field != PANEL_BRIEF => f.field += 1,
            KeyCode::Left | KeyCode::Right if f.field == PANEL_PROVIDER => {
                let back = key.code == KeyCode::Left;
                let provider = f.provider.cycle(back);
                // Back on the card's own provider: its own model; else that one's default.
                let model = if provider == f.provider0 { f.model0.clone() } else { String::new() };
                let Some(Dialog::Agent(f)) = self.dialog.as_mut() else { return vec![] };
                f.provider = provider;
                f.model = TextInput::new(&model);
                f.query.clear();
            }
            KeyCode::Left | KeyCode::Right if f.field == PANEL_MODEL => {
                let back = key.code == KeyCode::Left;
                let (provider, query, now) = (f.provider, f.query.to_lowercase(), f.model.text());
                // Without a query: the default first, then every model; with one: its matches.
                let mut list: Vec<String> = if query.is_empty() { vec![String::new()] } else { vec![] };
                list.extend(self.model_choices(provider).into_iter().filter(|m| m.to_lowercase().contains(&query)));
                let Some(Dialog::Agent(f)) = self.dialog.as_mut() else { return vec![] };
                if list.is_empty() {
                    self.message = Some(match query.is_empty() {
                        true => format!("{} has no model list: type the model's name, or leave it empty for its default", provider.name()),
                        false => format!("no {} model contains \"{query}\": the typed name is used as it is", provider.name()),
                    });
                    return vec![];
                }
                let at = list.iter().position(|m| *m == now);
                let next = match (at, back) {
                    (None, false) => 0,
                    (None, true) => list.len() - 1,
                    (Some(i), false) => (i + 1) % list.len(),
                    (Some(i), true) => (i + list.len() - 1) % list.len(),
                };
                f.model = TextInput::new(&list[next]);
            }
            // Typing on the Model row: a name, and what ← → search for.
            _ if f.field == PANEL_MODEL => {
                if f.model.on_key(&key) {
                    f.query = f.model.text().trim().to_string();
                }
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
            let why = f.blocked.clone().or_else(|| self.provider_problem(f.provider).map(|p| format!("{} is {p}", f.provider.name())));
            if let Some(why) = why {
                self.message = Some(format!("The {} can't start: {why}", f.role.name()));
                return vec![];
            }
        }
        let f = f.clone();
        let mut out = Vec::new();
        // The provider first: changing it clears the card's model, which comes next.
        if f.provider != f.provider0 {
            // The default provider stays "the default", so the card follows the settings.
            let provider = Some(f.provider).filter(|p| *p != self.default_provider());
            out.push(Effect::Send(ClientMsg::SetCardProvider { project: project.clone(), card: f.card.clone(), role: f.role, provider }));
        }
        let model = f.model_name();
        if f.provider != f.provider0 && model.is_some() || f.provider == f.provider0 && model.as_deref().unwrap_or("") != f.model0.trim() {
            out.push(Effect::Send(ClientMsg::SetCardModel { project: project.clone(), card: f.card.clone(), role: f.role, model }));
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

    /// The default model of a provider's role, as the global settings say; `None`: the
    /// CLI's own default (or the settings haven't come yet).
    pub fn default_model(&self, provider: Provider, role: AgentRole) -> Option<String> {
        self.config.as_ref()?.settings.default_model(provider, role)
    }

    /// `M`: the models of the card's provider for its role. With no list (Codex), the Run
    /// agent panel opens on its Model row instead, where a name can be typed.
    pub(super) fn pick_model(&mut self, card: CardId) -> Vec<Effect> {
        let role = self.agent_role(&card);
        let Some(meta) = self.model().and_then(|m| m.cards.get(&card)).cloned() else { return vec![] };
        let provider = self.card_provider(&meta, role);
        let options = self.model_choices(provider);
        if options.is_empty() {
            return self.open_agent_panel(card, PANEL_MODEL);
        }
        let current = meta.models.get(&role).cloned();
        let index = current.and_then(|m| options.iter().position(|x| *x == m)).map(|i| i + 1).unwrap_or(0);
        self.dialog = Some(Dialog::PickModel { card, role, provider, options, index });
        self.want_providers()
    }

    pub(super) fn on_key_model_dialog(&mut self, key: Key) -> Vec<Effect> {
        let Some(Dialog::PickModel { card, role, options, index, .. }) = &mut self.dialog else { return vec![] };
        match key.code {
            KeyCode::Esc => self.dialog = None,
            KeyCode::Up => *index = index.saturating_sub(1),
            KeyCode::Down => *index = (*index + 1).min(options.len()),
            KeyCode::Enter => {
                let (card, role) = (card.clone(), *role);
                let model = index.checked_sub(1).and_then(|i| options.get(i)).cloned();
                self.dialog = None;
                let Some(project) = self.project_id() else { return vec![] };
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
                agent_session_id: None,
                provider: None,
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
        app.on_key(Key::plain(KeyCode::Tab)); // provider
        app.on_key(Key::plain(KeyCode::Down)); // model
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

    fn providers(app: &mut App, codex_missing: bool) {
        let info = |provider, models: &[&str], problem: Option<&str>| ProviderInfo {
            provider,
            version: Some("1.0".into()),
            problem: problem.map(str::to_string),
            models: models.iter().map(|m| m.to_string()).collect(),
        };
        let list = vec![
            info(Provider::Claude, &MODELS, None),
            info(Provider::Opencode, &["anthropic/claude-sonnet-5-5", "openai/gpt-6", "opencode-go/glm-5.4"], None),
            info(Provider::Codex, &[], codex_missing.then_some("not installed: the `codex` command was not found")),
        ];
        app.on_daemon(tasktrail_proto::DaemonMsg::Providers { list });
    }

    #[test]
    fn the_panel_picks_a_provider_and_searches_its_models() {
        let (mut app, _) = open_app(&["a"]);
        let effects = app.on_key(Key::plain(KeyCode::Char('c')));
        assert!(sent(&effects).iter().any(|m| matches!(m, ClientMsg::ListProviders { refresh: false })), "asks once what is installed");
        providers(&mut app, false);
        assert_eq!((panel(&app).field, panel(&app).provider), (PANEL_PROVIDER, Provider::Claude));
        app.on_key(Key::plain(KeyCode::Right)); // opencode
        assert_eq!(panel(&app).provider, Provider::Opencode);
        app.on_key(Key::plain(KeyCode::Down)); // model
        // Typing searches; → takes the first match.
        for ch in "gpt".chars() {
            app.on_key(Key::plain(KeyCode::Char(ch)));
        }
        app.on_key(Key::plain(KeyCode::Right));
        assert_eq!(panel(&app).model.text(), "openai/gpt-6");
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        let msgs = sent(&effects);
        assert!(matches!(msgs[0], ClientMsg::SetCardProvider { provider: Some(Provider::Opencode), .. }), "{msgs:?}");
        assert!(matches!(msgs[1], ClientMsg::SetCardModel { model: Some(m), .. } if m == "openai/gpt-6"), "{msgs:?}");
        assert!(matches!(msgs[2], ClientMsg::StartAgent { .. }), "{msgs:?}");
    }

    #[test]
    fn a_missing_cli_cant_run_and_codex_takes_a_typed_model() {
        let (mut app, _) = open_app(&["a"]);
        app.on_key(Key::plain(KeyCode::Char('c')));
        providers(&mut app, true);
        app.on_key(Key::plain(KeyCode::Left)); // Codex (← from Claude wraps)
        assert_eq!(panel(&app).provider, Provider::Codex);
        assert!(app.on_key(Key::plain(KeyCode::Enter)).is_empty());
        assert!(app.message.as_deref().unwrap().contains("not installed"), "{:?}", app.message);

        providers(&mut app, false);
        app.on_key(Key::plain(KeyCode::Down));
        for ch in "gpt-5".chars() {
            app.on_key(Key::plain(KeyCode::Char(ch)));
        }
        let effects = app.on_key(AgentForm::RUN);
        let msgs = sent(&effects);
        assert!(matches!(msgs[0], ClientMsg::SetCardProvider { provider: Some(Provider::Codex), .. }), "{msgs:?}");
        assert!(matches!(msgs[1], ClientMsg::SetCardModel { model: Some(m), .. } if m == "gpt-5"), "{msgs:?}");
    }

    #[test]
    fn going_back_to_the_default_provider_clears_the_cards_choice() {
        let (mut app, mut p) = open_app(&["a"]);
        let card = app.selected_card().unwrap();
        p.cards.get_mut(&card).unwrap().providers.insert(AgentRole::Planner, Provider::Opencode);
        app.on_daemon(tasktrail_proto::DaemonMsg::CardChanged { project: "p".into(), card: p.cards[&card].clone() });
        app.on_key(Key::plain(KeyCode::Char('c')));
        assert_eq!(panel(&app).provider, Provider::Opencode, "the card's own");
        app.on_key(Key::plain(KeyCode::Left)); // Claude, the default
        let effects = app.on_key(AgentForm::SAVE);
        assert!(matches!(sent(&effects)[..], [ClientMsg::SetCardProvider { provider: None, .. }]), "{effects:?}");
    }

    #[test]
    fn the_model_chooser_lists_the_cards_provider() {
        let (mut app, mut p) = open_app(&["a"]);
        providers(&mut app, false);
        let card = app.selected_card().unwrap();
        p.cards.get_mut(&card).unwrap().providers.insert(AgentRole::Planner, Provider::Opencode);
        app.on_daemon(tasktrail_proto::DaemonMsg::CardChanged { project: "p".into(), card: p.cards[&card].clone() });
        app.on_key(Key::plain(KeyCode::Enter));
        app.on_key(Key::plain(KeyCode::Char('M')));
        assert!(matches!(&app.dialog, Some(Dialog::PickModel { provider: Provider::Opencode, options, .. }) if options.len() == 3));
        app.on_key(Key::plain(KeyCode::Esc));
        // Codex has no list: M opens the panel on its Model row, to type one.
        p.cards.get_mut(&card).unwrap().providers.insert(AgentRole::Planner, Provider::Codex);
        app.on_daemon(tasktrail_proto::DaemonMsg::CardChanged { project: "p".into(), card: p.cards[&card].clone() });
        app.on_key(Key::plain(KeyCode::Char('M')));
        assert_eq!(panel(&app).field, PANEL_MODEL);
    }
}

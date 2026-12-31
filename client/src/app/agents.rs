//! Card agents in the client: the Run agent panel (role, provider, model and the card's
//! prompt in one place), opening a running agent, and the prompt templates kept in the
//! global settings.
//!
//! A card's prompt is one text with `{{card.template}}`, `{{card.story}}` and more in it
//! (PLAN.md, section 58): saved on a card with a story, the card shows as ready.

use tasktrail_core::prompt;
use tasktrail_proto::{AgentRole, CardId, CardMeta, CardStage, ClientMsg, GlobalSettings, PromptTemplate, Provider, ProviderInfo, SessionInfo, TaskKind, TemplateKind};

use super::busy::Until;
use super::{App, Dialog, Effect};
use crate::keys::{Key, KeyCode, Mods};
use crate::prompt_box::PromptBox;
use crate::text::{TextArea, TextInput};

/// The Run agent panel's fields, top to bottom.
pub const PANEL_PROVIDER: usize = 0;
pub const PANEL_MODEL: usize = 1;
pub const PANEL_EFFORT: usize = 2;
pub const PANEL_PROMPT: usize = 3;
/// What `{{card.template}}` stands for.
pub const PANEL_TEMPLATE: usize = 4;
const PANEL_FIELDS: usize = 5;

/// The template editor's fields.
pub const EDIT_NAME: usize = 0;
pub const EDIT_KIND: usize = 1;
pub const EDIT_TEXT: usize = 2;

/// Starting a card's agent (`c`) or preparing its prompt (`p`): who runs, with which CLI
/// and model, and the prompt it starts with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentForm {
    pub card: CardId,
    pub role: AgentRole,
    /// Story or issue: which templates fit.
    pub kind: TaskKind,
    pub field: usize,
    /// The CLI that runs it (PLAN.md, section 19).
    pub provider: Provider,
    /// The model; empty: the provider's default.
    pub model: TextInput,
    /// What was typed on the Model row: ← → go through the provider's models that
    /// contain it.
    pub query: String,
    /// How hard the model thinks, for this card only; empty: as the settings say.
    pub effort: String,
    /// The template `{{card.template}}` stands for; `None`: none chosen.
    pub template: Option<String>,
    pub prompt: PromptBox,
    /// The prompt as the agent gets it (Ctrl+P), over the panel.
    pub preview: Option<Preview>,
    /// The earlier prompt ↑ brought into the box: which one, and its text.
    recalled: Option<(usize, String)>,
    /// A template being written or changed (Ctrl+T, Ctrl+E).
    pub editor: Option<TemplateEditor>,
    /// Delete was pressed once on the template.
    pub confirm_delete: bool,
    /// Why the agent can't start now, whatever the provider (the prompt can still be saved).
    pub blocked: Option<String>,
    /// As the panel opened, to send only what changed.
    provider0: Provider,
    model0: String,
    effort0: String,
    prompt0: String,
    template0: Option<String>,
    ready0: bool,
}

/// The prompt with everything filled in; `text` is `None` until the daemon answers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Preview {
    pub text: Option<TextArea>,
    /// The first row shown; the drawing code keeps it within the text.
    pub scroll: std::cell::Cell<usize>,
}

/// Writing a prompt template, in the Run agent panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateEditor {
    /// The template being changed; `None`: a new one.
    pub original: Option<String>,
    pub name: TextInput,
    pub kind: TemplateKind,
    pub text: PromptBox,
    pub field: usize,
}

impl AgentForm {
    pub const RUN: Key = Key { code: KeyCode::Char('r'), mods: Mods { ctrl: true, alt: false, shift: false } };
    pub const SAVE: Key = Key { code: KeyCode::Char('s'), mods: Mods { ctrl: true, alt: false, shift: false } };
    pub const NEW_TEMPLATE: Key = Key { code: KeyCode::Char('t'), mods: Mods { ctrl: true, alt: false, shift: false } };
    pub const EDIT_TEMPLATE: Key = Key { code: KeyCode::Char('e'), mods: Mods { ctrl: true, alt: false, shift: false } };
    pub const PREVIEW: Key = Key { code: KeyCode::Char('p'), mods: Mods { ctrl: true, alt: false, shift: false } };
    pub const DEFAULT: Key = Key { code: KeyCode::Char('d'), mods: Mods { ctrl: true, alt: false, shift: false } };

    /// The box being typed in: the prompt, or a template's text.
    pub(super) fn typed_box(&mut self) -> Option<&mut PromptBox> {
        match &mut self.editor {
            Some(e) => (e.field == EDIT_TEXT).then_some(&mut e.text),
            None => (self.field == PANEL_PROMPT).then_some(&mut self.prompt),
        }
    }

    /// Whether the list of variables is open.
    pub fn suggesting(&self) -> bool {
        match &self.editor {
            Some(e) => e.field == EDIT_TEXT && !e.text.suggestions().is_empty(),
            None => self.field == PANEL_PROMPT && !self.prompt.suggestions().is_empty(),
        }
    }

    /// Whether the prompt is as the card has it.
    pub fn prompt_unchanged(&self) -> bool {
        self.prompt.saved_text() == self.prompt0 && self.template == self.template0
    }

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

    /// The role a card's agent has now: Planner while planning, Reviewer in Review, the
    /// user's agent on its board, Worker otherwise.
    pub fn agent_role(&self, card: &str) -> AgentRole {
        let model = self.model();
        let meta = model.and_then(|m| m.cards.get(card));
        match meta {
            None => AgentRole::Planner,
            Some(c) if c.guest_here().is_some_and(|g| !g.done) => c.guest_here().expect("checked").role,
            Some(c) if c.stage == CardStage::Planning => AgentRole::Planner,
            Some(c) if c.home_board == tasktrail_core::model::REVIEW => AgentRole::Reviewer,
            Some(c) => model
                .and_then(|m| m.boards.iter().find(|b| b.id == c.home_board))
                .and_then(|b| AgentRole::of_kind(&b.kind))
                .filter(|r| r.is_custom())
                .unwrap_or(AgentRole::Worker),
        }
    }

    /// The place of the card's Worker in the queue (1: next), in the open project.
    pub fn queue_position(&self, card: &str) -> Option<u32> {
        let project = self.model()?.meta.id.as_str();
        self.queue.iter().find(|q| q.project == project && q.card == card).map(|q| q.position)
    }

    /// `!`: normal → high → low → normal. A waiting Worker moves in the queue at once.
    pub(super) fn cycle_priority(&mut self, card: CardId) -> Vec<Effect> {
        let Some(m) = self.model() else { return Vec::new() };
        let Some(c) = m.cards.get(&card) else { return Vec::new() };
        let project = m.meta.id.clone();
        let priority = c.priority.next();
        let waits = if self.queue_position(&card).is_some() { " · its waiting Worker moves in the queue" } else { "" };
        self.message = Some(format!("{card}: {} priority{waits}", priority.label()));
        vec![Effect::Send(ClientMsg::SetCardPriority { project, card, priority })]
    }

    /// `g` on a card: its review gate, from the project's to enforce, warn and back.
    pub(super) fn cycle_gate(&mut self, card: CardId) -> Vec<Effect> {
        let Some(m) = self.model() else { return Vec::new() };
        let Some(c) = m.cards.get(&card) else { return Vec::new() };
        let (project, default) = (m.meta.id.clone(), m.meta.settings.review_gate);
        let gate = tasktrail_core::review::next_gate(c.review_gate);
        self.message = Some(format!("{card}: review gate {}", tasktrail_core::review::gate_label(gate, default)));
        vec![Effect::Send(ClientMsg::SetCardGate { project, card, gate })]
    }

    /// `z` on a card: the next size (29.8), from the current one or M.
    pub(super) fn cycle_size(&mut self, card: CardId) -> Vec<Effect> {
        let Some(m) = self.model() else { return Vec::new() };
        let Some(c) = m.cards.get(&card) else { return Vec::new() };
        let project = m.meta.id.clone();
        let size = c.size.as_ref().map(|s| s.size).unwrap_or_default().next();
        self.message = Some(format!("{card}: size {} (yours; agents won't change it)", size.label()));
        vec![Effect::Send(ClientMsg::SetCardSize { project, card, size: Some(size) })]
    }

    /// `b` on a card: type its buffer in minutes.
    pub(super) fn open_buffer(&mut self, card: CardId) -> Vec<Effect> {
        let Some(m) = self.model() else { return Vec::new() };
        let Some(c) = m.cards.get(&card) else { return Vec::new() };
        let current = c.buffer_override.map(|b| b.to_string()).unwrap_or_default();
        self.dialog = Some(Dialog::Input {
            purpose: super::InputPurpose::Buffer(card),
            title: "Buffer in minutes (empty uses the size's table)".into(),
            input: TextInput::new(&current),
        });
        Vec::new()
    }

    /// The prompt templates.
    pub fn templates(&self) -> &[PromptTemplate] {
        self.config.as_ref().map(|c| c.settings.templates.as_slice()).unwrap_or_default()
    }

    /// The templates offered for a kind of card.
    pub fn templates_for(&self, kind: TaskKind) -> Vec<&PromptTemplate> {
        self.templates().iter().filter(|t| t.kind.fits(kind)).collect()
    }

    /// The default template's name for a kind of card.
    pub fn default_template(&self, kind: TaskKind) -> Option<&str> {
        self.config.as_ref()?.settings.default_template(kind)
    }

    /// The card's prompt is ready: saved, with a story, and the template it uses exists.
    pub fn prompt_ready(&self, card: &CardMeta) -> bool {
        let there = |t: &str| self.config.is_none() || self.templates().iter().any(|x| x.name == t);
        card.prompt_ready && (card.template.as_deref().is_none_or(there) || !prompt::uses(&card.prompt_text(), prompt::TEMPLATE))
    }

    /// The variables that are empty for the card now, of those the prompt uses.
    pub fn empty_vars(&self, f: &AgentForm) -> Vec<&'static str> {
        let Some(c) = self.model().and_then(|m| m.cards.get(&f.card)) else { return vec![] };
        let text = f.prompt.text();
        let empty = |name: &str| match name {
            prompt::STORY => !c.has_story,
            // At the end, as in the default prompt, it is just there in case one is chosen.
            prompt::TEMPLATE => prompt::own_words(&text).len() == text.trim().len() && self.config.is_some() && f.template.is_none() && self.default_template(f.kind).is_none(),
            prompt::PLAN => c.plan_seen.is_none() && !c.sessions.iter().any(|s| s.role == AgentRole::Planner),
            prompt::BRANCH => c.workspace.is_none(),
            _ => false,
        };
        prompt::VARS.iter().map(|v| v.name).filter(|n| empty(n) && prompt::uses(&text, n)).collect()
    }

    /// The prompts the user wrote for the project's other cards, the latest first.
    fn earlier_prompts(&self, card: &str) -> Vec<String> {
        let Some(m) = self.model() else { return vec![] };
        let mut cards: Vec<&CardMeta> = m.cards.values().filter(|c| c.id != card && (c.prompt.is_some() || c.instruction.is_some())).collect();
        cards.sort_by_key(|c| std::cmp::Reverse(c.updated_at));
        let mut out: Vec<String> = Vec::new();
        for text in cards.into_iter().map(CardMeta::prompt_text) {
            if text != prompt::DEFAULT && !out.contains(&text) {
                out.push(text);
            }
        }
        out
    }

    /// ↑ ↓ through the earlier prompts, as in a shell. Only from a box nothing was written
    /// in, or one that has such a prompt unchanged. False: the key moves the cursor.
    fn recall(&mut self, up: bool) -> bool {
        let Some(Dialog::Agent(f)) = &self.dialog else { return false };
        let now = f.prompt.saved_text();
        let at = f.recalled.as_ref().filter(|(_, t)| *t == now).map(|(i, _)| *i);
        if !f.prompt.area.at_edge(!up) || (at.is_none() && (!up || now != prompt::DEFAULT)) {
            return false;
        }
        let list = self.earlier_prompts(&f.card);
        let next = match (at, up) {
            (None, _) => Some(0),
            (Some(i), true) => Some((i + 1).min(list.len().saturating_sub(1))),
            (Some(i), false) => i.checked_sub(1),
        };
        let text = match next {
            Some(i) => match list.get(i) {
                Some(t) => t.clone(),
                None => return false,
            },
            None => prompt::DEFAULT.to_string(),
        };
        let Some(Dialog::Agent(f)) = &mut self.dialog else { return false };
        // Its cursor: at the top for the next ↑, at the end for the next ↓.
        f.prompt.replace(&text);
        if up {
            f.prompt.area.set_cursor(0, 0);
        }
        f.recalled = next.map(|i| (i, text));
        true
    }

    /// Asks for the prompt as the agent gets it.
    fn preview_prompt(&mut self) -> Vec<Effect> {
        let Some(project) = self.project_id() else { return vec![] };
        let Some(Dialog::Agent(f)) = &mut self.dialog else { return vec![] };
        if let Some(why) = f.prompt.problem() {
            self.message = Some(why);
            return vec![];
        }
        f.preview = Some(Preview::default());
        vec![Effect::Send(ClientMsg::PreviewPrompt { project, card: f.card.clone(), role: f.role, prompt: f.prompt.saved_text(), template: f.template.clone() })]
    }

    pub(super) fn prompt_preview_came(&mut self, card: &str, text: &str) {
        if let Some(Dialog::Agent(f)) = &mut self.dialog {
            if let Some(p) = f.preview.as_mut().filter(|_| f.card == card) {
                p.text = Some(TextArea::new(text));
            }
        }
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

    /// Models to offer for a provider, as the provider lists them (none until the
    /// daemon has asked it).
    pub fn model_choices(&self, provider: Provider) -> Vec<String> {
        self.provider_info(provider).map(|info| info.models.clone()).unwrap_or_default()
    }

    /// How the provider describes one of its models.
    pub fn model_label(&self, provider: Provider, model: &str) -> Option<&str> {
        self.provider_info(provider)?.labels.get(model).map(String::as_str)
    }

    /// The efforts a model takes (empty: the provider's own default), as the provider lists
    /// them; before it did, or when its CLI lists none, the ones every CLI has.
    pub fn effort_choices(&self, provider: Provider, model: &str) -> Vec<String> {
        if provider == Provider::Opencode {
            return vec![];
        }
        let Some(info) = self.provider_info(provider).filter(|i| !i.efforts.is_empty()) else {
            return ["low", "medium", "high"].map(String::from).to_vec();
        };
        if let Some(own) = info.efforts.get(model) {
            return own.clone();
        }
        if info.models.iter().any(|m| m == model) {
            return vec![];
        }
        // A typed name, or the provider's own default: what any of its models takes.
        let mut all: Vec<String> = Vec::new();
        for e in info.models.iter().filter_map(|m| info.efforts.get(m)).flatten() {
            if !all.contains(e) {
                all.push(e.clone());
            }
        }
        all
    }

    /// The effort before or after `now`: the default (empty), then what the model takes.
    pub(super) fn step_effort(&self, provider: Provider, model: &str, now: &str, back: bool) -> String {
        let mut list = vec![String::new()];
        list.extend(self.effort_choices(provider, model));
        let n = list.len();
        let at = list.iter().position(|e| e == now).unwrap_or(0);
        list.swap_remove(if back { (at + n - 1) % n } else { (at + 1) % n })
    }

    /// The effort an agent has when its card chooses none: the project's, else all
    /// projects'; `None`: as the CLI is set up.
    pub fn default_effort(&self, role: AgentRole) -> Option<String> {
        let own = self.model()?.meta.settings.capabilities.of(role);
        let global = self.config.as_ref().map(|c| c.settings.capabilities.of(role)).unwrap_or_default();
        own.over(&global).effort
    }

    /// Why a provider can't run (not installed); `None` while unknown or when it runs.
    pub fn provider_problem(&self, provider: Provider) -> Option<String> {
        self.provider_info(provider).and_then(|i| i.problem.clone())
    }

    /// Asks the daemon which CLIs are installed: once, and again (in the background)
    /// while one is missing, so a CLI installed meanwhile shows up without a restart.
    pub(super) fn want_providers(&self) -> Vec<Effect> {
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

    /// Every agent works on its own board only (PLAN.md 27): the name of the board the card
    /// moves to before `role` starts, when it is on another one.
    pub fn moves_for(&self, card: &str, role: AgentRole) -> Option<String> {
        let m = self.model()?;
        let c = m.cards.get(card)?;
        let own = role.board();
        (!c.works_here(role)).then(|| m.boards.iter().find(|b| b.id == own).map(|b| b.name.clone()).unwrap_or_else(|| own.to_string()))
    }

    /// On a finished card, the board `role` would take it back to: its sessions are looked
    /// at where the card is, and only a yes moves it (PLAN.md, 50).
    pub fn takes_back(&self, card: &str, role: AgentRole) -> Option<String> {
        let m = self.model()?;
        m.cards.get(card).filter(|c| c.is_finished(&m.boards))?;
        self.moves_for(card, role)
    }

    /// Opens the Run agent panel on `field` (the brief for `p`).
    pub(super) fn open_agent_panel(&mut self, card: CardId, field: usize) -> Vec<Effect> {
        let Some(meta) = self.model().and_then(|m| m.cards.get(&card)).cloned() else { return vec![] };
        let role = self.agent_role(&card);
        let provider = self.card_provider(&meta, role);
        let model = meta.models.get(&role).cloned().unwrap_or_default();
        let effort = meta.effort(role, provider).unwrap_or_default().to_string();
        let blocked = match role {
            AgentRole::Worker | AgentRole::Reviewer | AgentRole::Custom(_) if meta.workspace.is_none() && !meta.works_here(role) => Some("no workspace yet: w picks its branch first".to_string()),
            _ => None,
        };
        // The card's template, else the default one for its kind (saving confirms it).
        let kind = meta.kind();
        // Before the settings come, the card's own template is kept as it is.
        let known = self.config.is_none();
        let template = meta
            .template
            .clone()
            .filter(|t| known || self.templates().iter().any(|x| x.name == *t))
            .or_else(|| self.default_template(kind).map(str::to_string));
        let prompt = meta.prompt_text();
        self.dialog = Some(Dialog::Agent(Box::new(AgentForm {
            card,
            role,
            kind,
            field,
            provider,
            model: TextInput::new(&model),
            query: String::new(),
            effort: effort.clone(),
            template,
            prompt: PromptBox::prompt(&prompt),
            preview: None,
            recalled: None,
            editor: None,
            confirm_delete: false,
            blocked,
            provider0: provider,
            model0: model,
            effort0: effort,
            prompt0: prompt.trim().to_string(),
            template0: meta.template.clone(),
            ready0: meta.prompt_ready,
        })));
        let mut out = self.want_providers();
        if self.config.is_none() {
            out.push(Effect::Send(ClientMsg::GetConfig));
        }
        out
    }

    /// The settings came while the panel is open (it opened before them): a card with no
    /// template of its own gets its kind's default, as if they had been there.
    pub(super) fn settings_came(&mut self) {
        let Some(Dialog::Agent(f)) = &self.dialog else { return };
        if f.template.is_some() || f.template0.is_some() || f.editor.is_some() {
            return;
        }
        let default = self.default_template(f.kind).map(str::to_string);
        if let Some(Dialog::Agent(f)) = &mut self.dialog {
            f.template = default;
        }
    }

    pub(super) fn on_key_agent_panel(&mut self, key: Key) -> Vec<Effect> {
        // What the last key was told is over with this one.
        self.message = None;
        let Some(Dialog::Agent(f)) = self.dialog.as_mut() else { return vec![] };
        if let Some(p) = &mut f.preview {
            let at = p.scroll.get();
            match key.code {
                KeyCode::Up => p.scroll.set(at.saturating_sub(1)),
                KeyCode::Down => p.scroll.set(at + 1),
                KeyCode::PageUp => p.scroll.set(at.saturating_sub(10)),
                KeyCode::PageDown => p.scroll.set(at + 10),
                KeyCode::Home => p.scroll.set(0),
                KeyCode::End => p.scroll.set(usize::MAX / 2),
                KeyCode::Esc | KeyCode::Enter => f.preview = None,
                _ if key == AgentForm::PREVIEW => f.preview = None,
                _ => {}
            }
            return vec![];
        }
        // The list of variables first: its Enter and Esc are not the panel's.
        if f.typed_box().is_some_and(|b| b.on_list_key(&key)) {
            return vec![];
        }
        if f.editor.is_some() {
            return self.on_key_template_editor(key);
        }
        let kind = f.kind;
        let templates: Vec<PromptTemplate> = self.templates_for(kind).into_iter().cloned().collect();
        let default = self.default_template(kind).map(str::to_string);
        let Some(Dialog::Agent(f)) = self.dialog.as_mut() else { return vec![] };
        if key.code != KeyCode::Delete {
            f.confirm_delete = false;
        }
        match key {
            k if k == AgentForm::RUN => return self.finish_agent_panel(true),
            k if k == AgentForm::SAVE => return self.finish_agent_panel(false),
            k if k == AgentForm::PREVIEW => return self.preview_prompt(),
            k if k == AgentForm::NEW_TEMPLATE => {
                let kind = TemplateKind::of(kind);
                f.editor = Some(TemplateEditor { original: None, name: TextInput::new(""), kind, text: PromptBox::template(""), field: EDIT_NAME });
                return vec![];
            }
            k if k == AgentForm::EDIT_TEMPLATE => {
                let Some(t) = f.template.as_ref().and_then(|n| templates.iter().find(|t| t.name == *n)) else {
                    self.message = Some("choose a template first (← → on Template), or Ctrl+T writes a new one".into());
                    return vec![];
                };
                f.editor = Some(TemplateEditor {
                    original: Some(t.name.clone()),
                    name: TextInput::new(&t.name),
                    kind: t.kind,
                    text: PromptBox::template(&t.text),
                    field: EDIT_TEXT,
                });
                return vec![];
            }
            k if k == AgentForm::DEFAULT => {
                let Some(name) = f.template.clone() else {
                    self.message = Some("choose a template first (← → on Template)".into());
                    return vec![];
                };
                let on = default.as_deref() != Some(name.as_str());
                let what = match kind {
                    TaskKind::Task => "story",
                    TaskKind::Issue => "issue",
                };
                self.message = Some(match on {
                    true => format!("\"{name}\" is the template every new {what} starts with"),
                    false => format!("\"{name}\" is no longer the {what} default"),
                });
                return self.edit_templates(|s| {
                    let slot = match kind {
                        TaskKind::Task => &mut s.default_story,
                        TaskKind::Issue => &mut s.default_issue,
                    };
                    *slot = on.then_some(name);
                });
            }
            _ => {}
        }
        let choices = templates.len() + 1;
        match key.code {
            KeyCode::Esc => self.dialog = None,
            KeyCode::Tab => f.field = (f.field + 1) % PANEL_FIELDS,
            KeyCode::BackTab => f.field = (f.field + PANEL_FIELDS - 1) % PANEL_FIELDS,
            // As in the CLIs: Enter sends, with a modifier (or Ctrl+J) it adds a line.
            KeyCode::Enter if f.field == PANEL_PROMPT && key.mods != Mods::default() => f.prompt.insert("\n"),
            KeyCode::Char('j') if f.field == PANEL_PROMPT && key.mods.ctrl => f.prompt.insert("\n"),
            KeyCode::Enter => return self.finish_agent_panel(true),
            KeyCode::Up | KeyCode::Down if f.field == PANEL_PROMPT && key.mods == Mods::default() => {
                if !self.recall(key.code == KeyCode::Up) {
                    if let Some(Dialog::Agent(f)) = self.dialog.as_mut() {
                        f.prompt.on_key(&key);
                    }
                }
            }
            KeyCode::Up if f.field != PANEL_PROMPT => f.field = f.field.saturating_sub(1),
            KeyCode::Down if f.field != PANEL_PROMPT => f.field = (f.field + 1).min(PANEL_FIELDS - 1),
            KeyCode::Left | KeyCode::Right if f.field == PANEL_PROVIDER => {
                let back = key.code == KeyCode::Left;
                let provider = f.provider.cycle(back);
                // Back on the card's own provider: its own model; else that one's default.
                let model = if provider == f.provider0 { f.model0.clone() } else { String::new() };
                let Some(Dialog::Agent(f)) = self.dialog.as_mut() else { return vec![] };
                f.provider = provider;
                f.model = TextInput::new(&model);
                f.query.clear();
                // Each CLI has its own levels.
                f.effort = if provider == f.provider0 { f.effort0.clone() } else { String::new() };
            }
            KeyCode::Left | KeyCode::Right if f.field == PANEL_EFFORT => {
                let (provider, role, now) = (f.provider, f.role, f.effort.clone());
                let model = f.model_name().or_else(|| self.default_model(provider, role)).unwrap_or_default();
                if self.effort_choices(provider, &model).is_empty() {
                    self.message = Some(match provider {
                        Provider::Opencode => "opencode takes no effort from TaskTrail".into(),
                        _ => format!("{model} takes no effort"),
                    });
                }
                let next = self.step_effort(provider, &model, &now, key.code == KeyCode::Left);
                if let Some(Dialog::Agent(f)) = self.dialog.as_mut() {
                    f.effort = next;
                }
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
                // (none), then each template for the card's kind.
                let at = f.template.as_ref().and_then(|n| templates.iter().position(|t| t.name == *n)).map_or(0, |i| i + 1);
                let next = if key.code == KeyCode::Left { (at + choices - 1) % choices } else { (at + 1) % choices };
                f.template = next.checked_sub(1).and_then(|i| templates.get(i)).map(|t| t.name.clone());
            }
            KeyCode::Delete if f.field == PANEL_TEMPLATE => {
                let Some(name) = f.template.clone() else { return vec![] };
                if !f.confirm_delete {
                    f.confirm_delete = true;
                    self.message = Some(format!("Delete again to remove the template \"{name}\" (cards that use it are no longer ready)"));
                    return vec![];
                }
                f.confirm_delete = false;
                f.template = None;
                self.message = Some(format!("Removed the template \"{name}\""));
                return self.edit_templates(|s| {
                    s.templates.retain(|b| b.name != name);
                    for d in [&mut s.default_story, &mut s.default_issue] {
                        if d.as_deref() == Some(name.as_str()) {
                            *d = None;
                        }
                    }
                });
            }
            _ if f.field == PANEL_PROMPT => {
                let edit = f.prompt.on_key(&key);
                return self.after_edit(edit);
            }
            _ => {}
        }
        vec![]
    }

    /// The template editor: name, which cards it is for, and its text.
    fn on_key_template_editor(&mut self, key: Key) -> Vec<Effect> {
        let Some(Dialog::Agent(f)) = self.dialog.as_mut() else { return vec![] };
        let Some(e) = f.editor.as_mut() else { return vec![] };
        if key == AgentForm::SAVE {
            let name = e.name.text().trim().to_string();
            let text = e.text.text().trim().to_string();
            if name.is_empty() || text.is_empty() {
                self.message = Some("a template needs a name and some text".into());
                return vec![];
            }
            if let Some(why) = e.text.problem() {
                self.message = Some(why);
                return vec![];
            }
            let taken = e.original.as_deref() != Some(name.as_str()) && self.templates().iter().any(|t| t.name.eq_ignore_ascii_case(&name));
            if taken {
                self.message = Some(format!("there is already a template named \"{name}\""));
                return vec![];
            }
            let Some(Dialog::Agent(f)) = self.dialog.as_mut() else { return vec![] };
            let Some(e) = f.editor.take() else { return vec![] };
            let fits = e.kind.fits(f.kind);
            f.template = fits.then(|| name.clone()).or(f.template.take().filter(|t| Some(t) != e.original.as_ref()));
            let t = PromptTemplate { name: name.clone(), text, kind: e.kind };
            let original = e.original.clone();
            self.message = Some(match fits {
                true => format!("Template \"{name}\" saved and chosen for this card"),
                false => format!("Template \"{name}\" saved (it is for {}, not this card)", e.kind.label()),
            });
            return self.edit_templates(move |s| {
                match original.as_deref().and_then(|o| s.templates.iter_mut().find(|x| x.name == o)) {
                    Some(x) => *x = t,
                    None => s.templates.push(t),
                }
                // A renamed template stays the default it was.
                if let Some(o) = original.filter(|o| *o != name) {
                    for d in [&mut s.default_story, &mut s.default_issue] {
                        if d.as_deref() == Some(o.as_str()) {
                            *d = Some(name.clone());
                        }
                    }
                }
            });
        }
        match key.code {
            KeyCode::Esc => f.editor = None,
            KeyCode::Tab => e.field = (e.field + 1) % 3,
            KeyCode::BackTab => e.field = (e.field + 2) % 3,
            KeyCode::Up if e.field != EDIT_TEXT => e.field = e.field.saturating_sub(1),
            KeyCode::Down | KeyCode::Enter if e.field != EDIT_TEXT => e.field += 1,
            KeyCode::Left | KeyCode::Right if e.field == EDIT_KIND => {
                let all = TemplateKind::ALL;
                let i = all.iter().position(|k| *k == e.kind).unwrap_or(0);
                let n = all.len();
                e.kind = all[if key.code == KeyCode::Left { (i + n - 1) % n } else { (i + 1) % n }];
            }
            _ if e.field == EDIT_NAME => {
                e.name.on_key(&key);
            }
            _ if e.field == EDIT_TEXT => {
                let edit = e.text.on_key(&key);
                return self.after_edit(edit);
            }
            _ => {}
        }
        vec![]
    }

    /// Changes the templates (and the defaults) in the global settings.
    fn edit_templates(&mut self, change: impl FnOnce(&mut GlobalSettings)) -> Vec<Effect> {
        let Some(config) = self.config.as_mut() else {
            self.message = Some("the settings haven't loaded yet: try again in a moment".into());
            return vec![];
        };
        let mut settings = config.settings.clone();
        change(&mut settings);
        if let Some(p) = settings.problems().into_iter().next() {
            self.message = Some(p);
            return vec![];
        }
        // Shown at once; the daemon's Config confirms it.
        config.settings = settings.clone();
        vec![Effect::Send(ClientMsg::SetGlobalSettings { settings: Box::new(settings) })]
    }

    /// Saves what changed in the panel and, with `run`, starts the agent.
    pub(super) fn finish_agent_panel(&mut self, run: bool) -> Vec<Effect> {
        let Some(Dialog::Agent(f)) = &self.dialog else { return vec![] };
        let Some(project) = self.project_id() else { return vec![] };
        if run {
            let why = f.blocked.clone().or_else(|| self.provider_problem(f.provider).map(|p| format!("{} is {p}", f.provider.name())));
            if let Some(why) = why {
                self.message = Some(format!("The {} can't start: {why}", f.role.name()));
                return vec![];
            }
        }
        if let Some(why) = f.model_name().as_deref().and_then(tasktrail_proto::model_problem) {
            self.message = Some(format!("Model: {why}"));
            if let Some(Dialog::Agent(f)) = &mut self.dialog {
                f.field = PANEL_MODEL;
            }
            return vec![];
        }
        if let Some(why) = f.prompt.problem() {
            self.message = Some(why);
            if let Some(Dialog::Agent(f)) = &mut self.dialog {
                f.field = PANEL_PROMPT;
            }
            return vec![];
        }
        let f = f.clone();
        let mut out = Vec::new();
        // A running agent's CLI changed: switch it now? (PLAN-30.md, 30.17a)
        let running = self.agent_sessions(&f.card).iter().any(|s| s.role == Some(f.role));
        let switching = running && f.provider != f.provider0;
        let mut later = Vec::new();
        // The provider first: changing it clears the card's model, which comes next.
        if f.provider != f.provider0 {
            // The default provider stays "the default", so the card follows the settings.
            let provider = Some(f.provider).filter(|p| *p != self.default_provider());
            out.push(Effect::Send(ClientMsg::SetCardProvider { project: project.clone(), card: f.card.clone(), role: f.role, provider }));
        }
        let model = f.model_name();
        if f.provider != f.provider0 && model.is_some() || f.provider == f.provider0 && model.as_deref().unwrap_or("") != f.model0.trim() {
            out.push(Effect::Send(ClientMsg::SetCardModel { project: project.clone(), card: f.card.clone(), role: f.role, model: model.clone() }));
        }
        let effort = Some(f.effort.clone()).filter(|e| !e.is_empty());
        let set_effort = if f.provider == f.provider0 { f.effort != f.effort0 } else { effort.is_some() };
        let set_effort = set_effort.then(|| ClientMsg::SetCardEffort { project: project.clone(), card: f.card.clone(), role: f.role, provider: f.provider, effort });
        out.extend(set_effort.clone().map(Effect::Send));
        if switching {
            // The provider and model wait for the answer: now, or from its next start.
            later = out.drain(..).filter_map(|e| match e {
                Effect::Send(m) => Some(m),
                _ => None,
            }).collect();
        }
        // The prompt: saving it from its own part of the panel makes the card ready as it
        // is, and so does running with a template.
        let confirms = !f.ready0 && (f.template.is_some() || (!run && f.field >= PANEL_PROMPT));
        let prompt_sent = !f.prompt_unchanged() || confirms;
        if prompt_sent {
            out.push(Effect::Send(ClientMsg::SetCardPrompt {
                project: project.clone(),
                card: f.card.clone(),
                prompt: f.prompt.saved_text(),
                template: f.template.clone(),
            }));
        }
        self.dialog = None;
        if switching {
            self.ask_switch_now(f.card.clone(), f.role, f.provider, model, set_effort, later);
            return out;
        }
        // The Planner plans from the code: a card with no worktree gets one first.
        if run && f.role == tasktrail_proto::AgentRole::Planner && self.planner_needs_branch(&f.card) {
            out.extend(self.open_plan_work(f.card.clone()));
            return out;
        }
        if run && !running {
            // Its CLI is at its usage limit: another CLI first (PLAN-30.md, 30.17b).
            let (cols, rows) = self.term_area;
            let start = ClientMsg::StartAgent { project: project.clone(), card: f.card.clone(), role: f.role, cols, rows };
            if let Some(effects) = self.offer_fallback(&f.card, f.role, start) {
                out.extend(effects);
                return out;
            }
        }
        if run {
            let (cols, rows) = self.term_area;
            self.focus = Some(f.card.clone());
            let what = if f.role == tasktrail_proto::AgentRole::Planner && self.has_no_worktree(&f.card) {
                "making the worktree, then the Planner…".to_string()
            } else {
                format!("starting the {}…", f.role.name())
            };
            self.set_busy(&f.card, what, Until::Session);
            out.push(Effect::Send(ClientMsg::StartAgent { project, card: f.card, role: f.role, cols, rows }));
        } else {
            self.message = Some(match &f.template {
                _ if !prompt_sent && out.is_empty() => format!("{}: nothing changed", f.card),
                _ if !prompt_sent && running => format!("{}: saved; it counts from the {}'s next start", f.card, f.role.name()),
                _ if !prompt_sent => format!("{}: saved", f.card),
                // The daemon says so when the card has no story (it alone knows for sure).
                Some(t) => format!("{}: prompt saved with \"{t}\"", f.card),
                None => format!("{}: prompt saved", f.card),
            });
        }
        out
    }

    /// The default model of a provider's role, as the global settings say; `None`: the
    /// CLI's own default (or the settings haven't come yet).
    pub fn default_model(&self, provider: Provider, role: AgentRole) -> Option<String> {
        self.config.as_ref()?.settings.default_model(provider, role)
    }

    /// An installed Claude Code whose rule check can be skipped, for the Run agent panel.
    pub fn old_cli(&self, provider: Provider) -> Option<String> {
        let version = self.provider_info(provider).filter(|_| provider == Provider::Claude)?.version.as_deref()?;
        tasktrail_core::rules::old_claude(tasktrail_core::rules::parse_version(version))
    }

    /// The agent settings the CLI can't follow, for the Run agent panel.
    pub fn unmet_capabilities(&self, provider: Provider, role: AgentRole) -> Vec<&'static str> {
        let (Some(config), Some(model)) = (&self.config, self.model()) else { return vec![] };
        model.meta.settings.capabilities.of(role).over(&config.settings.capabilities.of(role)).unsupported(provider)
    }

}

#[cfg(test)]
mod tests {
    use super::super::tests::open_app;
    use super::*;

    fn sent(effects: &[Effect]) -> Vec<&ClientMsg> {
        effects.iter().filter_map(|e| if let Effect::Send(m) = e { Some(m) } else { None }).collect()
    }

    /// The Run agent panel on the selected card (what `n` in the card's agent list opens).
    fn open_panel(app: &mut App) -> Vec<Effect> {
        let card = app.selected_card().unwrap();
        app.open_agent_panel(card, PANEL_PROVIDER)
    }

    #[test]
    fn c_starts_the_planner_then_opens_it() {
        let (mut app, _) = open_app(&["a"]);
        let card = app.selected_card().unwrap();
        // c on a card no agent has worked on starts its Planner at once.
        let effects = app.on_key(Key::plain(KeyCode::Char('c')));
        assert!(app.dialog.is_none(), "{:?}", app.dialog);
        assert!(matches!(sent(&effects)[..], [ClientMsg::StartAgent { role: AgentRole::Planner, .. }]), "{effects:?}");
        assert_eq!(app.columns()[0].cards[0].busy.as_deref(), Some("making the worktree, then the Planner…"), "on the tile, not the status bar");
        assert!(app.message.is_none());

        // Running now: c lists it first, and Enter opens it.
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
                project: Some("p".into()),
            },
        });
        assert_eq!(app.columns()[0].cards[0].agent, Some((AgentRole::Planner, tasktrail_proto::AgentStatus::Working)));
        assert!(app.columns()[0].cards[0].busy.is_none(), "started: the tile shows the agent now");
        app.on_key(Key::plain(KeyCode::Char('c')));
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        assert!(matches!(sent(&effects)[..], [ClientMsg::Attach { .. }, ..]), "{effects:?}");
    }

    fn config(app: &mut App, templates: &[(&str, &str, TemplateKind)], default_story: Option<&str>) {
        let settings = tasktrail_proto::GlobalSettings {
            templates: templates.iter().map(|(n, t, k)| PromptTemplate { name: n.to_string(), text: t.to_string(), kind: *k }).collect(),
            default_story: default_story.map(str::to_string),
            ..Default::default()
        };
        app.on_daemon(tasktrail_proto::DaemonMsg::Config { settings, groups: Default::default() });
    }

    fn panel(app: &App) -> &AgentForm {
        let Some(Dialog::Agent(f)) = &app.dialog else { panic!("{:?}", app.dialog) };
        f
    }

    fn settings_sent(effects: &[Effect]) -> GlobalSettings {
        match sent(effects)[..] {
            [ClientMsg::SetGlobalSettings { settings }] => (**settings).clone(),
            _ => panic!("{effects:?}"),
        }
    }

    #[test]
    fn the_prompt_is_saved_and_the_card_shows_ready() {
        let (mut app, mut p) = open_app(&["a"]);
        let card = app.selected_card().unwrap();
        config(&mut app, &[("Story plan", "Plan it in steps.", TemplateKind::Story), ("Bug fix", "Reproduce first.", TemplateKind::Issue)], Some("Story plan"));
        // p: the prompt first; the story default is chosen already.
        app.on_key(Key::plain(KeyCode::Char('p')));
        assert_eq!((panel(&app).field, panel(&app).template.as_deref()), (PANEL_PROMPT, Some("Story plan")));
        // Only story templates are offered for a story: (none) and "Story plan".
        app.on_key(Key::plain(KeyCode::Tab));
        assert_eq!(panel(&app).field, PANEL_TEMPLATE);
        app.on_key(Key::plain(KeyCode::Right));
        assert_eq!(panel(&app).template, None);
        app.on_key(Key::plain(KeyCode::Right));
        assert_eq!(panel(&app).template.as_deref(), Some("Story plan"));
        app.on_key(Key::plain(KeyCode::BackTab));
        app.on_paste("Keep the API.".into());
        let effects = app.on_key(AgentForm::SAVE);
        let [ClientMsg::SetCardPrompt { prompt, template, .. }] = sent(&effects)[..] else { panic!("{effects:?}") };
        assert_eq!((prompt.as_str(), template.as_deref()), ("Keep the API.\n\n{{card.template}}\n\n{{card.story}}", Some("Story plan")));
        assert!(app.dialog.is_none());

        // The daemon says it is ready: the tile shows it, while the template exists.
        let c = p.cards.get_mut(&card).unwrap();
        (c.template, c.prompt, c.prompt_ready) = (Some("Story plan".into()), Some("{{card.template}}".into()), true);
        app.on_daemon(tasktrail_proto::DaemonMsg::CardChanged { project: "p".into(), card: p.cards[&card].clone() });
        assert!(app.columns()[0].cards[0].ready);
        config(&mut app, &[], None);
        assert!(!app.columns()[0].cards[0].ready, "its template was removed");
        p.cards.get_mut(&card).unwrap().prompt = Some("Only {{card.story}}".into());
        app.on_daemon(tasktrail_proto::DaemonMsg::CardChanged { project: "p".into(), card: p.cards[&card].clone() });
        assert!(app.columns()[0].cards[0].ready, "it doesn't use one");
    }

    fn typed(app: &mut App, text: &str) {
        for ch in text.chars() {
            app.on_key(Key::plain(KeyCode::Char(ch)));
        }
    }

    #[test]
    fn enter_runs_and_a_modifier_or_ctrl_j_adds_a_line() {
        let (mut app, _) = open_app(&["a"]);
        config(&mut app, &[], None);
        app.on_key(Key::plain(KeyCode::Char('p')));
        app.on_key(Key::ctrl('a'));
        typed(&mut app, "One");
        app.on_key(Key { code: KeyCode::Enter, mods: Mods { shift: true, ..Mods::default() } });
        typed(&mut app, "two");
        app.on_key(Key::ctrl('j'));
        // Enter with the list open takes the suggestion; the next one runs.
        typed(&mut app, "{{sto");
        assert!(panel(&app).suggesting() && app.on_key(Key::plain(KeyCode::Enter)).is_empty());
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        let msgs = sent(&effects);
        assert!(matches!(&msgs[..], [ClientMsg::SetCardPrompt { prompt, .. }, ClientMsg::StartAgent { .. }] if prompt == "One\ntwo\n{{card.story}}"), "{msgs:?}");
    }

    #[test]
    fn a_wrong_variable_is_neither_saved_nor_run() {
        let (mut app, _) = open_app(&["a"]);
        config(&mut app, &[], None);
        app.on_key(Key::plain(KeyCode::Char('p')));
        app.on_paste("{{card.stroy}}".into());
        for key in [AgentForm::SAVE, AgentForm::RUN, AgentForm::PREVIEW] {
            app.message = None;
            assert!(app.on_key(key).is_empty() && app.dialog.is_some());
            assert!(app.message.as_deref().unwrap().contains("did you mean {{card.story}}?"), "{:?}", app.message);
        }
        app.on_key(Key::ctrl('z'));
        assert!(!app.on_key(AgentForm::SAVE).is_empty(), "saving makes the card ready, a template or not");
    }

    #[test]
    fn up_brings_back_earlier_prompts() {
        let (mut app, mut p) = open_app(&["a", "b", "c"]);
        config(&mut app, &[], None);
        let here = app.selected_card().unwrap();
        let others: Vec<String> = p.cards.keys().filter(|id| **id != here).cloned().collect();
        for (i, id) in others.iter().enumerate() {
            let c = p.cards.get_mut(id).unwrap();
            (c.prompt, c.updated_at) = (Some(format!("Prompt {i}")), 10 + i as u64);
            app.on_daemon(tasktrail_proto::DaemonMsg::CardChanged { project: "p".into(), card: c.clone() });
        }
        app.on_key(Key::plain(KeyCode::Char('p')));
        let up = Key::plain(KeyCode::Up);
        let down = Key::plain(KeyCode::Down);
        for (key, want) in [(up, "Prompt 1"), (up, "Prompt 0"), (up, "Prompt 0"), (down, "Prompt 1"), (down, prompt::DEFAULT)] {
            app.on_key(key);
            assert_eq!(panel(&app).prompt.saved_text(), want);
        }
        app.on_key(up);
        typed(&mut app, "x");
        app.on_key(up);
        assert_eq!(panel(&app).prompt.saved_text(), "xPrompt 1", "changed: ↑ only moves");
    }

    #[test]
    fn the_preview_asks_the_daemon_and_esc_goes_back() {
        let (mut app, _) = open_app(&["a"]);
        config(&mut app, &[], None);
        let card = app.selected_card().unwrap();
        app.on_key(Key::plain(KeyCode::Char('p')));
        let effects = app.on_key(AgentForm::PREVIEW);
        assert!(matches!(sent(&effects)[..], [ClientMsg::PreviewPrompt { role: AgentRole::Planner, .. }]), "{effects:?}");
        app.on_daemon(tasktrail_proto::DaemonMsg::PromptPreview { card, text: "## Story".into() });
        assert_eq!(panel(&app).preview.as_ref().unwrap().text.as_ref().unwrap().text(), "## Story");
        app.on_key(Key::plain(KeyCode::Esc));
        assert!(panel(&app).preview.is_none());
    }

    #[test]
    fn templates_are_written_chosen_and_made_the_default() {
        let (mut app, _) = open_app(&["a"]);
        config(&mut app, &[], None);
        app.on_key(Key::plain(KeyCode::Char('p')));
        assert_eq!(panel(&app).template, None);
        // Ctrl+T: a new template, for stories (this card's kind) unless changed.
        app.on_key(AgentForm::NEW_TEMPLATE);
        app.on_paste("Story plan".into());
        app.on_key(Key::plain(KeyCode::Tab));
        assert_eq!(panel(&app).editor.as_ref().unwrap().kind, TemplateKind::Story);
        app.on_key(Key::plain(KeyCode::Tab));
        app.on_paste("Plan it in small steps.".into());
        let s = settings_sent(&app.on_key(AgentForm::SAVE));
        assert_eq!(s.templates, vec![PromptTemplate { name: "Story plan".into(), text: "Plan it in small steps.".into(), kind: TemplateKind::Story }]);
        assert!(panel(&app).editor.is_none());
        assert_eq!(panel(&app).template.as_deref(), Some("Story plan"), "a new template is chosen for the card");

        // Ctrl+D: the default for stories; Ctrl+E renames it and it stays the default.
        let s = settings_sent(&app.on_key(AgentForm::DEFAULT));
        assert_eq!((s.default_story.as_deref(), s.default_issue.as_deref()), (Some("Story plan"), None));
        app.on_key(AgentForm::EDIT_TEMPLATE);
        assert_eq!(panel(&app).editor.as_ref().unwrap().field, EDIT_TEXT);
        app.on_key(Key::plain(KeyCode::BackTab));
        app.on_key(Key::plain(KeyCode::BackTab));
        app.on_paste(" v2".into());
        let s = settings_sent(&app.on_key(AgentForm::SAVE));
        assert_eq!((s.templates.len(), s.default_story.as_deref()), (1, Some("Story plan v2")));

        // Delete twice on the Template row removes it, and the default with it.
        app.on_key(Key::plain(KeyCode::Tab)); // template (from the prompt)
        assert!(app.on_key(Key::plain(KeyCode::Delete)).is_empty());
        let s = settings_sent(&app.on_key(Key::plain(KeyCode::Delete)));
        assert!(s.templates.is_empty() && s.default_story.is_none());
    }

    #[test]
    fn the_panel_keeps_the_card_template_when_it_opens_before_the_settings() {
        let (mut app, mut p) = open_app(&["a", "b"]);
        let card = app.selected_card().unwrap();
        let c = p.cards.get_mut(&card).unwrap();
        (c.template, c.prompt_ready) = (Some("Story plan".into()), true);
        app.on_daemon(tasktrail_proto::DaemonMsg::CardChanged { project: "p".into(), card: p.cards[&card].clone() });
        app.on_key(Key::plain(KeyCode::Char('p')));
        assert_eq!(panel(&app).template.as_deref(), Some("Story plan"), "no settings yet: kept");
        config(&mut app, &[("Story plan", "Plan it.", TemplateKind::Story)], Some("Story plan"));
        assert_eq!(panel(&app).template.as_deref(), Some("Story plan"));
        assert!(app.on_key(AgentForm::SAVE).is_empty(), "nothing changed, nothing to send");

        // Another card, without a template: the default comes with the settings.
        app.dialog = None;
        app.config = None;
        app.on_key(Key::plain(KeyCode::Down));
        app.on_key(Key::plain(KeyCode::Char('p')));
        assert_eq!(panel(&app).template, None);
        config(&mut app, &[("Story plan", "Plan it.", TemplateKind::Story)], Some("Story plan"));
        assert_eq!(panel(&app).template.as_deref(), Some("Story plan"));
    }

    #[test]
    fn a_sentence_is_not_a_model() {
        let (mut app, _) = open_app(&["a"]);
        config(&mut app, &[], None);
        open_panel(&mut app);
        app.on_key(Key::plain(KeyCode::Down)); // model
        for ch in "Keep the API".chars() {
            app.on_key(Key::plain(KeyCode::Char(ch)));
        }
        app.on_key(Key::plain(KeyCode::Down)); // effort
        assert!(app.on_key(AgentForm::SAVE).is_empty());
        assert_eq!(panel(&app).field, PANEL_MODEL, "back on the model");
        assert!(app.message.as_deref().is_some_and(|m| m.contains("isn't a model name")), "{:?}", app.message);
    }

    #[test]
    fn the_panel_sets_model_and_prompt_then_runs() {
        let (mut app, _) = open_app(&["a"]);
        config(&mut app, &[], None);
        app.on_key(Key::plain(KeyCode::Char('p')));
        app.on_paste("Keep the API.".into());
        providers(&mut app, false);
        app.on_key(Key::plain(KeyCode::BackTab)); // effort
        app.on_key(Key::plain(KeyCode::BackTab)); // model
        app.on_key(Key::plain(KeyCode::Right)); // default, as Claude lists it
        app.on_key(Key::plain(KeyCode::Right)); // opus
        let effects = app.on_key(AgentForm::RUN);
        let msgs = sent(&effects);
        assert!(matches!(msgs[0], ClientMsg::SetCardModel { model: Some(m), .. } if m == "opus"), "{msgs:?}");
        assert!(matches!(msgs[1], ClientMsg::SetCardPrompt { prompt, template: None, .. } if prompt.starts_with("Keep the API.\n")), "{msgs:?}");
        assert!(matches!(msgs[2], ClientMsg::StartAgent { .. }), "{msgs:?}");
    }

    #[test]
    fn a_worker_without_a_workspace_cant_run() {
        let (mut app, mut p) = open_app(&["a"]);
        let card = app.selected_card().unwrap();
        p.cards.get_mut(&card).unwrap().stage = CardStage::WorkInProgress;
        app.on_daemon(tasktrail_proto::DaemonMsg::CardChanged { project: "p".into(), card: p.cards[&card].clone() });
        open_panel(&mut app);
        assert_eq!(panel(&app).role, AgentRole::Worker);
        assert!(app.on_key(Key::plain(KeyCode::Enter)).is_empty());
        assert!(app.message.as_deref().unwrap().contains("no workspace"));
    }

    fn providers(app: &mut App, codex_missing: bool) {
        let info = |provider, models: &[&str], problem: Option<&str>| ProviderInfo {
            provider,
            version: Some("1.0".into()),
            problem: problem.map(str::to_string),
            models: models.iter().map(|m| m.to_string()).collect(),
            labels: Default::default(),
            efforts: models.iter().filter(|m| ["default", "opus", "sonnet"].contains(m)).map(|m| (m.to_string(), vec!["low".into(), "max".into()])).collect(),
        };
        let list = vec![
            info(Provider::Claude, &["default", "opus", "sonnet", "haiku"], None),
            info(Provider::Opencode, &["anthropic/claude-sonnet-5-5", "openai/gpt-6", "opencode-go/glm-5.4"], None),
            info(Provider::Codex, &[], codex_missing.then_some("not installed: the `codex` command was not found")),
        ];
        app.on_daemon(tasktrail_proto::DaemonMsg::Providers { list });
    }

    #[test]
    fn the_panel_picks_a_provider_and_searches_its_models() {
        let (mut app, _) = open_app(&["a"]);
        let effects = open_panel(&mut app);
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
    fn the_panel_sets_an_effort_for_this_card_only() {
        let (mut app, mut p) = open_app(&["a"]);
        let card = app.selected_card().unwrap();
        config(&mut app, &[], None);
        providers(&mut app, false);
        // M opens it on the model; the effort is right below.
        app.on_key(Key::plain(KeyCode::Char('M')));
        assert_eq!(panel(&app).field, PANEL_MODEL);
        app.on_key(Key::plain(KeyCode::Down));
        app.on_key(Key::plain(KeyCode::Left)); // the last one opus takes
        assert_eq!((panel(&app).field, panel(&app).effort.as_str()), (PANEL_EFFORT, "max"));
        let effects = app.on_key(AgentForm::SAVE);
        let msgs = sent(&effects);
        assert!(matches!(msgs[..], [ClientMsg::SetCardEffort { role: AgentRole::Planner, provider: Provider::Claude, effort: Some(e), .. }] if e == "max"), "{msgs:?}");

        // The card's own now; back to the default takes it off.
        p.cards.get_mut(&card).unwrap().efforts.insert(AgentRole::Planner, tasktrail_core::model::CardEffort { provider: Provider::Claude, level: "max".into() });
        app.on_daemon(tasktrail_proto::DaemonMsg::CardChanged { project: "p".into(), card: p.cards[&card].clone() });
        app.on_key(Key::plain(KeyCode::Char('M')));
        app.on_key(Key::plain(KeyCode::Down));
        assert_eq!(panel(&app).effort, "max");
        app.on_key(Key::plain(KeyCode::Right));
        let effects = app.on_key(AgentForm::SAVE);
        assert!(matches!(sent(&effects)[..], [ClientMsg::SetCardEffort { effort: None, .. }]), "{effects:?}");

        // Another CLI doesn't take it over, and opencode has none to choose.
        app.on_key(Key::plain(KeyCode::Char('M')));
        app.on_key(Key::plain(KeyCode::Up));
        app.on_key(Key::plain(KeyCode::Right)); // opencode
        assert_eq!(panel(&app).effort, "");
        app.on_key(Key::plain(KeyCode::Down));
        app.on_key(Key::plain(KeyCode::Down));
        app.on_key(Key::plain(KeyCode::Right));
        assert!(panel(&app).effort.is_empty() && app.message.as_deref().unwrap().contains("no effort"), "{:?}", app.message);
        assert!(app.effort_choices(Provider::Claude, "haiku").is_empty(), "listed without any");
        assert_eq!(app.effort_choices(Provider::Claude, "claude-opus-9"), ["low", "max"], "a typed name: any of them");
        assert_eq!(app.effort_choices(Provider::Codex, ""), ["low", "medium", "high"], "none listed");
    }

    #[test]
    fn changing_a_running_agents_cli_asks_to_switch_it_now() {
        let (mut app, _) = open_app(&["a"]);
        let card = app.selected_card().unwrap();
        app.on_daemon(tasktrail_proto::DaemonMsg::SessionChanged {
            info: SessionInfo {
                id: "s1".into(),
                title: "a".into(),
                status: tasktrail_proto::AgentStatus::Idle,
                last_event: None,
                agent_session_id: None,
                provider: None,
                card: Some(card.clone()),
                role: Some(AgentRole::Planner),
                project: Some("p".into()),
            },
        });
        open_panel(&mut app);
        providers(&mut app, false);
        app.on_key(Key::plain(KeyCode::Right)); // opencode
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        assert!(sent(&effects).is_empty(), "nothing yet: {effects:?}");
        let Some(Dialog::Switch(f)) = &app.dialog else { panic!("{:?}", app.dialog) };
        assert!(f.options[0].label.starts_with("Switch now to opencode") && f.options[1].label.starts_with("Only from its next start"), "{:?}", f.options);
        // Now: one switch, which carries the work over.
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        assert!(matches!(sent(&effects)[..], [ClientMsg::SwitchAgent { provider: Provider::Opencode, role: Some(AgentRole::Planner), .. }]), "{effects:?}");
        // Or only from its next start, as before.
        open_panel(&mut app);
        app.on_key(Key::plain(KeyCode::Right));
        app.on_key(Key::plain(KeyCode::Enter));
        app.on_key(Key::plain(KeyCode::Down));
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        assert!(matches!(sent(&effects)[..], [ClientMsg::SetCardProvider { provider: Some(Provider::Opencode), .. }, ..]), "{effects:?}");
    }

    #[test]
    fn a_missing_cli_cant_run_and_codex_takes_a_typed_model() {
        let (mut app, _) = open_app(&["a"]);
        open_panel(&mut app);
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
        open_panel(&mut app);
        assert_eq!(panel(&app).provider, Provider::Opencode, "the card's own");
        app.on_key(Key::plain(KeyCode::Left)); // Claude, the default
        let effects = app.on_key(AgentForm::SAVE);
        assert!(matches!(sent(&effects)[..], [ClientMsg::SetCardProvider { provider: None, .. }]), "{effects:?}");
    }

    #[test]
    fn a_queued_worker_shows_its_place_and_c_enter_takes_it_out() {
        let (mut app, mut p) = open_app(&["a"]);
        let card = app.selected_card().unwrap();
        p.cards.get_mut(&card).unwrap().stage = CardStage::WorkInProgress;
        app.on_daemon(tasktrail_proto::DaemonMsg::CardChanged { project: "p".into(), card: p.cards[&card].clone() });
        app.on_daemon(tasktrail_proto::DaemonMsg::AgentQueued { project: "p".into(), card: card.clone(), role: AgentRole::Worker, position: 2, limit: 3, waits: None });
        assert!(app.message.as_deref().unwrap().contains("2nd in the queue; 3 run at once"), "{:?}", app.message);
        let queued = |pos: u32| tasktrail_proto::DaemonMsg::Queue {
            list: vec![tasktrail_proto::QueuedAgent { project: "p".into(), card: card.clone(), role: AgentRole::Worker, position: pos }],
        };
        app.on_daemon(queued(2));
        assert_eq!(app.columns()[0].cards[0].queued, Some(2), "the tile shows its place");
        app.on_daemon(queued(1));
        assert_eq!(app.columns()[0].cards[0].queued, Some(1), "it moves up");
        // Another project's queue doesn't show here.
        app.on_daemon(tasktrail_proto::DaemonMsg::Queue {
            list: vec![tasktrail_proto::QueuedAgent { project: "other".into(), card: card.clone(), role: AgentRole::Worker, position: 1 }],
        });
        assert_eq!(app.columns()[0].cards[0].queued, None);
        app.on_daemon(queued(1));

        // c lists the queued Worker; Enter asks to take it out of the queue; y does.
        app.on_key(Key::plain(KeyCode::Char('c')));
        assert!(app.on_key(Key::plain(KeyCode::Enter)).is_empty());
        assert!(matches!(&app.dialog, Some(Dialog::LeaveQueue { position: 1, .. })), "{:?}", app.dialog);
        let effects = app.on_key(Key::plain(KeyCode::Char('y')));
        assert!(matches!(sent(&effects)[..], [ClientMsg::LeaveQueue { .. }]), "{effects:?}");
        app.on_daemon(tasktrail_proto::DaemonMsg::Queue { list: vec![] });
        app.on_key(Key::plain(KeyCode::Char('c')));
        assert!(app.card_agents(&card).is_empty(), "out of the queue: no agent left");
        app.on_key(Key::plain(KeyCode::Enter));
        assert!(matches!(&app.dialog, Some(Dialog::Agent(_))), "Enter on the empty list opens the Run agent panel");
    }

    #[test]
    fn g_in_the_task_view_cycles_its_review_gate() {
        use tasktrail_core::settings::ReviewGate;
        let (mut app, mut p) = open_app(&["a"]);
        let card = app.selected_card().unwrap();
        app.on_key(Key::plain(KeyCode::Enter));
        for (gate, says) in [(Some(ReviewGate::Enforce), "enforce (this task's)"), (Some(ReviewGate::Warn), "warn (this task's)"), (None, "enforce (the project's)")] {
            let effects = app.on_key(Key::plain(KeyCode::Char('g')));
            assert!(matches!(sent(&effects)[..], [ClientMsg::SetCardGate { gate: g, .. }] if *g == gate), "{effects:?}");
            assert_eq!(app.message.as_deref(), Some(format!("{card}: review gate {says}").as_str()));
            p.cards.get_mut(&card).unwrap().review_gate = gate;
            app.on_daemon(tasktrail_proto::DaemonMsg::CardChanged { project: "p".into(), card: p.cards[&card].clone() });
        }
    }

    #[test]
    fn bang_cycles_the_cards_priority() {
        let (mut app, mut p) = open_app(&["a"]);
        let card = app.selected_card().unwrap();
        let effects = app.on_key(Key::plain(KeyCode::Char('!')));
        assert!(matches!(sent(&effects)[..], [ClientMsg::SetCardPriority { priority: tasktrail_proto::Priority::High, .. }]), "{effects:?}");
        assert_eq!(app.message.as_deref(), Some(format!("{card}: high priority").as_str()));
        p.cards.get_mut(&card).unwrap().priority = tasktrail_proto::Priority::High;
        app.on_daemon(tasktrail_proto::DaemonMsg::CardChanged { project: "p".into(), card: p.cards[&card].clone() });
        assert_eq!(app.columns()[0].cards[0].priority, tasktrail_proto::Priority::High);
        let effects = app.on_key(Key::plain(KeyCode::Char('!')));
        assert!(matches!(sent(&effects)[..], [ClientMsg::SetCardPriority { priority: tasktrail_proto::Priority::Low, .. }]), "{effects:?}");
    }
}

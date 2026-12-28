//! Picking a model setting from the models its provider lists (Settings, Enter on a model
//! field): typed text narrows the list; a name the list lacks can still be used as typed.
//! For an agent's model, ← → choose its effort along with it.

use tasktrail_proto::{ClientMsg, Provider};

use super::settings_edit::SaveState;
use super::{App, Dialog, Effect};
use crate::keys::{Key, KeyCode};
use crate::settings::{self, Tab};
use crate::text::TextInput;

/// The model picker of one settings field.
#[derive(Debug, Clone)]
pub struct ModelPick {
    pub tab: Tab,
    /// Which setting, and of which project (`None`: all projects).
    pub path: &'static str,
    pub project: Option<tasktrail_proto::ProjectId>,
    /// The value when the picker opened: what the change is made against.
    pub was: serde_json::Value,
    pub label: String,
    pub provider: Provider,
    /// The field may be empty: the provider's own default.
    pub optional: bool,
    pub query: TextInput,
    /// The highlighted row.
    pub cursor: usize,
    /// The agent's effort, for the models agents run on.
    pub effort: Option<PickEffort>,
}

/// The effort setting that goes with an agent's model.
#[derive(Debug, Clone)]
pub struct PickEffort {
    path: &'static str,
    was: serde_json::Value,
    /// Empty: as the CLI is set up.
    pub level: String,
}

/// The effort setting of the agent a model setting is for; opencode takes none.
fn effort_path(model: &str) -> Option<&'static str> {
    match model {
        "/models/planner" | "/codex/planner" => Some("/capabilities/planner/effort"),
        "/models/worker" | "/codex/worker" => Some("/capabilities/worker/effort"),
        "/models/reviewer" | "/codex/reviewer" => Some("/capabilities/reviewer/effort"),
        _ => None,
    }
}

/// One row of the picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickRow {
    /// What is saved: `None` is the provider's own default.
    pub value: Option<String>,
    /// How the provider describes it, or what the row does.
    pub note: String,
    /// The field has this value now.
    pub current: bool,
    /// A name typed by hand that the provider doesn't list.
    pub typed: bool,
}

impl App {
    /// Enter on a model field: the picker, with the provider's list asked for if missing.
    pub(super) fn open_model_pick(&mut self, tab: Tab, def: settings::FieldDef, provider: Provider, optional: bool) -> Vec<Effect> {
        let effort_at = effort_path(def.path);
        if [Some(def.path), effort_at].into_iter().flatten().any(|p| self.setting_save(tab, p) == Some(&SaveState::Saving)) {
            self.message = Some(format!("Still saving {}…", def.label));
            return vec![];
        }
        let Some(values) = self.settings_value(tab) else { return vec![] };
        let Some(was) = values.pointer(def.path).cloned() else { return vec![] };
        let effort = effort_at.and_then(|path| {
            let was = values.pointer(path).cloned()?;
            Some(PickEffort { path, level: was.as_str().unwrap_or_default().trim().to_string(), was })
        });
        let project = if tab == Tab::Project { self.project_id() } else { None };
        let mut pick = ModelPick { tab, path: def.path, project, was, label: def.label.to_string(), provider, optional, query: TextInput::default(), cursor: 0, effort };
        let now = self.model_pick_value(&pick);
        pick.cursor = self.model_pick_rows(&pick).iter().position(|r| r.value.clone().unwrap_or_default() == now).unwrap_or(0);
        self.dialog = Some(Dialog::ModelPick(pick));
        self.want_providers()
    }

    /// The field's value now ("" when empty).
    fn model_pick_value(&self, pick: &ModelPick) -> String {
        let Some(def) = Self::field_def(pick.tab, pick.path) else { return String::new() };
        self.settings_value(pick.tab).map(|v| settings::edit_text(&v, &def)).unwrap_or_default()
    }

    /// The rows to choose from: the provider's default (optional fields), the models the
    /// provider lists that match what is typed, and the typed name itself when the list
    /// lacks it.
    pub fn model_pick_rows(&self, pick: &ModelPick) -> Vec<PickRow> {
        let now = self.model_pick_value(pick);
        let query = pick.query.text().trim().to_string();
        let q = query.to_lowercase();
        let mut rows = Vec::new();
        if pick.optional && q.is_empty() {
            rows.push(PickRow { value: None, note: format!("{}'s own default", pick.provider.name()), current: now.is_empty(), typed: false });
        }
        let models = self.model_choices(pick.provider);
        for m in &models {
            let note = self.model_label(pick.provider, m).unwrap_or_default().to_string();
            if q.is_empty() || m.to_lowercase().contains(&q) || note.to_lowercase().contains(&q) {
                rows.push(PickRow { current: *m == now, value: Some(m.clone()), note, typed: false });
            }
        }
        if !query.is_empty() && !models.contains(&query) && tasktrail_core::settings::model_problem(&query).is_none() {
            let note = format!("use \"{query}\" as typed ({} doesn't list it)", pick.provider.name());
            rows.push(PickRow { current: query == now, value: Some(query), note, typed: true });
        }
        rows
    }

    pub(super) fn on_key_model_pick(&mut self, key: Key) -> Vec<Effect> {
        let Some(Dialog::ModelPick(mut pick)) = self.dialog.take() else { return vec![] };
        let rows = self.model_pick_rows(&pick);
        match key.code {
            KeyCode::Esc => return vec![],
            KeyCode::Left | KeyCode::Right if pick.effort.is_some() => {
                let model = rows.get(pick.cursor).and_then(|r| r.value.clone()).unwrap_or_default();
                if self.effort_choices(pick.provider, &model).is_empty() {
                    self.message = Some(format!("{model} takes no effort"));
                }
                if let Some(e) = &mut pick.effort {
                    e.level = self.step_effort(pick.provider, &model, &e.level, key.code == KeyCode::Left);
                }
            }
            KeyCode::Enter => {
                let Some(row) = rows.get(pick.cursor) else {
                    self.message = Some(match self.provider_info(pick.provider) {
                        None => format!("Still asking {} for its models…", pick.provider.name()),
                        Some(_) => format!("Nothing to choose: type a model name ({} listed none that match)", pick.provider.name()),
                    });
                    self.dialog = Some(Dialog::ModelPick(pick));
                    return vec![];
                };
                let text = row.value.clone().unwrap_or_default();
                return self.finish_model_pick(pick, &text);
            }
            KeyCode::Up => pick.cursor = pick.cursor.saturating_sub(1),
            KeyCode::Down => pick.cursor = (pick.cursor + 1).min(rows.len().saturating_sub(1)),
            KeyCode::PageUp => pick.cursor = pick.cursor.saturating_sub(10),
            KeyCode::PageDown => pick.cursor = (pick.cursor + 10).min(rows.len().saturating_sub(1)),
            KeyCode::Home if pick.query.text().is_empty() => pick.cursor = 0,
            KeyCode::End if pick.query.text().is_empty() => pick.cursor = rows.len().saturating_sub(1),
            // Ask the provider again (a model added to the account meanwhile).
            KeyCode::Char('r') if key.mods.ctrl => {
                self.message = Some(format!("Asking {} for its models again…", pick.provider.name()));
                self.dialog = Some(Dialog::ModelPick(pick));
                return vec![Effect::Send(ClientMsg::ListProviders { refresh: true })];
            }
            _ => {
                if pick.query.on_key(&key) {
                    pick.cursor = 0;
                }
            }
        }
        self.dialog = Some(Dialog::ModelPick(pick));
        vec![]
    }

    /// Saves the chosen model and effort, as typed values would be.
    fn finish_model_pick(&mut self, pick: ModelPick, text: &str) -> Vec<Effect> {
        let mut changes = vec![(pick.path, pick.was, text.to_string())];
        changes.extend(pick.effort.map(|e| (e.path, e.was, e.level)));
        let mut out = vec![];
        for (path, was, text) in changes {
            let Some(def) = Self::field_def(pick.tab, path) else { continue };
            match self.save_text(pick.project.clone(), pick.tab, def, was, &text) {
                Ok(effects) => out.extend(effects),
                Err(e) => self.message = Some(format!("Not saved: {}: {e}", def.label)),
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::open_app;
    use super::*;
    use tasktrail_proto::{DaemonMsg, GlobalSettings, ProviderInfo};

    fn sent(effects: &[Effect]) -> Vec<&ClientMsg> {
        effects.iter().filter_map(|e| if let Effect::Send(m) = e { Some(m) } else { None }).collect()
    }

    fn press(app: &mut App, code: KeyCode) -> Vec<Effect> {
        app.on_key(Key::plain(code))
    }

    fn listed(provider: Provider, models: &[&str]) -> ProviderInfo {
        let mut labels = std::collections::BTreeMap::new();
        labels.insert("opus".to_string(), "Opus 5.5 · claude-opus-5-5".to_string());
        ProviderInfo { provider, version: Some("1".into()), problem: None, models: models.iter().map(|m| m.to_string()).collect(), labels, efforts: [("opus".to_string(), vec!["low".to_string(), "high".to_string()])].into() }
    }

    /// On the global tab, at the field with this path.
    fn at_field(app: &mut App, path: &str) {
        press(app, KeyCode::Char('s'));
        app.on_daemon(DaemonMsg::Config { settings: GlobalSettings::default(), groups: Default::default() });
        app.settings.tab = Tab::Global;
        app.settings.advanced = true;
        app.settings.row = app.settings_fields(Tab::Global).iter().position(|f| f.path == path).unwrap();
    }

    #[test]
    fn a_claude_model_is_picked_from_what_claude_lists() {
        let (mut app, _) = open_app(&[]);
        at_field(&mut app, "/models/planner");
        // Nothing listed yet: the picker asks the daemon, and names no model of its own.
        let effects = press(&mut app, KeyCode::Enter);
        assert!(sent(&effects).iter().any(|m| matches!(m, ClientMsg::ListProviders { .. })), "{effects:?}");
        let Some(Dialog::ModelPick(pick)) = app.dialog.clone() else { panic!("{:?}", app.dialog) };
        assert!(app.model_pick_rows(&pick).is_empty());

        app.on_daemon(DaemonMsg::Providers { list: vec![listed(Provider::Claude, &["default", "opus", "sonnet", "claude-opus-4-8"])] });
        let rows = app.model_pick_rows(&pick);
        assert_eq!(rows.iter().map(|r| r.value.clone().unwrap()).collect::<Vec<_>>(), ["default", "opus", "sonnet", "claude-opus-4-8"], "a required field has no default row");
        assert_eq!(rows[1].note, "Opus 5.5 · claude-opus-5-5");
        assert!(rows[1].current, "the planner's default setting is opus");

        // Typing narrows the list, by name or by the provider's description.
        for c in "4-8".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        let Some(Dialog::ModelPick(pick)) = app.dialog.clone() else { panic!() };
        let rows = app.model_pick_rows(&pick);
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(rows[0].value.as_deref(), Some("claude-opus-4-8"));
        assert!(rows[1].typed);
        let effects = press(&mut app, KeyCode::Enter);
        let [ClientMsg::ChangeSetting { project: None, path, value, .. }] = sent(&effects)[..] else { panic!("{effects:?}") };
        assert_eq!((path.as_str(), value.as_str()), ("/models/planner", Some("claude-opus-4-8")));
        assert!(app.dialog.is_none());
    }

    #[test]
    fn an_agents_effort_is_chosen_with_its_model() {
        let (mut app, _) = open_app(&[]);
        at_field(&mut app, "/models/worker");
        app.on_daemon(DaemonMsg::Providers { list: vec![listed(Provider::Claude, &["opus", "sonnet"])] });
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Home);
        press(&mut app, KeyCode::Left);
        let Some(Dialog::ModelPick(pick)) = &app.dialog else { panic!() };
        assert_eq!(pick.effort.as_ref().unwrap().level, "high", "the last one opus takes");
        let effects = press(&mut app, KeyCode::Enter);
        let changes: Vec<_> = sent(&effects).into_iter().map(|m| if let ClientMsg::ChangeSetting { path, value, .. } = m { (path.as_str(), value.as_str()) } else { panic!("{m:?}") }).collect();
        assert_eq!(changes, [("/models/worker", Some("opus")), ("/capabilities/worker/effort", Some("high"))]);

        // The Fetcher isn't an agent of a card: no effort.
        at_field(&mut app, "/models/fetcher");
        press(&mut app, KeyCode::Enter);
        assert!(matches!(&app.dialog, Some(Dialog::ModelPick(p)) if p.effort.is_none()));
    }

    #[test]
    fn an_opencode_model_may_go_back_to_its_default() {
        let (mut app, _) = open_app(&[]);
        at_field(&mut app, "/opencode/worker");
        app.on_daemon(DaemonMsg::Providers { list: vec![listed(Provider::Opencode, &["opencode-go/kimi-k3", "opencode-go/glm-5.4"])] });
        press(&mut app, KeyCode::Enter);
        let Some(Dialog::ModelPick(pick)) = app.dialog.clone() else { panic!() };
        let rows = app.model_pick_rows(&pick);
        assert_eq!(rows[0].value, None);
        assert!(rows[0].current, "empty now: its default");
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        let effects = press(&mut app, KeyCode::Enter);
        let [ClientMsg::ChangeSetting { path, value, .. }] = sent(&effects)[..] else { panic!("{effects:?}") };
        assert_eq!((path.as_str(), value.as_str()), ("/opencode/worker", Some("opencode-go/glm-5.4")));
    }
}

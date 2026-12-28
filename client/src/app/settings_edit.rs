//! Editing one setting: the editor (typed text, or a choice), sending only that field, and
//! what became of it (`Saving…`, saved, or why not).

use serde_json::Value;
use tasktrail_proto::{AgentRole, ClientMsg, GlobalSettings, ProjectId, ProjectSettings, Provider};

use super::{App, Dialog, Effect};
use crate::keys::{Key, KeyCode};
use crate::settings::{self, FieldDef, Kind, Tab, GLOBAL_FIELDS, PROJECT_FIELDS};
use crate::text::TextInput;

/// How a setting's new value is picked.
#[derive(Debug, Clone)]
pub enum Editor {
    Text(TextInput),
    Choice { options: Vec<Value>, cursor: usize },
}

/// The editor of one setting.
#[derive(Debug, Clone)]
pub struct SettingEdit {
    /// The project it was opened for; `None`: all projects. It saves there, whatever
    /// is open by then.
    pub project: Option<ProjectId>,
    pub tab: Tab,
    pub def: FieldDef,
    /// The value when the editor opened: what the change is made against.
    pub was: Value,
    pub editor: Editor,
    pub error: Option<String>,
    /// The data folder is asked about once more before it is saved.
    pub confirm: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveState {
    Saving,
    Saved,
    /// Why not, and what was typed, to try again with.
    Failed { error: String, draft: String },
}

/// What became of the last change to one setting.
#[derive(Debug, Clone)]
pub struct Save {
    pub request: u64,
    pub project: Option<ProjectId>,
    pub path: &'static str,
    pub label: &'static str,
    pub draft: String,
    pub state: SaveState,
}

/// A choice as its row in the editor says it.
pub fn option_label(value: &Value) -> String {
    match value {
        Value::Bool(b) => if *b { "on" } else { "off" }.into(),
        Value::String(s) => s.clone(),
        Value::Null => "default".into(),
        other => other.to_string(),
    }
}

impl App {
    /// The project a tab's settings belong to; `None` for All projects.
    fn settings_owner(&self, tab: Tab) -> Option<ProjectId> {
        if tab == Tab::Project {
            self.project_id()
        } else {
            None
        }
    }

    /// What became of the last change to this setting, if one was made.
    pub fn setting_save(&self, tab: Tab, path: &str) -> Option<&SaveState> {
        let owner = self.settings_owner(tab);
        self.settings.saves.iter().find(|s| s.project == owner && s.path == path).map(|s| &s.state)
    }

    fn setting_now(&self, tab: Tab, path: &str) -> Option<Value> {
        self.settings_value(tab)?.pointer(path).cloned()
    }

    fn still_saving(&mut self, tab: Tab, def: &FieldDef) -> bool {
        let saving = self.setting_save(tab, def.path) == Some(&SaveState::Saving);
        if saving {
            self.message = Some(format!("Still saving {}…", def.label));
        }
        saving
    }

    /// Enter or Space on a setting that isn't a model: Space flips an on/off one at once,
    /// anything else opens its editor.
    pub(super) fn edit_setting(&mut self, tab: Tab, def: FieldDef, space: bool) -> Vec<Effect> {
        if self.still_saving(tab, &def) {
            return vec![];
        }
        let (Some(value), Some(was)) = (self.settings_value(tab), self.setting_now(tab, def.path)) else { return vec![] };
        if space && def.kind == Kind::Bool {
            let next = Value::Bool(!was.as_bool().unwrap_or(false));
            let draft = option_label(&next);
            let project = self.settings_owner(tab);
            return match self.send_setting(project, tab, def, was, next, draft) {
                Ok(effects) => effects,
                Err(e) => {
                    self.message = Some(format!("Not saved: {e}"));
                    vec![]
                }
            };
        }
        // A change that was refused is tried again with what was typed.
        let (draft, error) = match self.setting_save(tab, def.path) {
            Some(SaveState::Failed { error, draft }) => (Some(draft.clone()), Some(error.clone())),
            _ => (None, None),
        };
        let options: Option<Vec<Value>> = match def.kind {
            Kind::Bool => Some(vec![Value::Bool(true), Value::Bool(false)]),
            Kind::Effort => Some(self.effort_options(def.path, &was)),
            Kind::Choice(all) => Some(all.iter().map(|o| Value::String((*o).into())).collect()),
            _ => None,
        };
        let editor = match options {
            Some(options) => {
                let at = draft.unwrap_or_else(|| option_label(&was));
                let cursor = options.iter().position(|o| option_label(o) == at).unwrap_or(0);
                Editor::Choice { options, cursor }
            }
            None => Editor::Text(TextInput::new(&draft.unwrap_or_else(|| settings::edit_text(&value, &def)))),
        };
        let project = self.settings_owner(tab);
        self.dialog = Some(Dialog::SettingEdit(Box::new(SettingEdit { project, tab, def, was, editor, error, confirm: false })));
        if def.kind == Kind::Effort {
            return self.want_providers();
        }
        vec![]
    }

    /// The CLI and model an effort setting's levels come from: the agent's model on the
    /// provider in use (opencode takes no effort, so Claude's then).
    pub fn effort_model(&self, path: &str) -> Option<(Provider, String)> {
        let role = match path {
            "/capabilities/planner/effort" => AgentRole::Planner,
            "/capabilities/worker/effort" => AgentRole::Worker,
            "/capabilities/reviewer/effort" => AgentRole::Reviewer,
            _ => return None,
        };
        let provider = Some(self.default_provider()).filter(|p| *p != Provider::Opencode).unwrap_or_default();
        Some((provider, self.default_model(provider, role).unwrap_or_default()))
    }

    /// The default, then the levels the model offers; the value now stays in the list also
    /// when the model doesn't offer it.
    fn effort_options(&self, path: &str, was: &Value) -> Vec<Value> {
        let levels = self.effort_model(path).map(|(p, m)| self.effort_choices(p, &m)).unwrap_or_default();
        let mut out = vec![Value::Null];
        out.extend(levels.into_iter().map(Value::String));
        if was.as_str() != Some("") && !out.contains(was) {
            out.push(was.clone());
        }
        out
    }

    /// The providers' lists came: an open effort setting offers the model's own levels.
    pub(super) fn refresh_effort_edit(&mut self) {
        let Some(Dialog::SettingEdit(edit)) = &self.dialog else { return };
        if edit.def.kind != Kind::Effort {
            return;
        }
        let options = self.effort_options(edit.def.path, &edit.was);
        if let Some(Dialog::SettingEdit(edit)) = &mut self.dialog {
            if let Editor::Choice { options: old, cursor } = &mut edit.editor {
                *cursor = options.iter().position(|o| *o == old[*cursor]).unwrap_or(0);
                *old = options;
            }
        }
    }

    /// Sends one field, after the checks the whole settings must pass; `Err`: why not.
    fn send_setting(&mut self, project: Option<ProjectId>, tab: Tab, def: FieldDef, was: Value, next: Value, draft: String) -> Result<Vec<Effect>, String> {
        let mut whole = self.settings_value(tab).ok_or("the settings aren't here yet")?;
        let field = whole.pointer_mut(def.path).ok_or("there is no such setting")?;
        *field = next.clone();
        let problems = match tab {
            Tab::Project => serde_json::from_value::<ProjectSettings>(whole).map_err(|e| e.to_string())?.problems(),
            _ => serde_json::from_value::<GlobalSettings>(whole).map_err(|e| e.to_string())?.problems(),
        };
        if !problems.is_empty() {
            return Err(problems.join("; "));
        }
        self.settings.requests += 1;
        let request = self.settings.requests;
        self.settings.saves.retain(|s| s.project != project || s.path != def.path);
        self.settings.saves.push(Save { request, project: project.clone(), path: def.path, label: def.label, draft, state: SaveState::Saving });
        Ok(vec![Effect::Send(ClientMsg::ChangeSetting { project, path: def.path.into(), was, value: next, request })])
    }

    /// Saves typed text (also a picked model) into a field, as it was when `was` was seen.
    pub(super) fn save_text(&mut self, project: Option<ProjectId>, tab: Tab, def: FieldDef, was: Value, text: &str) -> Result<Vec<Effect>, String> {
        if matches!(def.kind, Kind::Text | Kind::Model { optional: false, .. }) && text.trim().is_empty() {
            return Err(format!("{} can't be empty", def.label));
        }
        let mut whole = self.settings_value(tab).ok_or("the settings aren't here yet")?;
        settings::set_text(&mut whole, &def, text)?;
        let next = whole.pointer(def.path).cloned().ok_or("there is no such setting")?;
        if next == was {
            return Ok(vec![]);
        }
        self.send_setting(project, tab, def, was, next, text.to_string())
    }

    /// The field `path` of a tab, shown or not.
    pub(super) fn field_def(tab: Tab, path: &str) -> Option<FieldDef> {
        let all = if tab == Tab::Project { PROJECT_FIELDS } else { GLOBAL_FIELDS };
        all.iter().find(|f| f.path == path).copied()
    }

    pub(super) fn on_key_setting_edit(&mut self, mut edit: Box<SettingEdit>, key: Key) -> Vec<Effect> {
        if key.code == KeyCode::Esc {
            return vec![];
        }
        let enter = key.code == KeyCode::Enter;
        match &mut edit.editor {
            Editor::Text(input) if !enter => {
                if input.on_key(&key) {
                    (edit.error, edit.confirm) = (None, false);
                }
            }
            Editor::Choice { options, cursor } if !enter => match key.code {
                KeyCode::Up | KeyCode::Left | KeyCode::Char('k') => *cursor = cursor.saturating_sub(1),
                KeyCode::Down | KeyCode::Right | KeyCode::Char('j' | ' ') => *cursor = (*cursor + 1).min(options.len() - 1),
                _ => {}
            },
            Editor::Text(input) => {
                let text = input.text();
                if edit.def.path == "/data_folder" && !edit.confirm && edit.was.as_str() != Some(text.trim()) {
                    edit.confirm = true;
                } else {
                    match self.save_text(edit.project.clone(), edit.tab, edit.def, edit.was.clone(), &text) {
                        Ok(effects) => return effects,
                        Err(e) => edit.error = Some(e),
                    }
                }
            }
            Editor::Choice { options, cursor } => {
                let next = options[*cursor].clone();
                if next == edit.was {
                    return vec![];
                }
                let draft = option_label(&next);
                match self.send_setting(edit.project.clone(), edit.tab, edit.def, edit.was.clone(), next, draft) {
                    Ok(effects) => return effects,
                    Err(e) => edit.error = Some(e),
                }
            }
        }
        self.dialog = Some(Dialog::SettingEdit(edit));
        vec![]
    }

    /// The daemon's answer to a change.
    pub(super) fn on_setting_saved(&mut self, request: u64, error: Option<String>) -> Vec<Effect> {
        let Some(save) = self.settings.saves.iter_mut().find(|s| s.request == request) else { return vec![] };
        // A project's change brings its own news; an all-projects store folder doesn't.
        let stale = error.is_none() && save.project.is_none() && save.path.starts_with("/deps/");
        let scope = if save.project.is_some() { "this project" } else { "all projects" };
        match error {
            None => {
                save.state = SaveState::Saved;
                self.message = Some(format!("Saved {} for {scope}", save.label));
            }
            Some(error) => {
                self.message = Some(format!("Not saved: {}: {error}", save.label));
                save.state = SaveState::Failed { error, draft: save.draft.clone() };
            }
        }
        match self.project_id() {
            Some(project) if stale => vec![Effect::Send(ClientMsg::GetDepsStatus { project })],
            _ => vec![],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::open_app;
    use super::*;
    use tasktrail_proto::DaemonMsg;

    fn press(app: &mut App, code: KeyCode) -> Vec<Effect> {
        app.on_key(Key::plain(code))
    }

    fn settings_open(path: &str) -> App {
        let (mut app, _) = open_app(&[]);
        press(&mut app, KeyCode::Char('s'));
        app.on_daemon(DaemonMsg::Config { settings: GlobalSettings::default(), groups: Default::default() });
        app.settings.advanced = true;
        app.settings.row = app.settings_fields(Tab::Project).iter().position(|f| f.path == path).unwrap();
        app
    }

    fn change(effects: &[Effect]) -> (String, Value, Value, u64) {
        let [Effect::Send(ClientMsg::ChangeSetting { path, was, value, request, .. })] = effects else { panic!("{effects:?}") };
        (path.clone(), was.clone(), value.clone(), *request)
    }

    #[test]
    fn a_change_sends_one_field_and_says_how_it_went() {
        let mut app = settings_open("/review_rounds");
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Backspace);
        press(&mut app, KeyCode::Char('5'));
        let (path, was, value, request) = change(&press(&mut app, KeyCode::Enter));
        assert_eq!((path.as_str(), was, value), ("/review_rounds", Value::from(3), Value::from(5)));
        assert_eq!(app.setting_save(Tab::Project, "/review_rounds"), Some(&SaveState::Saving));
        // Not twice while the first is on its way.
        assert!(press(&mut app, KeyCode::Enter).is_empty() && app.dialog.is_none());

        app.on_daemon(DaemonMsg::SettingSaved { request, error: Some("it was changed meanwhile, to 1".into()) });
        assert!(app.message.as_deref().unwrap().contains("changed meanwhile"));
        // What was typed is still there to try again.
        press(&mut app, KeyCode::Enter);
        let Some(Dialog::SettingEdit(edit)) = &app.dialog else { panic!("{:?}", app.dialog) };
        assert!(matches!(&edit.editor, Editor::Text(i) if i.text() == "5") && edit.error.is_some());
        let (.., request) = change(&press(&mut app, KeyCode::Enter));
        app.on_daemon(DaemonMsg::SettingSaved { request, error: None });
        assert_eq!(app.setting_save(Tab::Project, "/review_rounds"), Some(&SaveState::Saved));
    }

    #[test]
    fn bad_values_stay_in_the_editor_and_choices_are_drafts_until_enter() {
        let mut app = settings_open("/review_rounds");
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Char('x'));
        assert!(press(&mut app, KeyCode::Enter).is_empty());
        let Some(Dialog::SettingEdit(edit)) = &app.dialog else { panic!() };
        assert!(edit.error.as_deref().unwrap().contains("not a number"));
        press(&mut app, KeyCode::Esc);

        let mut app = settings_open("/review_gate");
        press(&mut app, KeyCode::Enter);
        // Stepping through the choices writes nothing; Esc leaves it as it was.
        assert!(press(&mut app, KeyCode::Down).is_empty() && press(&mut app, KeyCode::Up).is_empty());
        assert!(press(&mut app, KeyCode::Esc).is_empty() && app.dialog.is_none());
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Down);
        assert_eq!(change(&press(&mut app, KeyCode::Enter)).0, "/review_gate");

        // Space flips an on/off setting at once.
        let mut app = settings_open("/ports/enabled");
        assert_eq!(change(&press(&mut app, KeyCode::Char(' '))).2, Value::Bool(false));
    }

    #[test]
    fn an_effort_is_picked_from_what_the_model_offers() {
        use tasktrail_proto::ProviderInfo;
        let mut app = settings_open("/capabilities/worker/effort");
        let labels = |app: &App| {
            let Some(Dialog::SettingEdit(e)) = &app.dialog else { panic!("{:?}", app.dialog) };
            let Editor::Choice { options, .. } = &e.editor else { panic!("typed text: {e:?}") };
            options.iter().map(option_label).collect::<Vec<_>>()
        };
        // Nothing listed yet: the daemon is asked, and the open list follows its answer.
        let effects = press(&mut app, KeyCode::Enter);
        assert!(matches!(effects[..], [Effect::Send(ClientMsg::ListProviders { .. })]), "{effects:?}");
        let (provider, model) = app.effort_model("/capabilities/worker/effort").unwrap();
        let levels: Vec<String> = ["low", "medium", "high", "max"].map(String::from).to_vec();
        let info = ProviderInfo { provider, version: Some("1".into()), problem: None, models: vec![model.clone(), "tiny".into()], labels: Default::default(), efforts: [(model, levels)].into() };
        app.on_daemon(DaemonMsg::Providers { list: vec![info] });
        assert_eq!(labels(&app), ["default", "low", "medium", "high", "max"]);
        for _ in 0..4 {
            press(&mut app, KeyCode::Down);
        }
        let (path, was, value, _) = change(&press(&mut app, KeyCode::Enter));
        assert_eq!((path.as_str(), was, value), ("/capabilities/worker/effort", Value::Null, Value::from("max")));
    }

    #[test]
    fn the_data_folder_is_asked_about_before_it_is_saved() {
        let mut app = settings_open("/review_rounds");
        press(&mut app, KeyCode::Right);
        app.settings.row = app.settings_fields(Tab::Global).iter().position(|f| f.path == "/data_folder").unwrap();
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Char('x'));
        assert!(press(&mut app, KeyCode::Enter).is_empty());
        assert!(matches!(&app.dialog, Some(Dialog::SettingEdit(e)) if e.confirm));
        assert_eq!(change(&press(&mut app, KeyCode::Enter)).0, "/data_folder");
    }
}

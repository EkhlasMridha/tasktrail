//! The settings screen's keys and dialogs: this project's settings, global settings,
//! profiles and linked groups (PLAN.md, Steps 10 and 11).

use serde_json::Value;
use tasktrail_proto::{ClientMsg, GlobalSettings, ProjectSettings};

use super::{App, Dialog, Effect, InputPurpose, ProjectStatus, Screen};
use crate::keys::{Key, KeyCode};
use crate::settings::{self, FieldDef, GroupRow, Kind, Tab, GLOBAL_FIELDS, PROJECT_FIELDS};
use crate::text::TextInput;

impl App {
    pub(super) fn open_settings(&mut self) -> Vec<Effect> {
        self.screen = Screen::Settings;
        if self.model().is_none() && self.settings.tab == Tab::Project {
            self.settings.tab = Tab::Global;
        }
        // Always ask: another window may have changed them.
        vec![Effect::Send(ClientMsg::GetConfig), Effect::Send(ClientMsg::GetRules { project: self.project_id() })]
    }

    /// The fields of a settings tab (none for groups).
    pub fn settings_fields(tab: Tab) -> &'static [FieldDef] {
        match tab {
            Tab::Project => PROJECT_FIELDS,
            Tab::Global => GLOBAL_FIELDS,
            Tab::Groups | Tab::Rules | Tab::Events => &[],
        }
    }

    /// The settings a tab edits, as JSON.
    pub fn settings_value(&self, tab: Tab) -> Option<Value> {
        match tab {
            Tab::Project => self.model().and_then(|m| serde_json::to_value(&m.meta.settings).ok()),
            Tab::Global => self.config.as_ref().and_then(|c| serde_json::to_value(&c.settings).ok()),
            Tab::Groups | Tab::Rules | Tab::Events => None,
        }
    }

    pub fn group_rows(&self) -> Vec<GroupRow> {
        match &self.config {
            Some(c) => settings::group_rows(c, self.model().map(|m| &m.meta)),
            None => vec![],
        }
    }

    pub(super) fn settings_len(&self) -> usize {
        match self.settings.tab {
            Tab::Groups => self.group_rows().len(),
            Tab::Rules => self.rules_rows().len(),
            Tab::Events => self.event_rows().len(),
            tab => Self::settings_fields(tab).len(),
        }
    }

    pub(super) fn clamp_settings_row(&mut self) {
        self.settings.row = self.settings.row.min(self.settings_len().saturating_sub(1));
        if self.settings.tab == Tab::Rules {
            self.settle_rules_row();
        }
    }

    pub(super) fn on_key_settings(&mut self, key: Key) -> Vec<Effect> {
        let tabs: Vec<Tab> = Tab::ALL.into_iter().filter(|t| !matches!(t, Tab::Project | Tab::Events) || self.model().is_some()).collect();
        let at = tabs.iter().position(|t| *t == self.settings.tab).unwrap_or(0);
        if self.settings.tab == Tab::Rules {
            if let Some(effects) = self.on_key_rules_nav(key) {
                return effects;
            }
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.screen = Screen::Board,
            KeyCode::Left | KeyCode::Char('h') | KeyCode::BackTab => {
                self.settings.tab = tabs[(at + tabs.len() - 1) % tabs.len()];
                self.settings.row = 0;
                self.clamp_settings_row();
            }
            KeyCode::Right | KeyCode::Char('l') | KeyCode::Tab => {
                self.settings.tab = tabs[(at + 1) % tabs.len()];
                self.settings.row = 0;
                self.clamp_settings_row();
            }
            KeyCode::Up | KeyCode::Char('k') => self.settings.row = self.settings.row.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                self.settings.row = (self.settings.row + 1).min(self.settings_len().saturating_sub(1))
            }
            KeyCode::Char('?') => self.dialog = Some(Dialog::Help { scroll: 0 }),
            _ => {
                return match self.settings.tab {
                    Tab::Groups => self.on_key_groups(key),
                    Tab::Rules => self.on_key_rules(key),
                    Tab::Events => self.on_key_events(key),
                    tab => self.on_key_fields(tab, key),
                }
            }
        }
        vec![]
    }

    fn on_key_fields(&mut self, tab: Tab, key: Key) -> Vec<Effect> {
        if tab == Tab::Project && key.code == KeyCode::Char('p') {
            self.dialog = Some(Dialog::PickProfile { index: 0, for_init: false });
            return vec![];
        }
        if !matches!(key.code, KeyCode::Enter | KeyCode::Char(' ')) {
            return vec![];
        }
        let Some(def) = Self::settings_fields(tab).get(self.settings.row) else { return vec![] };
        let Some(mut value) = self.settings_value(tab) else { return vec![] };
        if settings::step(&mut value, def) {
            return self.save_settings(tab, value);
        }
        self.dialog = Some(Dialog::Input {
            purpose: InputPurpose::Field(tab, self.settings.row),
            title: def.label.to_string(),
            input: TextInput::new(&settings::edit_text(&value, def)),
        });
        vec![]
    }

    /// Checks edited settings and sends them; problems stay on screen instead.
    fn save_settings(&mut self, tab: Tab, value: Value) -> Vec<Effect> {
        let msg = match tab {
            Tab::Project => match serde_json::from_value::<ProjectSettings>(value) {
                Ok(s) if s.problems().is_empty() => {
                    self.project_id().map(|project| ClientMsg::SetProjectSettings { project, settings: Box::new(s) })
                }
                Ok(s) => return self.problem(s.problems().join("; ")),
                Err(e) => return self.problem(e.to_string()),
            },
            Tab::Global => match serde_json::from_value::<GlobalSettings>(value) {
                Ok(s) if s.problems().is_empty() => Some(ClientMsg::SetGlobalSettings { settings: Box::new(s) }),
                Ok(s) => return self.problem(s.problems().join("; ")),
                Err(e) => return self.problem(e.to_string()),
            },
            Tab::Groups | Tab::Rules | Tab::Events => None,
        };
        msg.map(|m| vec![Effect::Send(m)]).unwrap_or_default()
    }

    fn problem(&mut self, text: String) -> Vec<Effect> {
        self.message = Some(format!("Not saved: {text}"));
        vec![]
    }

    fn on_key_groups(&mut self, key: Key) -> Vec<Effect> {
        let rows = self.group_rows();
        let selected = rows.get(self.settings.row).cloned();
        let group_of = |row: &Option<GroupRow>| match row {
            Some(GroupRow::Group { name, .. }) | Some(GroupRow::Project { group: name, .. }) => Some(name.clone()),
            None => None,
        };
        match key.code {
            KeyCode::Char('n') => {
                self.dialog = Some(Dialog::Input {
                    purpose: InputPurpose::NewGroup,
                    title: "New linked group".into(),
                    input: TextInput::default(),
                })
            }
            KeyCode::Char('+') => {
                let Some(group) = group_of(&selected) else {
                    self.message = Some("Make a group first (n).".into());
                    return vec![];
                };
                let Some(meta) = self.model().map(|m| m.meta.clone()) else {
                    self.message = Some("Open a project to add it to a group.".into());
                    return vec![];
                };
                let (name, _) = settings::repo_entry(&meta);
                self.dialog = Some(Dialog::Input {
                    purpose: InputPurpose::JoinGroup(group.clone()),
                    title: format!("Add this repo to {group} as"),
                    input: TextInput::new(&name),
                });
            }
            KeyCode::Char('m') => {
                if let Some(GroupRow::Project { group, name, .. }) = selected {
                    return self.change_groups(|g, _| g.set_mother(&group, &name).map(|()| vec![]));
                }
            }
            KeyCode::Char('d') | KeyCode::Delete => match selected {
                Some(GroupRow::Group { name, .. }) => {
                    self.dialog = Some(Dialog::ConfirmGroupRemove { group: name, project: None })
                }
                Some(GroupRow::Project { group, name, .. }) => {
                    self.dialog = Some(Dialog::ConfirmGroupRemove { group, project: Some(name) })
                }
                None => {}
            },
            _ => {}
        }
        vec![]
    }

    /// Applies a group change to a copy, and sends it if it worked; the daemon checks
    /// the result again before saving.
    fn change_groups(
        &mut self,
        change: impl FnOnce(&mut tasktrail_proto::Groups, tasktrail_core::settings::PortDefaults) -> anyhow::Result<Vec<String>>,
    ) -> Vec<Effect> {
        let Some(config) = &self.config else { return vec![] };
        let mut groups = config.groups.clone();
        let defaults = config.settings.ports;
        match change(&mut groups, defaults) {
            Err(e) => self.problem(format!("{e:#}")),
            Ok(warnings) => {
                let problems = groups.problems(defaults);
                if !problems.is_empty() {
                    return self.problem(problems.join("; "));
                }
                self.message = warnings.into_iter().next();
                vec![Effect::Send(ClientMsg::SetGroups { groups })]
            }
        }
    }

    pub(super) fn on_key_settings_dialog(&mut self, key: Key) -> Vec<Effect> {
        let Some(dialog) = self.dialog.take() else { return vec![] };
        match dialog {
            Dialog::Input { purpose, title, mut input } => match key.code {
                KeyCode::Esc => {}
                KeyCode::Enter => return self.finish_input(purpose, &input.text()),
                _ => {
                    input.on_key(&key);
                    self.dialog = Some(Dialog::Input { purpose, title, input });
                }
            },
            Dialog::PickProfile { index, for_init } => {
                let count = self.config.as_ref().map_or(0, |c| c.profiles.len());
                match key.code {
                    KeyCode::Esc => {}
                    KeyCode::Up | KeyCode::Char('k') => {
                        self.dialog = Some(Dialog::PickProfile { index: index.saturating_sub(1), for_init })
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        self.dialog = Some(Dialog::PickProfile { index: (index + 1).min(count.saturating_sub(1)), for_init })
                    }
                    KeyCode::Enter => {
                        let Some(name) = self.config.as_ref().and_then(|c| c.profiles.get(index)).map(|p| p.name.clone()) else {
                            self.dialog = Some(Dialog::PickProfile { index, for_init });
                            return vec![];
                        };
                        let msg = if for_init {
                            match (&self.project, &self.path) {
                                (ProjectStatus::Missing { .. }, Some(path)) => {
                                    Some(ClientMsg::InitProject { path: path.clone(), profile: Some(name) })
                                }
                                _ => None,
                            }
                        } else {
                            self.project_id().map(|project| ClientMsg::ApplyProfile { project, profile: name })
                        };
                        return msg.map(|m| vec![Effect::Send(m)]).unwrap_or_default();
                    }
                    _ => self.dialog = Some(Dialog::PickProfile { index, for_init }),
                }
            }
            Dialog::ConfirmGroupRemove { group, project } => {
                if matches!(key.code, KeyCode::Char('y') | KeyCode::Enter) {
                    return self.change_groups(|g, _| match &project {
                        Some(p) => g.remove_project(&group, p).map(|()| vec![]),
                        None => g.remove_group(&group).map(|_| vec![]),
                    });
                }
            }
            Dialog::ConfirmRuleRemove { index, .. } => {
                if matches!(key.code, KeyCode::Char('y') | KeyCode::Enter) {
                    return self.remove_rule(index);
                }
            }
            Dialog::ConfirmAgentRemove { .. } => {
                if matches!(key.code, KeyCode::Char('y') | KeyCode::Enter) {
                    return self.remove_agent();
                }
            }
            other => self.dialog = Some(other),
        }
        vec![]
    }

    fn finish_input(&mut self, purpose: InputPurpose, text: &str) -> Vec<Effect> {
        match purpose {
            InputPurpose::Field(tab, index) => {
                let Some(def) = Self::settings_fields(tab).get(index) else { return vec![] };
                let Some(mut value) = self.settings_value(tab) else { return vec![] };
                if let Err(e) = settings::set_text(&mut value, def, text) {
                    return self.problem(e);
                }
                if def.kind == Kind::Text && text.trim().is_empty() {
                    return self.problem(format!("{} can't be empty", def.label));
                }
                self.save_settings(tab, value)
            }
            InputPurpose::NewGroup => {
                let name = text.trim().to_string();
                self.change_groups(|g, _| g.add_group(&name).map(|()| vec![]))
            }
            InputPurpose::JoinGroup(group) => {
                let Some(meta) = self.model().map(|m| m.meta.clone()) else { return vec![] };
                let (_, repo) = settings::repo_entry(&meta);
                let name = text.trim().to_string();
                self.change_groups(|g, defaults| g.add_project(&group, &name, repo, defaults))
            }
            purpose @ (InputPurpose::RuleJob | InputPurpose::RuleEdit(_) | InputPurpose::RuleTest | InputPurpose::NewAgent | InputPurpose::AgentBoard) => {
                self.finish_rules_input(purpose, text)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::open_app;
    use super::*;
    use tasktrail_proto::{DaemonMsg, ProfileInfo};

    fn sent(effects: &[Effect]) -> Vec<&ClientMsg> {
        effects.iter().filter_map(|e| if let Effect::Send(m) = e { Some(m) } else { None }).collect()
    }

    fn config(app: &mut App) {
        app.on_daemon(DaemonMsg::Config {
            settings: GlobalSettings::default(),
            groups: Default::default(),
            profiles: vec![
                ProfileInfo { name: "default".into(), description: String::new() },
                ProfileInfo { name: "financfy".into(), description: String::new() },
            ],
        });
    }

    fn press(app: &mut App, code: KeyCode) -> Vec<Effect> {
        app.on_key(Key::plain(code))
    }

    fn typing(app: &mut App, text: &str) {
        for c in text.chars() {
            press(app, KeyCode::Char(c));
        }
    }

    #[test]
    fn project_fields_toggle_edit_and_refuse_bad_values() {
        let (mut app, _) = open_app(&[]);
        let effects = press(&mut app, KeyCode::Char('s'));
        assert!(matches!(sent(&effects)[..], [ClientMsg::GetConfig, ClientMsg::GetRules { .. }]));
        config(&mut app);
        // "Ports per task branch" is a toggle.
        let row = PROJECT_FIELDS.iter().position(|f| f.path == "/ports/enabled").unwrap();
        for _ in 0..row {
            press(&mut app, KeyCode::Down);
        }
        let effects = press(&mut app, KeyCode::Enter);
        let [ClientMsg::SetProjectSettings { settings, .. }] = sent(&effects)[..] else { panic!("{effects:?}") };
        assert!(!settings.ports.enabled);

        // "Commit tag" without {id} is refused before sending.
        let row = PROJECT_FIELDS.iter().position(|f| f.path == "/commit/tag").unwrap();
        app.settings.row = row;
        press(&mut app, KeyCode::Enter);
        for _ in 0..10 {
            press(&mut app, KeyCode::Backspace);
        }
        typing(&mut app, "TAG ");
        assert!(press(&mut app, KeyCode::Enter).is_empty());
        assert!(app.message.as_deref().unwrap().contains("{id}"));

        // Applying a profile.
        press(&mut app, KeyCode::Char('p'));
        press(&mut app, KeyCode::Down);
        let effects = press(&mut app, KeyCode::Enter);
        assert!(matches!(sent(&effects)[..], [ClientMsg::ApplyProfile { profile, .. }] if profile == "financfy"));
    }

    #[test]
    fn groups_are_made_and_joined() {
        let (mut app, _) = open_app(&[]);
        press(&mut app, KeyCode::Char('s'));
        config(&mut app);
        press(&mut app, KeyCode::Right);
        press(&mut app, KeyCode::Right);
        assert_eq!(app.settings.tab, Tab::Groups);
        press(&mut app, KeyCode::Char('n'));
        typing(&mut app, "shop");
        let effects = press(&mut app, KeyCode::Enter);
        let [ClientMsg::SetGroups { groups }] = sent(&effects)[..] else { panic!() };
        let groups = groups.clone();
        app.on_daemon(DaemonMsg::Config { settings: GlobalSettings::default(), groups, profiles: vec![] });

        press(&mut app, KeyCode::Char('+'));
        let effects = press(&mut app, KeyCode::Enter);
        let [ClientMsg::SetGroups { groups }] = sent(&effects)[..] else { panic!("{:?}", app.message) };
        let shop = groups.get("shop").unwrap();
        assert_eq!(shop.parent, "repo");
        assert_eq!(shop.repos.get("repo").unwrap().slot, Some(0));
        let groups = groups.clone();
        app.on_daemon(DaemonMsg::Config { settings: GlobalSettings::default(), groups, profiles: vec![] });
        assert!(matches!(&app.group_rows()[1], GroupRow::Project { this_repo: true, mother: true, .. }));
    }

    #[test]
    fn init_asks_for_a_profile() {
        let mut app = App::new(Some("/r".into()), None);
        app.on_daemon(DaemonMsg::NoProject { path: "/r".into(), repo_root: Some("/r".into()), reason: "x".into() });
        let effects = press(&mut app, KeyCode::Char('i'));
        assert!(matches!(sent(&effects)[..], [ClientMsg::GetConfig]));
        config(&mut app);
        press(&mut app, KeyCode::Down);
        let effects = press(&mut app, KeyCode::Enter);
        assert!(matches!(sent(&effects)[..], [ClientMsg::InitProject { profile: Some(p), .. }] if p == "financfy"));
    }
}

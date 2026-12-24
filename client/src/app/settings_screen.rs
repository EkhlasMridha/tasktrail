//! The settings screen's keys and dialogs: this project's settings, global settings,
//! and linked groups (PLAN.md, Steps 10 and 11).

use serde_json::Value;
use tasktrail_proto::{ClientMsg, GlobalSettings, ProjectSettings};

use super::{App, Dialog, Effect, InputPurpose, Screen};
use crate::keys::{Key, KeyCode};
use crate::settings::{self, FieldDef, GroupRow, Kind, Tab, GLOBAL_FIELDS, PROJECT_FIELDS};
use crate::text::TextInput;

/// One search result: a setting, or a whole section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub label: &'static str,
    pub tab: Tab,
    /// The setting's place in the settings; `None`: the section itself.
    pub path: Option<&'static str>,
    /// What it applies to.
    pub place: String,
    pub advanced: bool,
}

impl App {
    pub(super) fn open_settings(&mut self) -> Vec<Effect> {
        self.screen = Screen::Settings;
        // Only what still needs the user stays: the changes that were refused.
        self.settings.saves.retain(|s| matches!(s.state, super::settings_edit::SaveState::Failed { .. }));
        if self.model().is_none() && self.settings.tab == Tab::Project {
            self.settings.tab = Tab::Global;
        }
        // Always ask: another window may have changed them.
        let mut effects = vec![Effect::Send(ClientMsg::GetConfig), Effect::Send(ClientMsg::GetRules { project: self.project_id() })];
        if let Some(project) = self.project_id() {
            effects.push(Effect::Send(ClientMsg::GetDepsStatus { project }));
        }
        effects
    }

    /// The fields of a settings tab (none for groups): the common ones, and the rarely
    /// used ones too once `a` has shown them.
    pub fn settings_fields(&self, tab: Tab) -> Vec<FieldDef> {
        let all: &[FieldDef] = match tab {
            Tab::Project => PROJECT_FIELDS,
            Tab::Global => GLOBAL_FIELDS,
            Tab::Groups | Tab::Links | Tab::Rules | Tab::Events => &[],
        };
        let mut out: Vec<FieldDef> = all.iter().filter(|f| self.settings.advanced || !f.advanced).copied().collect();
        // By heading, keeping the registry's order under each.
        out.sort_by_key(|f| settings::CATEGORIES.iter().position(|c| *c == settings::category(f)));
        out
    }

    /// What search finds for `query`, best first.
    pub fn settings_search(&self, query: &str) -> Vec<Found> {
        let project = self.model().map(|m| m.meta.name.clone());
        let here = match &project {
            Some(name) => format!("This project · {name}"),
            None => "This project · open one first".into(),
        };
        let mut out: Vec<(u8, Found)> = vec![];
        for (tab, fields, place) in [(Tab::Project, PROJECT_FIELDS, here.as_str()), (Tab::Global, GLOBAL_FIELDS, "All projects")] {
            for f in fields {
                if let Some(rank) = settings::field_rank(query, f) {
                    let found = Found { label: f.label, tab, path: Some(f.path), place: place.into(), advanced: f.advanced };
                    out.push((rank, found));
                }
            }
        }
        for (tab, words) in settings::SECTIONS {
            if let Some(rank) = settings::match_rank(query, tab.label(), words, "") {
                let place = if tab == Tab::Events && project.is_none() { "Section · open a project first" } else { "Open section" };
                out.push((rank, Found { label: tab.label(), tab, path: None, place: place.into(), advanced: false }));
            }
        }
        out.sort_by_key(|(rank, _)| *rank);
        out.into_iter().map(|(_, f)| f).collect()
    }

    /// Switches to another tab, back on the field it was left on.
    pub(super) fn go_to_tab(&mut self, tab: Tab) {
        let left = self.settings.tab;
        if let Some(path) = self.settings_fields(left).get(self.settings.row).map(|f| f.path) {
            self.settings.selected.retain(|(t, _)| *t != left);
            self.settings.selected.push((left, path));
        }
        self.settings.tab = tab;
        self.settings.row = 0;
        if let Some(path) = self.settings.selected.iter().find(|(t, _)| *t == tab).map(|(_, p)| *p) {
            self.select_setting(path);
        }
        self.clamp_settings_row();
    }

    /// Goes to a search result and selects it. Changes no setting. `query` carries along
    /// the agent it names to the agent tabs.
    fn show_found(&mut self, found: &Found, query: &str) -> bool {
        if matches!(found.tab, Tab::Project | Tab::Events) && self.model().is_none() {
            self.message = Some("Open a project first (P on the board)".into());
            return false;
        }
        if matches!(found.tab, Tab::Rules | Tab::Links) {
            let query = query.to_lowercase();
            let named = tasktrail_proto::RulesRole::BUILT_IN.into_iter().find(|r| query.contains(&r.name().to_lowercase()));
            if let Some(role) = named {
                self.settings.rules_role = role;
            }
        }
        self.go_to_tab(found.tab);
        if let Some(path) = found.path {
            self.settings.advanced |= found.advanced;
            self.select_setting(path);
        }
        self.clamp_settings_row();
        true
    }

    fn select_setting(&mut self, path: &str) {
        if let Some(row) = self.settings_fields(self.settings.tab).iter().position(|f| f.path == path) {
            self.settings.row = row;
        }
    }

    /// Where the selected value comes from, when this project leaves it to All projects.
    pub fn settings_inherited(&self, tab: Tab, def: &FieldDef) -> Option<String> {
        if tab != Tab::Project || !def.path.starts_with("/capabilities/") {
            return None;
        }
        let own = self.settings_value(Tab::Project)?;
        let own = settings::edit_text(&own, def);
        if !(own.is_empty() || own == "default") {
            return None;
        }
        let global = settings::edit_text(&self.settings_value(Tab::Global)?, def);
        Some(if global.is_empty() || global == "default" {
            "All projects leaves it as the CLI is set up.".into()
        } else {
            format!("Inherited from all projects: {global}.")
        })
    }

    /// The other limit on how many agents run, which this one is easy to mistake for.
    pub fn settings_related(&self, def: &FieldDef) -> Option<String> {
        let (tab, path) = match def.path {
            "/worktree_agents" => (Tab::Global, "/agents/max_workers"),
            "/agents/max_workers" => (Tab::Project, "/worktree_agents"),
            _ => return None,
        };
        let fields = if tab == Tab::Global { GLOBAL_FIELDS } else { PROJECT_FIELDS };
        let other = fields.iter().find(|f| f.path == path)?;
        let value = self.settings_value(tab).map(|v| format!(": {}", settings::show(&v, other))).unwrap_or_default();
        Some(format!("Related: {} · {}{value}", other.label, tab.label()))
    }

    /// How many settings `a` keeps out of sight right now.
    pub fn hidden_settings(&self, tab: Tab) -> usize {
        if self.settings.advanced {
            return 0;
        }
        match tab {
            Tab::Project => PROJECT_FIELDS.iter().filter(|f| f.advanced).count(),
            Tab::Global => GLOBAL_FIELDS.iter().filter(|f| f.advanced).count(),
            Tab::Groups | Tab::Links | Tab::Rules | Tab::Events => 0,
        }
    }

    /// The settings a tab edits, as JSON.
    pub fn settings_value(&self, tab: Tab) -> Option<Value> {
        match tab {
            Tab::Project => self.model().and_then(|m| serde_json::to_value(&m.meta.settings).ok()),
            Tab::Global => self.config.as_ref().and_then(|c| serde_json::to_value(&c.settings).ok()),
            Tab::Groups | Tab::Links | Tab::Rules | Tab::Events => None,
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
            Tab::Links => self.link_rows().len(),
            Tab::Rules => self.rules_rows().len(),
            Tab::Events => self.event_rows().len(),
            tab => self.settings_fields(tab).len(),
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
        if self.settings.tab == Tab::Links {
            if let Some(effects) = self.on_key_links_nav(key) {
                return effects;
            }
        }
        if key.code == KeyCode::Char('/') {
            self.dialog = Some(Dialog::SettingsSearch { input: TextInput::default(), index: 0 });
            return vec![];
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.screen = Screen::Board,
            KeyCode::Left | KeyCode::Char('h') | KeyCode::BackTab => {
                self.go_to_tab(tabs[(at + tabs.len() - 1) % tabs.len()]);
            }
            KeyCode::Right | KeyCode::Char('l') | KeyCode::Tab => {
                self.go_to_tab(tabs[(at + 1) % tabs.len()]);
            }
            KeyCode::Up | KeyCode::Char('k') => self.settings.row = self.settings.row.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                self.settings.row = (self.settings.row + 1).min(self.settings_len().saturating_sub(1))
            }
            KeyCode::Char('?') => self.dialog = Some(Dialog::Help { scroll: 0 }),
            _ => {
                return match self.settings.tab {
                    Tab::Groups => self.on_key_groups(key),
                    Tab::Links => self.on_key_links(key),
                    Tab::Rules => self.on_key_rules(key),
                    Tab::Events => self.on_key_events(key),
                    tab => self.on_key_fields(tab, key),
                }
            }
        }
        vec![]
    }

    fn on_key_fields(&mut self, tab: Tab, key: Key) -> Vec<Effect> {
        if let Some(effects) = self.on_key_deps(tab, key) {
            return effects;
        }
        if key.code == KeyCode::Char('a') {
            let selected = self.settings_fields(tab).get(self.settings.row).map(|f| f.path);
            self.settings.advanced = !self.settings.advanced;
            if let Some(path) = selected {
                self.select_setting(path);
            }
            self.clamp_settings_row();
            return vec![];
        }
        if !matches!(key.code, KeyCode::Enter | KeyCode::Char(' ')) {
            return vec![];
        }
        let Some(def) = self.settings_fields(tab).get(self.settings.row).copied() else { return vec![] };
        if let Kind::Model { provider, optional } = def.kind {
            return self.open_model_pick(tab, def, provider, optional);
        }
        self.edit_setting(tab, def, key.code == KeyCode::Char(' '))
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
            Dialog::SettingEdit(edit) => return self.on_key_setting_edit(edit, key),
            Dialog::SettingsSearch { mut input, mut index } => {
                let results = self.settings_search(&input.text());
                match key.code {
                    KeyCode::Esc => return vec![],
                    KeyCode::Enter => {
                        if results.get(index).is_some_and(|f| self.show_found(f, &input.text())) {
                            return vec![];
                        }
                    }
                    KeyCode::Up => index = index.saturating_sub(1),
                    KeyCode::Down => index = (index + 1).min(results.len().saturating_sub(1)),
                    _ => {
                        let before = input.text();
                        input.on_key(&key);
                        if input.text() != before {
                            index = 0;
                        }
                    }
                }
                self.dialog = Some(Dialog::SettingsSearch { input, index });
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
            Dialog::NewAgentType { mut index } => {
                match key.code {
                    KeyCode::Esc | KeyCode::Char('q') => return vec![],
                    KeyCode::Up | KeyCode::Down | KeyCode::Tab | KeyCode::BackTab | KeyCode::Char('j' | 'k') => index = 1 - index,
                    KeyCode::Enter => return self.name_new_agent(index == 0),
                    KeyCode::Char(c @ ('1' | '2')) => return self.name_new_agent(c == '1'),
                    _ => {}
                }
                self.dialog = Some(Dialog::NewAgentType { index });
            }
            other => self.dialog = Some(other),
        }
        vec![]
    }

    /// Ctrl+P: how many tasks from the top of To do to plan.
    pub(super) fn open_plan_next(&mut self) -> Vec<Effect> {
        if self.todo_cards().is_empty() {
            self.message = Some("Nothing waits on To do".into());
            return vec![];
        }
        self.dialog = Some(Dialog::Input {
            purpose: InputPurpose::PlanNext,
            title: format!("Plan how many tasks from To do? (the top ones, in order; {} wait, at most 10)", self.todo_cards().len()),
            input: TextInput::new(&self.todo_cards().len().min(3).to_string()),
        });
        vec![]
    }

    /// The cards on To do, in order, that no agent is working on.
    fn todo_cards(&self) -> Vec<tasktrail_proto::CardId> {
        let Some(m) = self.model() else { return vec![] };
        let Some(todo) = m.boards.iter().find(|b| b.kind == tasktrail_proto::BoardKind::Todo) else { return vec![] };
        todo.card_ids.iter().filter(|c| self.agent_sessions(c).is_empty()).cloned().collect()
    }

    /// Starts the Planner on the top `text` tasks of To do; the daemon moves each onto
    /// Planning first.
    fn plan_next(&mut self, text: &str) -> Vec<Effect> {
        let Ok(n) = text.trim().parse::<usize>() else {
            return self.problem("type a number, like 3".into());
        };
        if n == 0 || n > 10 {
            return self.problem("plan between 1 and 10 tasks at a time".into());
        }
        let (Some(project), cards) = (self.project_id(), self.todo_cards()) else { return vec![] };
        if let Some(why) = self.provider_problem(self.default_provider()) {
            self.message = Some(format!("The Planner can't start: {} is {why}", self.default_provider().name()));
            return vec![];
        }
        let (cols, rows) = self.term_area;
        let mut out = Vec::new();
        self.stay_on_board.clear();
        for card in cards.into_iter().take(n) {
            self.set_busy(&card, "starting the Planner…", super::busy::Until::Session);
            self.stay_on_board.insert(card.clone());
            out.push(Effect::Send(ClientMsg::StartAgent { project: project.clone(), card, role: tasktrail_proto::AgentRole::Planner, cols, rows }));
        }
        self.message = Some(format!("Planning {} task{}: each Planner moves its task onto Planning", out.len(), if out.len() == 1 { "" } else { "s" }));
        out
    }

    /// `t`: the branch the task is heading to, picked while triaging.
    pub(super) fn open_target(&mut self, card: tasktrail_proto::CardId) -> Vec<Effect> {
        let Some(m) = self.model() else { return vec![] };
        let branches: Vec<String> = m
            .boards
            .iter()
            .filter_map(|b| match &b.kind {
                tasktrail_proto::BoardKind::Destination { branch, .. } => Some(branch.clone()),
                _ => None,
            })
            .collect();
        if branches.is_empty() {
            self.message = Some("Add a branch column first (b): that is where a task can head to".into());
            return vec![];
        }
        let current = m.cards.get(&card).and_then(|c| c.target.clone()).unwrap_or_default();
        self.dialog = Some(Dialog::Input {
            purpose: InputPurpose::Target(card),
            title: format!("Heading to ({}; empty clears)", branches.join(", ")),
            input: TextInput::new(&current),
        });
        vec![]
    }

    pub(super) fn finish_input(&mut self, purpose: InputPurpose, text: &str) -> Vec<Effect> {
        match purpose {
            InputPurpose::Target(card) => {
                let Some(project) = self.project_id() else { return vec![] };
                let target = Some(text.trim().to_string()).filter(|t| !t.is_empty());
                self.message = Some(match &target {
                    Some(t) => format!("{card} is heading to {t}"),
                    None => format!("{card} has no target branch"),
                });
                vec![Effect::Send(ClientMsg::SetCardTarget { project, card, target })]
            }
            InputPurpose::Buffer(card) => {
                let Some(project) = self.project_id() else { return vec![] };
                let text = text.trim();
                let minutes = if text.is_empty() {
                    None
                } else {
                    match text.trim_end_matches('m').trim().parse::<u32>() {
                        Ok(n) => Some(n),
                        Err(_) => return self.problem(format!("\"{text}\" isn't a number of minutes")),
                    }
                };
                self.message = Some(match minutes {
                    Some(n) => format!("{card}: buffer {n} m"),
                    None => format!("{card}: buffer from the size's table"),
                });
                vec![Effect::Send(ClientMsg::SetCardBuffer { project, card, minutes })]
            }
            InputPurpose::PlanNext => self.plan_next(text),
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
            purpose @ (InputPurpose::RuleJob | InputPurpose::RuleEdit(_) | InputPurpose::RuleTest | InputPurpose::NewAgent { .. } | InputPurpose::AgentBoard | InputPurpose::Access(..)) => {
                self.finish_rules_input(purpose, text)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::open_app;
    use super::*;
    use tasktrail_proto::DaemonMsg;

    fn sent(effects: &[Effect]) -> Vec<&ClientMsg> {
        effects.iter().filter_map(|e| if let Effect::Send(m) = e { Some(m) } else { None }).collect()
    }

    fn config(app: &mut App) {
        app.on_daemon(DaemonMsg::Config {
            settings: GlobalSettings::default(),
            groups: Default::default(),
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
    fn the_data_folder_is_a_normal_setting_and_shows_where_the_data_is() {
        let (mut app, _) = open_app(&[]);
        press(&mut app, KeyCode::Char('s'));
        config(&mut app);
        assert!(!app.settings.advanced);
        let fields = app.settings_fields(Tab::Global);
        let f = fields.iter().find(|f| f.path == "/data_folder").expect("shown without the advanced settings");
        assert!(f.help.contains("any drive") && f.help.contains("restarts"), "{}", f.help);
        // The daemon sends the folder in use, so the row isn't empty by default.
        let settings = tasktrail_proto::GlobalSettings { data_folder: Some("C:\\TaskTrail\\data".into()), ..Default::default() };
        app.on_daemon(DaemonMsg::Config { settings, groups: Default::default() });
        let value = app.config.as_ref().and_then(|c| c.settings.data_folder.clone());
        assert_eq!(value.as_deref(), Some("C:\\TaskTrail\\data"));
    }

    #[test]
    fn a_commit_tag_without_the_id_is_refused_before_sending() {
        let (mut app, _) = open_app(&[]);
        press(&mut app, KeyCode::Char('s'));
        config(&mut app);
        app.settings.advanced = true;
        app.select_setting("/commit/tag");
        press(&mut app, KeyCode::Enter);
        for _ in 0..10 {
            press(&mut app, KeyCode::Backspace);
        }
        typing(&mut app, "TAG ");
        assert!(press(&mut app, KeyCode::Enter).is_empty());
        let Some(Dialog::SettingEdit(edit)) = &app.dialog else { panic!("{:?}", app.dialog) };
        assert!(edit.error.as_deref().unwrap().contains("{id}"));
    }

    #[test]
    fn a_refused_store_folder_is_fixed_with_one_key() {
        // PLAN-31, 31.3.2: the suggested folder on the project's drive, for the project (f)
        // or for every project on that drive (F); sharing turns on with it.
        let (mut app, _) = open_app(&[]);
        press(&mut app, KeyCode::Char('s'));
        config(&mut app);
        let project = app.model().unwrap().meta.id.clone();
        app.on_daemon(DaemonMsg::DepsStatus {
            project,
            status: tasktrail_proto::DepsStatusView { lines: vec!["Worktrees: D:\\ (on drive D:)".into()], refused: Some("on another drive".into()), suggestion: Some("D:\\.tasktrail-deps".into()), drive: Some("D:".into()) },
        });
        app.select_setting("/deps/shared");
        assert!(app.on_deps_field());
        let effects = press(&mut app, KeyCode::Char('f'));
        let [ClientMsg::SetProjectSettings { settings, .. }, ClientMsg::GetDepsStatus { .. }] = sent(&effects)[..] else { panic!("{effects:?}") };
        assert!(settings.deps.shared && settings.deps.store.as_deref() == Some("D:\\.tasktrail-deps"));
        let effects = press(&mut app, KeyCode::Char('F'));
        let [ClientMsg::SetGlobalSettings { settings: global }, ClientMsg::SetProjectSettings { settings, .. }, ClientMsg::GetDepsStatus { .. }] = sent(&effects)[..] else { panic!("{effects:?}") };
        assert_eq!(global.deps.drive_dirs.get("D:").map(String::as_str), Some("D:\\.tasktrail-deps"));
        assert!(settings.deps.shared && settings.deps.store.is_none());
    }

    #[test]
    fn search_finds_a_setting_and_shows_it_without_saving() {
        let (mut app, _) = open_app(&[]);
        press(&mut app, KeyCode::Char('s'));
        config(&mut app);
        let first = |app: &App, q: &str| app.settings_search(q)[0].path;
        // Everyday words, the CLI key, and a label all reach the field.
        assert_eq!(first(&app, "node_modules"), Some("/deps/shared"));
        assert_eq!(first(&app, "worktree_agents"), Some("/worktree_agents"));
        assert_eq!(first(&app, "dev.when_file"), Some("/dev/when_file"));
        assert_eq!(first(&app, "Dev command when"), Some("/dev/when_file"));
        let limits: Vec<_> = app.settings_search("worker limit").iter().filter_map(|f| f.path).collect();
        assert!(limits.contains(&"/worktree_agents") && limits.contains(&"/agents/max_workers"), "{limits:?}");
        assert!(app.settings_search("move card").iter().any(|f| f.tab == Tab::Rules));
        assert!(app.settings_search("ready to merge").iter().any(|f| f.tab == Tab::Events));

        // An advanced field: Enter shows and selects it, and sends nothing.
        press(&mut app, KeyCode::Char('/'));
        typing(&mut app, "dev.when_file");
        assert!(press(&mut app, KeyCode::Enter).is_empty());
        assert!(app.dialog.is_none() && app.settings.advanced);
        assert_eq!(app.settings_fields(app.settings.tab)[app.settings.row].path, "/dev/when_file");

        // `a` keeps the same field selected.
        app.select_setting("/review_rounds");
        press(&mut app, KeyCode::Char('a'));
        assert_eq!(app.settings_fields(app.settings.tab)[app.settings.row].path, "/review_rounds");

        // Nothing found: Enter does nothing, and Esc leaves the screen as it was.
        let before = (app.settings.tab, app.settings.row);
        press(&mut app, KeyCode::Char('/'));
        typing(&mut app, "zzzz");
        press(&mut app, KeyCode::Enter);
        assert!(matches!(app.dialog, Some(Dialog::SettingsSearch { .. })));
        press(&mut app, KeyCode::Esc);
        assert!(app.dialog.is_none() && app.screen == Screen::Settings);
        assert_eq!((app.settings.tab, app.settings.row), before);
    }

    #[test]
    fn tabs_keep_their_place_and_search_carries_the_agent() {
        let (mut app, _) = open_app(&[]);
        press(&mut app, KeyCode::Char('s'));
        config(&mut app);
        app.select_setting("/review_rounds");
        press(&mut app, KeyCode::Right);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Left);
        assert_eq!(app.settings_fields(Tab::Project)[app.settings.row].path, "/review_rounds");

        press(&mut app, KeyCode::Char('/'));
        typing(&mut app, "worker move card");
        press(&mut app, KeyCode::Enter);
        assert_eq!((app.settings.tab, app.settings.rules_role), (Tab::Rules, tasktrail_proto::RulesRole::Worker));
    }

    #[test]
    fn without_a_project_its_settings_are_found_but_not_opened() {
        let mut app = App::new(None, None);
        press(&mut app, KeyCode::Char('s'));
        config(&mut app);
        assert!(app.settings_search("dev command")[0].place.contains("open one first"));
        press(&mut app, KeyCode::Char('/'));
        typing(&mut app, "dev command");
        assert!(press(&mut app, KeyCode::Enter).is_empty());
        assert!(matches!(app.dialog, Some(Dialog::SettingsSearch { .. })));
        assert_eq!(app.settings.tab, Tab::Global);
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
        app.on_daemon(DaemonMsg::Config { settings: GlobalSettings::default(), groups });

        press(&mut app, KeyCode::Char('+'));
        let effects = press(&mut app, KeyCode::Enter);
        let [ClientMsg::SetGroups { groups }] = sent(&effects)[..] else { panic!("{:?}", app.message) };
        let shop = groups.get("shop").unwrap();
        assert_eq!(shop.parent, "repo");
        assert_eq!(shop.repos.get("repo").unwrap().slot, Some(0));
        let groups = groups.clone();
        app.on_daemon(DaemonMsg::Config { settings: GlobalSettings::default(), groups });
        assert!(matches!(&app.group_rows()[1], GroupRow::Project { this_repo: true, mother: true, .. }));
    }
}

impl App {
    /// The selected field is one of the shared dependencies settings (PLAN-31).
    pub fn on_deps_field(&self) -> bool {
        self.settings.tab == Tab::Project && self.settings_fields(Tab::Project).get(self.settings.row).is_some_and(|f| f.path.starts_with("/deps/"))
    }

    /// `f` uses the suggested folder as this project's store and turns sharing on; `F`
    /// sets it as the folder for that whole drive (31.3.2: one confirm).
    fn on_key_deps(&mut self, tab: Tab, key: Key) -> Option<Vec<Effect>> {
        // Settings → All projects: M moves the copies of old store folders (31.3.2).
        if tab == Tab::Global && key.code == KeyCode::Char('M') && self.settings_fields(Tab::Global).get(self.settings.row).is_some_and(|f| f.path.starts_with("/deps/")) {
            let olds = self.config.as_ref().map(|c| c.settings.deps.old_dirs.len()).unwrap_or(0);
            if olds == 0 {
                self.message = Some("No old shared dependencies folders to move copies from".into());
                return Some(vec![]);
            }
            self.message = Some("Moving existing copies into the new folder…".into());
            return Some(vec![Effect::Send(ClientMsg::MoveDepsCopies)]);
        }
        if tab != Tab::Project || !self.on_deps_field() || !matches!(key.code, KeyCode::Char('f') | KeyCode::Char('F')) {
            return None;
        }
        let status = self.deps_status.clone()?;
        let folder = status.suggestion.clone()?;
        let model = self.model()?;
        let project = model.meta.id.clone();
        let mut settings: ProjectSettings = model.meta.settings.clone();
        settings.deps.shared = true;
        let mut effects = vec![];
        if key.code == KeyCode::Char('F') {
            let drive = status.drive.clone()?;
            let mut global: GlobalSettings = self.config.as_ref()?.settings.clone();
            global.deps.drive_dirs.insert(drive.clone(), folder.clone());
            effects.push(Effect::Send(ClientMsg::SetGlobalSettings { settings: Box::new(global) }));
            self.message = Some(format!("{folder} is the shared dependencies folder for every project on {drive}"));
        } else {
            settings.deps.store = Some(folder.clone());
            self.message = Some(format!("{folder} is this project's shared dependencies folder"));
        }
        effects.push(Effect::Send(ClientMsg::SetProjectSettings { project: project.clone(), settings: Box::new(settings) }));
        effects.push(Effect::Send(ClientMsg::GetDepsStatus { project }));
        Some(effects)
    }
}

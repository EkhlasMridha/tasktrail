//! The settings screen's Agent rules tab (PLAN.md, 23.2): each agent's job and the rules
//! TaskTrail enforces on it, for all projects or for this one, and a box to test a call.

use tasktrail_core::rules::{self, Arrival, CustomAgent, Moves, Places, Rule, RuleKind, RulesFile, RulesRole};
use tasktrail_proto::{ClientMsg, RulesView};

use super::{App, Dialog, Effect, InputPurpose};
use crate::keys::{Key, KeyCode};
use crate::text::TextInput;

/// One line of the Rules tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RulesRow {
    /// One of the user's agents: its board's name and place; `own`: set in the shown file.
    Board { column: String, after: String, own: bool },
    Job(String),
    /// Where the agent may move its card and whether a card arriving starts it; `own`:
    /// set in the shown file (else what applies: the file for all projects, or the defaults).
    Moves { moves: Moves, own: bool },
    Rule(Rule),
}


impl App {
    pub(super) fn on_rules(&mut self, view: RulesView) {
        // Another project's rules: only the part for all projects is news here.
        if view.project.is_some() && view.project != self.project_id() {
            if let Some(mine) = self.rules.as_mut() {
                mine.global = view.global;
                mine.problems = view.problems;
            }
            return;
        }
        self.rules = Some(view);
        if self.settings.tab == crate::settings::Tab::Rules {
            self.clamp_settings_row();
        }
    }

    /// Whether the Rules tab shows this project's file.
    pub fn rules_here(&self) -> bool {
        self.settings.rules_here && self.model().is_some()
    }

    /// The rules file the Rules tab shows.
    pub fn rules_file(&self) -> Option<&RulesFile> {
        let view = self.rules.as_ref()?;
        Some(if self.rules_here() { &view.project_rules } else { &view.global })
    }

    /// The agents the tab shows: TaskTrail's three, then the user's (for this project, those
    /// it has with the ones for all projects).
    pub fn rules_roles(&self) -> Vec<RulesRole> {
        let Some(view) = &self.rules else { return RulesRole::BUILT_IN.to_vec() };
        let mut out = RulesRole::BUILT_IN.to_vec();
        let here = self.rules_here().then_some(&view.project_rules);
        out.extend(rules::agents(&view.global, here).iter().map(|a| a.role()));
        out
    }

    /// Rows before the first rule: the board (the user's agents), the job and the moves.
    fn first_rule(&self) -> usize {
        if self.settings.rules_role.is_custom() {
            3
        } else {
            2
        }
    }

    /// The shown agent's job and rules, as the tab lists them.
    pub fn rules_rows(&self) -> Vec<RulesRow> {
        let Some(file) = self.rules_file() else { return vec![] };
        let who = self.settings.rules_role;
        let role = file.role(who);
        let mut rows = vec![];
        if who.is_custom() {
            let view = self.rules.as_ref();
            let here = self.rules_here().then(|| view.map(|v| &v.project_rules)).flatten();
            let merged = view.and_then(|v| rules::agents(&v.global, here).into_iter().find(|a| a.role() == who));
            let own = file.agent(who).is_some_and(|a| !a.column.trim().is_empty() || here.is_none() || a.after != "review");
            let (column, after) = merged.map(|a| (a.column().to_string(), a.after.clone())).unwrap_or_else(|| (who.name().to_string(), "review".into()));
            rows.push(RulesRow::Board { column, after, own });
        }
        let moves = match (&role.moves, self.rules_here()) {
            (Some(m), _) => RulesRow::Moves { moves: m.clone(), own: true },
            (None, true) => RulesRow::Moves { moves: self.rules.as_ref().map(|v| v.global.role(who).moves(who)).unwrap_or_else(|| Moves::default_for(who)), own: false },
            (None, false) => RulesRow::Moves { moves: Moves::default_for(who), own: false },
        };
        rows.push(RulesRow::Job(role.job.clone()));
        rows.push(moves);
        rows.extend(role.rules.iter().cloned().map(RulesRow::Rule));
        rows
    }

    pub(super) fn on_key_rules(&mut self, key: Key) -> Vec<Effect> {
        let Some(view) = &self.rules else { return vec![] };
        let editable = view.error.is_none();
        let path = if self.rules_here() { view.project_path.clone().unwrap_or_default() } else { view.global_path.clone() };
        match key.code {
            KeyCode::Char('r') => {
                let roles = self.rules_roles();
                let at = roles.iter().position(|r| *r == self.settings.rules_role).unwrap_or(0);
                self.settings.rules_role = roles[(at + 1) % roles.len()];
                self.settings.row = 0;
            }
            KeyCode::Char('g') => {
                if self.model().is_none() {
                    self.message = Some("Open a project to give it rules of its own.".into());
                } else {
                    self.settings.rules_here = !self.settings.rules_here;
                    self.settings.row = 0;
                }
            }
            KeyCode::Char('t') => {
                self.dialog = Some(Dialog::Input {
                    purpose: InputPurpose::RuleTest,
                    title: format!("Test a call for the {}: write src/a.rs, read .env, tool WebFetch, or a command", self.settings.rules_role.name()),
                    input: TextInput::default(),
                })
            }
            _ if !editable => {
                if matches!(key.code, KeyCode::Enter | KeyCode::Char('n' | 'd' | 'a' | 'x')) {
                    self.message = Some(format!("The rules file doesn't read; fix it by hand first: {path}"));
                }
            }
            KeyCode::Char('a') => {
                self.dialog = Some(Dialog::Input {
                    purpose: InputPurpose::NewAgent,
                    title: "A new agent with a board of its own: its name (e.g. Security)".into(),
                    input: TextInput::default(),
                });
            }
            KeyCode::Char('x') => {
                let who = self.settings.rules_role;
                if who.is_custom() {
                    self.dialog = Some(Dialog::ConfirmAgentRemove { name: who.name().to_string() });
                } else {
                    self.message = Some(format!("The {} is TaskTrail's own: only agents you added can be removed.", who.name()));
                }
            }
            KeyCode::Enter | KeyCode::Char(' ') => match self.rules_rows().get(self.settings.row) {
                Some(RulesRow::Board { column, after, .. }) => {
                    self.dialog = Some(Dialog::Input {
                        purpose: InputPurpose::AgentBoard,
                        title: format!("The {}'s board (after: wip or review)", self.settings.rules_role.name()),
                        input: TextInput::new(&format!("column = {column} | after = {after}")),
                    });
                }
                Some(RulesRow::Job(job)) => {
                    if job.contains('\n') {
                        self.message = Some(format!("This job has several lines: change it in {path}"));
                        return vec![];
                    }
                    self.dialog = Some(Dialog::Input {
                        purpose: InputPurpose::RuleJob,
                        title: format!("The {}'s job (goes into its first prompt)", self.settings.rules_role.name()),
                        input: TextInput::new(job),
                    });
                }
                Some(RulesRow::Moves { moves, .. }) => {
                    self.dialog = Some(Dialog::Input {
                        purpose: InputPurpose::RuleMoves,
                        title: format!("The {}'s moves (back: planning, wip, review; on arrival: start or wait; empty: the default)", self.settings.rules_role.name()),
                        input: TextInput::new(&moves_line(moves)),
                    });
                }
                Some(RulesRow::Rule(rule)) => {
                    self.dialog = Some(Dialog::Input {
                        purpose: InputPurpose::RuleEdit(Some(self.settings.row - self.first_rule())),
                        title: format!("Rule \"{}\"", rule.label()),
                        input: TextInput::new(&rule_line(rule)),
                    });
                }
                None => {}
            },
            KeyCode::Char('n') => {
                self.dialog = Some(Dialog::Input {
                    purpose: InputPurpose::RuleEdit(None),
                    title: format!("New rule for the {} (kind: {})", self.settings.rules_role.name(), RuleKind::KEYS.join(", ")),
                    input: TextInput::new("kind = shell | name =  | deny =  | only =  | message = "),
                });
            }
            KeyCode::Char('d') | KeyCode::Delete => {
                if let Some(RulesRow::Rule(rule)) = self.rules_rows().get(self.settings.row) {
                    self.dialog = Some(Dialog::ConfirmRuleRemove { index: self.settings.row - self.first_rule(), name: rule.label() });
                }
            }
            _ => {}
        }
        vec![]
    }

    /// What was typed in one of the Rules tab's boxes.
    pub(super) fn finish_rules_input(&mut self, purpose: InputPurpose, text: &str) -> Vec<Effect> {
        let role = self.settings.rules_role;
        match purpose {
            InputPurpose::RuleTest => {
                self.message = Some(self.test_call(text));
                vec![]
            }
            InputPurpose::NewAgent => {
                let name = text.trim().to_string();
                if name.is_empty() {
                    return vec![];
                }
                let role = tasktrail_core::model::AgentRole::custom(&name);
                if self.rules_roles().contains(&role) {
                    self.message = Some(format!("There is already an agent called {}.", role.name()));
                    return vec![];
                }
                let effects = self.change_rules(|file| {
                    file.agents.push(CustomAgent::new(&name, "review"));
                    Ok(())
                });
                if !effects.is_empty() {
                    self.settings.rules_role = role;
                    self.settings.row = 0;
                    self.message = Some(format!("Added the {name}, with a board after Review. Write its job, and look over its rules and moves."));
                }
                effects
            }
            InputPurpose::AgentBoard => {
                let (mut column, mut after) = (String::new(), "review".to_string());
                for part in text.split('|').map(str::trim).filter(|p| !p.is_empty()) {
                    let Some((key, value)) = part.split_once('=') else {
                        self.message = Some(format!("Not saved: \"{part}\" needs a key = value"));
                        return vec![];
                    };
                    match key.trim().to_lowercase().as_str() {
                        "column" | "board" | "name" => column = value.trim().to_string(),
                        "after" => after = value.trim().to_lowercase(),
                        other => {
                            self.message = Some(format!("Not saved: no \"{other}\": use column, after"));
                            return vec![];
                        }
                    }
                }
                let after = match after.as_str() {
                    "wip" | "work in progress" => "wip",
                    "review" => "review",
                    _ => {
                        self.message = Some("Not saved: after is wip or review".into());
                        return vec![];
                    }
                };
                let name = role.name().to_string();
                let column = if column == name { String::new() } else { column };
                self.change_rules(|file| {
                    file.role_mut(role);
                    let a = file.agents.iter_mut().find(|a| a.role() == role).ok_or_else(|| "no such agent".to_string())?;
                    a.column = column;
                    a.after = after.to_string();
                    Ok(())
                })
            }
            InputPurpose::RuleJob => self.change_rules(|file| {
                file.role_mut(role).job = text.trim().to_string();
                Ok(())
            }),
            InputPurpose::RuleMoves => {
                let moves = if text.trim().is_empty() {
                    None
                } else {
                    match parse_moves_line(text) {
                        Ok(m) => Some(m),
                        Err(e) => {
                            self.message = Some(format!("Not saved: {e}"));
                            return vec![];
                        }
                    }
                };
                self.change_rules(|file| {
                    file.role_mut(role).moves = moves;
                    Ok(())
                })
            }
            InputPurpose::RuleEdit(at) => {
                let rule = match parse_rule_line(text) {
                    Ok(r) => r,
                    Err(e) => {
                        self.message = Some(format!("Not saved: {e}"));
                        return vec![];
                    }
                };
                let effects = self.change_rules(|file| {
                    let list = &mut file.role_mut(role).rules;
                    match at {
                        Some(i) if i < list.len() => list[i] = rule,
                        _ => list.push(rule),
                    }
                    Ok(())
                });
                if at.is_none() && !effects.is_empty() {
                    self.settings.row = self.rules_rows().len();
                }
                effects
            }
            _ => vec![],
        }
    }

    pub(super) fn remove_rule(&mut self, index: usize) -> Vec<Effect> {
        let role = self.settings.rules_role;
        let effects = self.change_rules(|file| {
            let list = &mut file.role_mut(role).rules;
            if index < list.len() {
                list.remove(index);
            }
            Ok(())
        });
        self.settings.row = self.settings.row.saturating_sub(1);
        effects
    }

    /// Removes the shown agent (one of the user's): from the shown file, or, for an agent
    /// all projects have, it is turned off for this project. Its board becomes a regular
    /// column with the cards it holds.
    pub(super) fn remove_agent(&mut self) -> Vec<Effect> {
        let role = self.settings.rules_role;
        let global_has = self.rules.as_ref().is_some_and(|v| v.global.agent(role).is_some());
        let here = self.rules_here();
        let effects = self.change_rules(|file| {
            if here && global_has {
                file.role_mut(role);
                if let Some(a) = file.agents.iter_mut().find(|a| a.role() == role) {
                    *a = CustomAgent { name: a.name.clone(), off: true, after: "review".into(), ..Default::default() };
                }
            } else {
                file.agents.retain(|a| a.role() != role);
            }
            Ok(())
        });
        if !effects.is_empty() {
            self.settings.rules_role = RulesRole::Planner;
            self.settings.row = 0;
        }
        effects
    }

    /// Changes a copy of the shown file and sends it, if it has no problems.
    fn change_rules(&mut self, change: impl FnOnce(&mut RulesFile) -> Result<(), String>) -> Vec<Effect> {
        let Some(mut file) = self.rules_file().cloned() else { return vec![] };
        if let Err(e) = change(&mut file) {
            self.message = Some(format!("Not saved: {e}"));
            return vec![];
        }
        let problems = file.problems();
        if !problems.is_empty() {
            self.message = Some(format!("Not saved: {}", problems.join("; ")));
            return vec![];
        }
        let project = if self.rules_here() { self.project_id() } else { None };
        // Shown at once; the daemon's answer replaces it.
        if let Some(view) = self.rules.as_mut() {
            if project.is_some() {
                view.project_rules = file.clone();
            } else {
                view.global = file.clone();
            }
        }
        vec![Effect::Send(ClientMsg::SetRules { project, rules: Box::new(file) })]
    }

    /// Checks a call against the shown agent's rules, as the agent would work under them
    /// in this project.
    fn test_call(&self, call: &str) -> String {
        let Some(view) = &self.rules else { return "The rules haven't come yet.".into() };
        let role = self.settings.rules_role;
        let project = self.model().map(|_| &view.project_rules);
        let merged = rules::merge(&view.global, project, role);
        let repo = self.model().map(|m| m.meta.repo_path.clone()).unwrap_or_else(|| ".".into());
        let card = match self.project_id() {
            Some(p) => tasktrail_core::store::Store::open_default().card_dir(&p, "CARD").display().to_string(),
            None => "CARD".into(),
        };
        let places = Places { worktree: repo.clone(), repo: repo.clone(), card, ..Default::default() }.with_machine();
        match rules::check(&merged.rules, &places, &repo, &rules::test_payload(call)) {
            None => format!("Allowed: the {}'s rules let it run `{}`.", role.name(), call.trim()),
            Some(b) => {
                let told = if b.message.trim().is_empty() { b.reason(role) } else { b.message.clone() };
                format!("Stopped by \"{}\": {told}", b.rule)
            }
        }
    }
}

/// A rule as one line, for its edit box: `kind = git | name = .. | deny = a, b | only = ..
/// | message = ..` (the message last, as it may hold anything).
pub fn rule_line(rule: &Rule) -> String {
    let mut parts = vec![format!("kind = {}", rule.kind.key()), format!("name = {}", rule.name)];
    if rule.off {
        parts.push("off = yes".into());
    }
    parts.push(format!("deny = {}", rule.deny.join(", ")));
    parts.push(format!("only = {}", rule.only.join(", ")));
    parts.push(format!("message = {}", rule.message));
    parts.join(" | ")
}

/// The moves as one line, for their edit box: `next = yes | back = wip | on arrival = start`.
pub fn moves_line(m: &Moves) -> String {
    format!("next = {} | back = {} | on arrival = {}", if m.next { "yes" } else { "no" }, m.back.join(", "), m.on_arrival.key())
}

/// Reads the moves' edit line back.
pub fn parse_moves_line(text: &str) -> Result<Moves, String> {
    let mut m = Moves { next: false, back: vec![], on_arrival: Arrival::Wait };
    let mut seen_next = false;
    for part in text.split('|').map(str::trim).filter(|p| !p.is_empty()) {
        let (key, value) = part.split_once('=').ok_or_else(|| format!("\"{part}\" needs a key = value"))?;
        let value = value.trim().to_lowercase();
        match key.trim().to_lowercase().as_str() {
            "next" => {
                seen_next = true;
                m.next = match value.as_str() {
                    "yes" | "true" | "on" | "1" => true,
                    "no" | "false" | "off" | "0" => false,
                    _ => return Err("next is yes or no".into()),
                }
            }
            "back" => m.back = value.split(',').map(str::trim).filter(|b| !b.is_empty()).map(str::to_string).collect(),
            "on arrival" | "on_arrival" | "arrival" => {
                m.on_arrival = match value.as_str() {
                    "start" => Arrival::Start,
                    "wait" => Arrival::Wait,
                    _ => return Err("on arrival is start or wait".into()),
                }
            }
            other => return Err(format!("no \"{other}\": use next, back, on arrival")),
        }
    }
    if !seen_next {
        return Err("say next = yes or no".into());
    }
    Ok(m)
}

/// Reads a rule's edit line back.
pub fn parse_rule_line(text: &str) -> Result<Rule, String> {
    let (head, message) = match text.find("message =").or_else(|| text.find("message=")) {
        Some(at) => {
            let rest = &text[at..];
            let value = rest.split_once('=').map(|(_, v)| v.trim()).unwrap_or("");
            (&text[..at], value.to_string())
        }
        None => (text, String::new()),
    };
    let mut kind = None;
    let mut rule = Rule::new(RuleKind::Shell);
    rule.message = message;
    let list = |v: &str| v.split(", ").map(str::trim).filter(|p| !p.is_empty()).map(str::to_string).collect::<Vec<_>>();
    for part in head.split('|').map(str::trim).filter(|p| !p.is_empty()) {
        let (key, value) = part.split_once('=').ok_or_else(|| format!("\"{part}\" needs a key = value"))?;
        let value = value.trim();
        match key.trim().to_lowercase().as_str() {
            "kind" => kind = Some(RuleKind::from_key(&value.to_lowercase()).ok_or_else(|| format!("kind is one of {}", RuleKind::KEYS.join(", ")))?),
            "name" => rule.name = value.to_string(),
            "deny" => rule.deny = list(value),
            "only" => rule.only = list(value),
            "off" => rule.off = matches!(value.to_lowercase().as_str(), "yes" | "true" | "on" | "1"),
            other => return Err(format!("no \"{other}\": use kind, name, deny, only, off, message")),
        }
    }
    rule.kind = kind.ok_or("give its kind")?;
    if !rule.off && rule.deny.is_empty() && rule.only.is_empty() {
        return Err("give deny or only patterns".into());
    }
    Ok(rule)
}

#[cfg(test)]
mod tests {
    use super::super::tests::open_app;
    use super::*;
    use crate::settings::Tab;
    use tasktrail_proto::DaemonMsg;

    fn press(app: &mut App, code: KeyCode) -> Vec<Effect> {
        app.on_key(Key::plain(code))
    }

    fn sent(effects: &[Effect]) -> Vec<&ClientMsg> {
        effects.iter().filter_map(|e| if let Effect::Send(m) = e { Some(m) } else { None }).collect()
    }

    #[test]
    fn rule_lines_read_back() {
        for rule in RulesFile::defaults().planner.rules.iter().chain(&RulesFile::defaults().worker.rules) {
            assert_eq!(&parse_rule_line(&rule_line(rule)).unwrap(), rule);
        }
        assert!(parse_rule_line("kind = net | deny = x").is_err());
        assert!(parse_rule_line("kind = git | name = x").is_err(), "a rule needs patterns");
        let off = parse_rule_line("kind = git | name = no pushing or merging | off = yes").unwrap();
        assert!(off.off);
    }

    #[test]
    fn rules_tab_edits_tests_and_scopes() {
        let (mut app, _) = open_app(&[]);
        let effects = press(&mut app, KeyCode::Char('s'));
        assert!(sent(&effects).iter().any(|m| matches!(m, ClientMsg::GetRules { project: Some(_) })));
        let project = app.project_id();
        app.on_daemon(DaemonMsg::Rules(Box::new(RulesView {
            global: RulesFile::defaults(),
            global_path: "/d/rules.toml".into(),
            project: project.clone(),
            project_path: Some("/d/projects/p/rules.toml".into()),
            ..Default::default()
        })));
        app.settings.tab = Tab::Rules;
        app.settings.row = 0;
        // The Planner first: its job, its moves, then its three rules.
        assert_eq!(app.rules_rows().len(), 5);
        press(&mut app, KeyCode::Char('r'));
        assert_eq!(app.settings.rules_role, RulesRole::Worker);

        // A call is tested against the Worker's rules.
        press(&mut app, KeyCode::Char('t'));
        for c in "git push".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        press(&mut app, KeyCode::Enter);
        assert!(app.message.as_deref().unwrap().starts_with("Stopped by \"no pushing or merging\""), "{:?}", app.message);

        // A new rule for all projects.
        press(&mut app, KeyCode::Char('n'));
        if let Some(Dialog::Input { input, .. }) = &mut app.dialog {
            *input = TextInput::new("kind = shell | name = no installs | deny = npm install * | message = Ask the user.");
        }
        let effects = press(&mut app, KeyCode::Enter);
        let [ClientMsg::SetRules { project: None, rules }] = sent(&effects)[..] else { panic!("{effects:?} {:?}", app.message) };
        assert_eq!(rules.worker.rules.last().unwrap().name, "no installs");

        // This project's own: the Worker's job.
        press(&mut app, KeyCode::Char('g'));
        assert!(app.rules_here());
        assert_eq!(app.rules_rows().len(), 2);
        press(&mut app, KeyCode::Enter);
        for c in "Run the tests.".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        let effects = press(&mut app, KeyCode::Enter);
        let [ClientMsg::SetRules { project: Some(p), rules }] = sent(&effects)[..] else { panic!("{effects:?}") };
        assert_eq!(Some(p.clone()), project);
        assert_eq!(rules.worker.job, "Run the tests.");

        // Removing asks first.
        press(&mut app, KeyCode::Char('g'));
        app.settings.row = 2;
        press(&mut app, KeyCode::Char('d'));
        assert!(matches!(app.dialog, Some(Dialog::ConfirmRuleRemove { index: 0, .. })));
        let effects = press(&mut app, KeyCode::Char('y'));
        let [ClientMsg::SetRules { rules, .. }] = sent(&effects)[..] else { panic!() };
        assert_eq!(rules.worker.rules[0].name, "no pushing or merging");

        // This project's Worker moves: shown as for all projects until set here.
        press(&mut app, KeyCode::Char('g'));
        app.settings.row = 1;
        assert!(matches!(&app.rules_rows()[1], RulesRow::Moves { own: false, moves } if moves.on_arrival == Arrival::Start));
        press(&mut app, KeyCode::Enter);
        if let Some(Dialog::Input { input, .. }) = &mut app.dialog {
            assert_eq!(input.text(), "next = yes | back =  | on arrival = start");
            *input = TextInput::new("next = no | back = planning | on arrival = wait");
        }
        let effects = press(&mut app, KeyCode::Enter);
        let [ClientMsg::SetRules { project: Some(_), rules }] = sent(&effects)[..] else { panic!("{effects:?} {:?}", app.message) };
        assert_eq!(rules.worker.moves, Some(Moves { next: false, back: vec!["planning".into()], on_arrival: Arrival::Wait }));
        assert!(matches!(&app.rules_rows()[1], RulesRow::Moves { own: true, .. }));
    }

    #[test]
    fn rules_tab_adds_moves_and_removes_an_agent() {
        let (mut app, _) = open_app(&[]);
        press(&mut app, KeyCode::Char('s'));
        let project = app.project_id();
        app.on_daemon(DaemonMsg::Rules(Box::new(RulesView {
            global: RulesFile::defaults(),
            global_path: "/d/rules.toml".into(),
            project: project.clone(),
            project_path: Some("/d/projects/p/rules.toml".into()),
            ..Default::default()
        })));
        app.settings.tab = Tab::Rules;

        // TaskTrail's own agents can't be removed.
        press(&mut app, KeyCode::Char('x'));
        assert!(app.dialog.is_none());

        // A new agent for all projects: a board after Review, no changes allowed.
        press(&mut app, KeyCode::Char('a'));
        for c in "Security".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        let effects = press(&mut app, KeyCode::Enter);
        let [ClientMsg::SetRules { project: None, rules }] = sent(&effects)[..] else { panic!("{effects:?} {:?}", app.message) };
        assert_eq!(rules.agents.len(), 1);
        assert_eq!(rules.agents[0].name, "Security");
        let role = app.settings.rules_role;
        assert!(role.is_custom());
        assert_eq!(role.name(), "Security");
        assert!(matches!(&app.rules_rows()[0], RulesRow::Board { column, after, .. } if column == "Security" && after == "review"));
        assert!(app.rules_roles().contains(&role));

        // The same name again is refused.
        press(&mut app, KeyCode::Char('a'));
        for c in "security".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        assert!(sent(&press(&mut app, KeyCode::Enter)).is_empty());

        // Its board: renamed and moved after Work in Progress.
        app.settings.row = 0;
        press(&mut app, KeyCode::Enter);
        if let Some(Dialog::Input { input, .. }) = &mut app.dialog {
            assert_eq!(input.text(), "column = Security | after = review");
            *input = TextInput::new("column = Security check | after = wip");
        }
        let effects = press(&mut app, KeyCode::Enter);
        let [ClientMsg::SetRules { rules, .. }] = sent(&effects)[..] else { panic!("{effects:?} {:?}", app.message) };
        assert_eq!((rules.agents[0].column.as_str(), rules.agents[0].after.as_str()), ("Security check", "wip"));

        // In this project, removing an agent for all projects turns it off here.
        press(&mut app, KeyCode::Char('g'));
        assert!(app.rules_roles().contains(&role));
        app.settings.rules_role = role;
        press(&mut app, KeyCode::Char('x'));
        assert!(matches!(&app.dialog, Some(Dialog::ConfirmAgentRemove { name }) if name == "Security"));
        let effects = press(&mut app, KeyCode::Char('y'));
        let [ClientMsg::SetRules { project: Some(_), rules }] = sent(&effects)[..] else { panic!("{effects:?} {:?}", app.message) };
        assert!(rules.agents[0].off);
        assert!(!app.rules_roles().contains(&role));
        assert_eq!(app.settings.rules_role, RulesRole::Planner);

        // For all projects, it goes from the file.
        press(&mut app, KeyCode::Char('g'));
        app.settings.rules_role = role;
        press(&mut app, KeyCode::Char('x'));
        let effects = press(&mut app, KeyCode::Char('y'));
        let [ClientMsg::SetRules { project: None, rules }] = sent(&effects)[..] else { panic!("{effects:?} {:?}", app.message) };
        assert!(rules.agents.is_empty());
    }

    #[test]
    fn moves_lines_read_back() {
        for role in RulesRole::BUILT_IN {
            let m = Moves::default_for(role);
            assert_eq!(parse_moves_line(&moves_line(&m)).unwrap(), m);
        }
        assert!(parse_moves_line("next = maybe").is_err());
        assert!(parse_moves_line("back = wip").is_err(), "next must be said");
        assert!(parse_moves_line("next = yes | on arrival = later").is_err());
    }
}

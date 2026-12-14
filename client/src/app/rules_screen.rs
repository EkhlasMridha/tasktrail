//! The settings screen's Agent rules tab (PLAN.md, 23.2): each agent's job and the rules
//! TaskTrail enforces on it, for all projects or for this one, and a box to test a call.

use tasktrail_core::rules::{self, Arrival, Moves, Places, Rule, RuleKind, RulesFile, RulesRole};
use tasktrail_proto::{ClientMsg, RulesView};

use super::{App, Dialog, Effect, InputPurpose};
use crate::keys::{Key, KeyCode};
use crate::text::TextInput;

/// One line of the Rules tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RulesRow {
    Job(String),
    /// Where the agent may move its card and whether a card arriving starts it; `own`:
    /// set in the shown file (else what applies: the file for all projects, or the defaults).
    Moves { moves: Moves, own: bool },
    Rule(Rule),
}

/// Rows before the first rule: the job and the moves.
const FIRST_RULE: usize = 2;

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

    /// The shown agent's job and rules, as the tab lists them.
    pub fn rules_rows(&self) -> Vec<RulesRow> {
        let Some(file) = self.rules_file() else { return vec![] };
        let who = self.settings.rules_role;
        let role = file.role(who);
        let moves = match (&role.moves, self.rules_here()) {
            (Some(m), _) => RulesRow::Moves { moves: m.clone(), own: true },
            (None, true) => RulesRow::Moves { moves: self.rules.as_ref().map(|v| v.global.role(who).moves(who)).unwrap_or_else(|| Moves::default_for(who)), own: false },
            (None, false) => RulesRow::Moves { moves: Moves::default_for(who), own: false },
        };
        let mut rows = vec![RulesRow::Job(role.job.clone()), moves];
        rows.extend(role.rules.iter().cloned().map(RulesRow::Rule));
        rows
    }

    pub(super) fn on_key_rules(&mut self, key: Key) -> Vec<Effect> {
        let Some(view) = &self.rules else { return vec![] };
        let editable = view.error.is_none();
        let path = if self.rules_here() { view.project_path.clone().unwrap_or_default() } else { view.global_path.clone() };
        match key.code {
            KeyCode::Char('r') => {
                let at = RulesRole::ALL.iter().position(|r| *r == self.settings.rules_role).unwrap_or(0);
                self.settings.rules_role = RulesRole::ALL[(at + 1) % RulesRole::ALL.len()];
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
                if matches!(key.code, KeyCode::Enter | KeyCode::Char('n' | 'd')) {
                    self.message = Some(format!("The rules file doesn't read; fix it by hand first: {path}"));
                }
            }
            KeyCode::Enter | KeyCode::Char(' ') => match self.rules_rows().get(self.settings.row) {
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
                        purpose: InputPurpose::RuleEdit(Some(self.settings.row - FIRST_RULE)),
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
                    self.dialog = Some(Dialog::ConfirmRuleRemove { index: self.settings.row - FIRST_RULE, name: rule.label() });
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
    fn moves_lines_read_back() {
        for role in RulesRole::ALL {
            let m = Moves::default_for(role);
            assert_eq!(parse_moves_line(&moves_line(&m)).unwrap(), m);
        }
        assert!(parse_moves_line("next = maybe").is_err());
        assert!(parse_moves_line("back = wip").is_err(), "next must be said");
        assert!(parse_moves_line("next = yes | on arrival = later").is_err());
    }
}

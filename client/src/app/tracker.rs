//! The VivaOS adapter in the client (build step 9): fetching a card, a destination
//! branch's status rule, making a local task a VivaOS task, and "Commit & log".

use tasktrail_proto::{Adapter, BoardKind, CardId, ClientMsg, DaemonMsg, StatusRule, StatusRules};

use super::{App, Dialog, Effect};
use crate::keys::{Key, KeyCode};
use crate::text::TextInput;

/// "Leave it" and "only comment", before a project's statuses.
pub const NO_MOVE: &str = "(leave it)";
pub const COMMENT: &str = "comment";

/// Editing one destination branch's status rule (`v` on its board).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleForm {
    pub branch: String,
    /// 0 project, 1 task status, 2 issue status, 3 only once pushed.
    pub field: usize,
    pub project: usize,
    pub task: usize,
    pub issue: usize,
    pub on_push: bool,
    /// The rule as it was, for the keys the form doesn't edit.
    pub old: Option<StatusRule>,
}

/// Making a local task a VivaOS story (`T` on the card).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MakeTaskForm {
    pub card: CardId,
    /// 0 project, 1 status.
    pub field: usize,
    pub project: usize,
    pub status: usize,
}

impl App {
    fn vivaos_project(&mut self) -> bool {
        let on = self.model().is_some_and(|m| m.meta.settings.adapter == Adapter::Vivaos);
        if !on {
            self.message = Some("This project doesn't use the VivaOS adapter (s → Settings → adapter)".into());
        }
        on
    }

    fn ask_rules(&self) -> Vec<Effect> {
        self.project_id().map(|project| vec![Effect::Send(ClientMsg::GetStatusRules { project })]).unwrap_or_default()
    }

    /// The statuses offered for a kind in a project.
    pub fn rule_options(rules: &StatusRules, project: usize, issue: bool) -> Vec<String> {
        let mut out = vec![NO_MOVE.to_string(), COMMENT.to_string()];
        if let Some(w) = rules.projects.get(project).and_then(|p| rules.workflow.get(p)) {
            out.extend(if issue { w.issue.clone() } else { w.task.clone() });
        }
        out
    }

    /// `i` on the board: a card from VivaOS.
    pub(super) fn open_fetch(&mut self) {
        if self.vivaos_project() {
            self.dialog = Some(Dialog::Fetch { code: TextInput::default() });
        }
    }

    /// `v` on a destination board: its status rule.
    pub(super) fn open_status_rule(&mut self) -> Vec<Effect> {
        if !self.vivaos_project() {
            return vec![];
        }
        let cols = self.columns();
        let board = cols.get(self.col).map(|c| c.board_id.clone());
        let branch = self.model().and_then(|m| {
            m.boards.iter().find(|b| Some(&b.id) == board.as_ref()).and_then(|b| match &b.kind {
                BoardKind::Destination { branch, .. } => Some(branch.clone()),
                _ => None,
            })
        });
        let Some(branch) = branch else {
            self.message = Some("v works on a destination board: what VivaOS does when work lands there".into());
            return vec![];
        };
        self.dialog = Some(Dialog::StatusRule(Box::new(RuleForm { branch, field: 0, project: 0, task: 0, issue: 0, on_push: false, old: None })));
        self.fill_forms();
        self.ask_rules()
    }

    /// `T` on a card: make the local task a VivaOS story.
    pub(super) fn open_make_task(&mut self, card: CardId) -> Vec<Effect> {
        if !self.vivaos_project() {
            return vec![];
        }
        if let Some(t) = self.model().and_then(|m| m.cards.get(&card)).and_then(|c| c.tracker.clone()) {
            self.message = Some(format!("{card} is already VivaOS {}", t.code));
            return vec![];
        }
        self.dialog = Some(Dialog::MakeTask(Box::new(MakeTaskForm { card, field: 0, project: 0, status: 0 })));
        self.ask_rules()
    }

    /// `L` on a card: the project's "Commit & log" action.
    pub(super) fn commit_and_log(&mut self, card: CardId) -> Vec<Effect> {
        let Some(m) = self.model() else { return vec![] };
        if m.meta.settings.commit.log_action.as_deref().is_none_or(|a| a.trim().is_empty()) {
            self.message = Some("No \"Commit & log\" action is set for this project (s → Settings → commit)".into());
            return vec![];
        }
        let project = m.meta.id.clone();
        let (cols, rows) = self.term_area;
        self.message = Some(format!("{card}: Commit & log…"));
        vec![Effect::Send(ClientMsg::CommitAndLog { project, card, cols, rows })]
    }

    pub(super) fn on_tracker_daemon(&mut self, msg: DaemonMsg) {
        if let DaemonMsg::StatusRules { project, rules } = msg {
            if self.project_id().as_deref() == Some(project.as_str()) {
                self.status_rules = Some(rules);
                self.fill_forms();
            }
        }
    }

    /// Puts the loaded rules into an open form.
    fn fill_forms(&mut self) {
        let Some(rules) = self.status_rules.clone() else { return };
        if let Some(Dialog::StatusRule(f)) = &mut self.dialog {
            if f.old.is_none() {
                if let Some(r) = rules.rules.get(&f.branch) {
                    f.project = rules.projects.iter().position(|p| *p == r.project).unwrap_or(0);
                    let pick = |v: &Option<String>, issue: bool| {
                        let opts = Self::rule_options(&rules, f.project, issue);
                        match v.as_deref() {
                            None => 0,
                            Some(s) => opts.iter().position(|o| o == s).unwrap_or(0),
                        }
                    };
                    f.task = pick(&r.task, false);
                    f.issue = pick(&r.issue, true);
                    f.on_push = r.on_push;
                    f.old = Some(r.clone());
                }
            }
        }
    }

    pub(super) fn on_key_tracker_dialog(&mut self, key: Key) -> Vec<Effect> {
        let rules = self.status_rules.clone().unwrap_or_default();
        let Some(project) = self.project_id() else { return vec![] };
        match self.dialog.as_mut() {
            Some(Dialog::Fetch { code }) => match key.code {
                KeyCode::Esc => self.dialog = None,
                KeyCode::Enter => {
                    let code = code.text().trim().to_uppercase();
                    if code.is_empty() {
                        return vec![];
                    }
                    self.dialog = None;
                    self.message = Some(format!("Fetching {code} from VivaOS…"));
                    return vec![Effect::Send(ClientMsg::FetchCard { project, code })];
                }
                _ => {
                    code.on_key(&key);
                }
            },
            Some(Dialog::StatusRule(f)) => {
                let n = rules.projects.len().max(1);
                let step = |v: &mut usize, len: usize, d: isize| *v = (*v as isize + d).rem_euclid(len.max(1) as isize) as usize;
                match key.code {
                    KeyCode::Esc => self.dialog = None,
                    KeyCode::Up => f.field = f.field.saturating_sub(1),
                    KeyCode::Down | KeyCode::Tab => f.field = (f.field + 1).min(3),
                    KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') => {
                        let d = if key.code == KeyCode::Left { -1 } else { 1 };
                        match f.field {
                            0 => {
                                step(&mut f.project, n, d);
                                f.task = 0;
                                f.issue = 0;
                            }
                            1 => step(&mut f.task, Self::rule_options(&rules, f.project, false).len(), d),
                            2 => step(&mut f.issue, Self::rule_options(&rules, f.project, true).len(), d),
                            _ => f.on_push = !f.on_push,
                        }
                    }
                    KeyCode::Char('d') => {
                        let branch = f.branch.clone();
                        self.dialog = None;
                        self.message = Some(format!("Removing the status rule of {branch}…"));
                        return vec![Effect::Send(ClientMsg::SaveStatusRule { project, branch, rule: None })];
                    }
                    KeyCode::Enter => {
                        let Some(name) = rules.projects.get(f.project).cloned() else {
                            self.message = Some("vivasync's config lists no VivaOS projects yet".into());
                            return vec![];
                        };
                        let value = |i: usize, issue: bool| (i > 0).then(|| Self::rule_options(&rules, f.project, issue)[i].clone());
                        let mut rule = f.old.clone().filter(|o| o.project == name).unwrap_or_default();
                        rule.project = name;
                        rule.task = value(f.task, false);
                        rule.issue = value(f.issue, true);
                        rule.on_push = f.on_push;
                        let branch = f.branch.clone();
                        self.dialog = None;
                        self.message = Some(format!("Saving the status rule of {branch}…"));
                        return vec![Effect::Send(ClientMsg::SaveStatusRule { project, branch, rule: Some(rule) })];
                    }
                    _ => {}
                }
            }
            Some(Dialog::MakeTask(f)) => {
                let statuses = |p: usize| rules.projects.get(p).and_then(|p| rules.workflow.get(p)).map(|w| w.task.clone()).unwrap_or_default();
                match key.code {
                    KeyCode::Esc => self.dialog = None,
                    KeyCode::Up | KeyCode::Down | KeyCode::Tab => f.field = 1 - f.field,
                    KeyCode::Left | KeyCode::Right => {
                        let d: isize = if key.code == KeyCode::Left { -1 } else { 1 };
                        if f.field == 0 {
                            f.project = (f.project as isize + d).rem_euclid(rules.projects.len().max(1) as isize) as usize;
                            f.status = 0;
                        } else {
                            f.status = (f.status as isize + d).rem_euclid(statuses(f.project).len().max(1) as isize) as usize;
                        }
                    }
                    KeyCode::Enter => {
                        let (Some(tracker_project), Some(status)) = (rules.projects.get(f.project).cloned(), statuses(f.project).get(f.status).cloned()) else {
                            self.message = Some("vivasync's config lists no VivaOS projects with statuses".into());
                            return vec![];
                        };
                        let card = f.card.clone();
                        self.dialog = None;
                        self.message = Some(format!("Creating {card} in VivaOS ({tracker_project}, {status})…"));
                        return vec![Effect::Send(ClientMsg::MakeTrackerTask { project, card, tracker_project, status })];
                    }
                    _ => {}
                }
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
    use tasktrail_proto::{Stage, Workflow};

    fn rules() -> StatusRules {
        let mut r = StatusRules { repo_key: Some("app".into()), projects: vec!["Financfy".into(), "Garments".into()], ..Default::default() };
        r.workflow.insert("Financfy".into(), Workflow { task: vec!["In progress".into(), "Test ready-Dev".into(), "Done".into()], issue: vec!["Open".into(), "Closed".into()] });
        r.workflow.insert("Garments".into(), Workflow { task: vec!["To Do".into()], issue: vec![] });
        r.rules.insert("dev".into(), StatusRule { project: "Financfy".into(), task: Some("Test ready-Dev".into()), issue: None, note: Some("n".into()), ..Default::default() });
        r
    }

    fn vivaos_app() -> (App, tasktrail_core::project::ProjectState) {
        let (mut app, mut p) = open_app(&["a"]);
        p.meta.settings.adapter = Adapter::Vivaos;
        p.add_destination("dev", Stage::Dev).unwrap();
        app.on_daemon(DaemonMsg::ProjectChanged { project: p.meta.clone() });
        app.on_daemon(DaemonMsg::BoardsChanged { project: "p".into(), boards: p.boards.clone() });
        (app, p)
    }

    #[test]
    fn edits_a_destination_status_rule() {
        let (mut app, _) = vivaos_app();
        app.col = 2;
        let effects = app.on_key(Key::plain(KeyCode::Char('v')));
        assert!(matches!(&effects[..], [Effect::Send(ClientMsg::GetStatusRules { .. })]));
        app.on_daemon(DaemonMsg::StatusRules { project: "p".into(), rules: rules() });
        let Some(Dialog::StatusRule(f)) = &app.dialog else { panic!() };
        assert_eq!((f.project, f.task, f.issue), (0, 3, 0), "loaded: Financfy, Test ready-Dev, leave issues");
        app.on_key(Key::plain(KeyCode::Down));
        app.on_key(Key::plain(KeyCode::Right)); // Done
        app.on_key(Key::plain(KeyCode::Down));
        app.on_key(Key::plain(KeyCode::Left)); // the last issue status: Closed
        app.on_key(Key::plain(KeyCode::Down));
        app.on_key(Key::plain(KeyCode::Char(' ')));
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        let [Effect::Send(ClientMsg::SaveStatusRule { branch, rule: Some(rule), .. })] = &effects[..] else { panic!("{effects:?}") };
        assert_eq!(branch, "dev");
        assert_eq!((rule.task.as_deref(), rule.issue.as_deref(), rule.on_push), (Some("Done"), Some("Closed"), true));
        assert_eq!(rule.note.as_deref(), Some("n"), "what the form doesn't edit is kept");

        app.col = 0;
        assert!(app.on_key(Key::plain(KeyCode::Char('v'))).is_empty());
        assert!(app.message.as_deref().unwrap().contains("destination board"));
    }

    #[test]
    fn fetches_and_makes_vivaos_tasks() {
        let (mut app, p) = vivaos_app();
        app.on_key(Key::plain(KeyCode::Char('i')));
        app.on_paste("st-0050".into());
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        assert!(matches!(&effects[..], [Effect::Send(ClientMsg::FetchCard { code, .. })] if code == "ST-0050"), "{effects:?}");

        let card = p.boards[0].card_ids[0].clone();
        app.card = Some(super::super::CardView { id: card.clone(), ..Default::default() });
        app.screen = super::super::Screen::Card;
        let effects = app.on_key(Key::plain(KeyCode::Char('T')));
        assert!(matches!(&effects[..], [Effect::Send(ClientMsg::GetStatusRules { .. })]));
        app.on_daemon(DaemonMsg::StatusRules { project: "p".into(), rules: rules() });
        app.on_key(Key::plain(KeyCode::Down));
        app.on_key(Key::plain(KeyCode::Right));
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        assert!(
            matches!(&effects[..], [Effect::Send(ClientMsg::MakeTrackerTask { tracker_project, status, .. })] if tracker_project == "Financfy" && status == "Test ready-Dev"),
            "{effects:?}"
        );
    }

    #[test]
    fn commit_and_log_needs_an_action() {
        let (mut app, mut p) = vivaos_app();
        let card = p.boards[0].card_ids[0].clone();
        app.card = Some(super::super::CardView { id: card.clone(), ..Default::default() });
        app.screen = super::super::Screen::Card;
        assert!(app.on_key(Key::plain(KeyCode::Char('L'))).is_empty());
        assert!(app.message.as_deref().unwrap().contains("No \"Commit & log\" action"));
        p.meta.settings.commit.log_action = Some("/commit-log".into());
        app.on_daemon(DaemonMsg::ProjectChanged { project: p.meta.clone() });
        let effects = app.on_key(Key::plain(KeyCode::Char('L')));
        assert!(matches!(&effects[..], [Effect::Send(ClientMsg::CommitAndLog { .. })]), "{effects:?}");
    }
}

//! The VivaOS adapter in the client (build step 9): fetching a card, a destination
//! branch's status rule, making a local task a VivaOS task, and "Commit & log".

use tasktrail_proto::{Adapter, BoardKind, CardHit, CardId, ClientMsg, DaemonMsg, StatusRule, StatusRules};

use super::{App, Dialog, Effect};
use crate::keys::{Key, KeyCode, Mods};
use crate::text::TextInput;

/// "Leave it" and "only comment", before a project's statuses.
pub const NO_MOVE: &str = "(leave it)";
pub const COMMENT: &str = "comment";

/// Finding a VivaOS card (`i`): a search shows only the cards' headers; the one picked
/// is then fetched in full.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FetchForm {
    pub query: TextInput,
    /// The search running now, by its text.
    pub searching: Option<String>,
    /// The headers found for `searched` (None: no search yet).
    pub hits: Option<Vec<CardHit>>,
    pub searched: String,
    pub error: Option<String>,
    pub selected: usize,
    /// The keys go to the result list, not the text.
    pub in_list: bool,
    /// The rows ticked to import, by place in `hits` (PLAN-29, 29.2).
    pub ticked: Vec<bool>,
    /// The codes being looked up, when the text was a list of codes.
    pub looking_up: Option<Vec<String>>,
    /// The VivaOS projects to search in (vivasync's list); the choice is `project`, where
    /// 0 is every project and `i` is `projects[i - 1]`. A code can repeat across projects.
    pub projects: Vec<String>,
    pub project: usize,
    /// The keys go to the project row.
    pub on_project: bool,
}

impl FetchForm {
    /// The key the Search button presses (Enter searches too while typing).
    pub const SEARCH: Key = Key { code: KeyCode::Enter, mods: Mods { ctrl: true, alt: false, shift: false } };
    /// What the project row says for every project.
    pub const ALL_PROJECTS: &'static str = "All projects";

    pub fn is_ticked(&self, i: usize) -> bool {
        self.ticked.get(i).copied().unwrap_or(false)
    }

    /// The VivaOS project searched in; `None`: every project.
    pub fn tracker_project(&self) -> Option<String> {
        self.project.checked_sub(1).and_then(|i| self.projects.get(i)).cloned()
    }

    /// The project row's text.
    pub fn project_label(&self) -> String {
        self.tracker_project().unwrap_or_else(|| Self::ALL_PROJECTS.to_string())
    }

    /// The projects arrived (or changed): the choice stays on the same name.
    pub fn set_projects(&mut self, projects: Vec<String>, wanted: Option<&str>) {
        let wanted = wanted.map(str::to_string).or_else(|| self.tracker_project());
        self.projects = projects;
        self.project = wanted.and_then(|w| self.projects.iter().position(|p| p.eq_ignore_ascii_case(&w))).map_or(0, |i| i + 1);
    }
}

/// Why a row can't be imported, if it can't: it is on the board, or VivaOS doesn't know it.
pub fn row_blocked(hit: &CardHit, on_board: bool) -> Option<&'static str> {
    if hit.missing {
        Some("not found in VivaOS")
    } else if on_board {
        Some("on the board")
    } else {
        None
    }
}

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

    /// `i` on the board: a card from VivaOS, in the project chosen last time (else every
    /// project). The VivaOS projects come with the status rules.
    pub(super) fn open_fetch(&mut self) -> Vec<Effect> {
        if !self.vivaos_project() {
            return vec![];
        }
        let mut f = FetchForm::default();
        let projects = self.status_rules.as_ref().map(|r| r.projects.clone()).unwrap_or_default();
        f.set_projects(projects, self.fetch_project.clone().as_deref());
        self.dialog = Some(Dialog::Fetch(Box::new(f)));
        self.ask_rules()
    }

    /// Searches (or looks up) the form's text in its project.
    fn start_search(f: &mut FetchForm, project: String) -> Vec<Effect> {
        let query = f.query.text().trim().to_string();
        if query.is_empty() || f.searching.is_some() {
            return vec![];
        }
        f.searching = Some(query.clone());
        f.error = None;
        f.in_list = false;
        f.on_project = false;
        let tracker_project = f.tracker_project();
        // A list of codes is looked up, not searched (PLAN-29, 29.2).
        if let Some(codes) = tasktrail_proto::tracker_codes(&query) {
            f.looking_up = Some(codes.clone());
            return vec![Effect::Send(ClientMsg::LookupCards { project, codes, tracker_project })];
        }
        vec![Effect::Send(ClientMsg::SearchCards { project, query, tracker_project })]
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
        self.set_busy(&card, "Commit & log…", super::busy::Until::Session);
        vec![Effect::Send(ClientMsg::CommitAndLog { project, card, cols, rows })]
    }

    pub(super) fn on_tracker_daemon(&mut self, msg: DaemonMsg) {
        let open = self.project_id();
        match msg {
            DaemonMsg::StatusRules { project, rules } if open.as_deref() == Some(project.as_str()) => {
                if let Some(Dialog::Fetch(f)) = &mut self.dialog {
                    f.set_projects(rules.projects.clone(), None);
                }
                self.status_rules = Some(rules);
                self.fill_forms();
            }
            DaemonMsg::SearchResults { project, query, result } if open.as_deref() == Some(project.as_str()) => {
                let Some(Dialog::Fetch(f)) = &self.dialog else { return };
                // Only the latest search counts.
                if f.searching.as_deref() != Some(query.as_str()) || f.looking_up.is_some() {
                    return;
                }
                // A word search starts with nothing ticked: Enter takes the selected row.
                self.show_hits(query, result, false);
            }
            DaemonMsg::LookupResults { project, codes, result } if open.as_deref() == Some(project.as_str()) => {
                let Some(Dialog::Fetch(f)) = &self.dialog else { return };
                if f.looking_up.as_ref() != Some(&codes) {
                    return;
                }
                let query = f.searching.clone().unwrap_or_default();
                // A list of codes: every row that can be imported starts ticked.
                self.show_hits(query, result, true);
            }
            _ => {}
        }
    }

    /// The answer to a search or a lookup, in the open dialog.
    fn show_hits(&mut self, query: String, result: Result<Vec<CardHit>, String>, tick: bool) {
        let on_board: Vec<bool> = match &result {
            Ok(hits) => hits.iter().map(|h| self.on_board(h)).collect(),
            Err(_) => vec![],
        };
        let Some(Dialog::Fetch(f)) = &mut self.dialog else { return };
        f.searching = None;
        f.looking_up = None;
        f.searched = query;
        f.selected = 0;
        match result {
            Ok(hits) => {
                f.ticked = hits.iter().zip(&on_board).map(|(h, b)| tick && row_blocked(h, *b).is_none()).collect();
                f.in_list = !hits.is_empty();
                f.hits = Some(hits);
                f.error = None;
            }
            Err(e) => {
                f.in_list = false;
                f.hits = None;
                f.ticked.clear();
                f.error = Some(e);
            }
        }
    }

    /// The card is on the board already: the same VivaOS card (its id, else its code in
    /// its project), not another project's card with the same code.
    pub fn on_board(&self, hit: &CardHit) -> bool {
        self.board_card(hit).is_some()
    }

    fn board_card(&self, hit: &CardHit) -> Option<&tasktrail_proto::CardMeta> {
        let id = Some(hit.id.as_str()).filter(|i| !i.is_empty());
        self.model()?.cards.values().find(|c| c.is_tracker_item(&hit.code, &hit.project, id))
    }

    fn on_key_fetch(&mut self, key: Key, project: String) -> Vec<Effect> {
        let Some(Dialog::Fetch(f)) = self.dialog.as_ref() else { return vec![] };
        let found = f.hits.as_ref().map_or(0, |h| h.len());
        let blocked: Vec<Option<&'static str>> = f.hits.iter().flatten().map(|h| row_blocked(h, self.on_board(h))).collect();
        let Some(Dialog::Fetch(f)) = self.dialog.as_mut() else { return vec![] };
        // The project row: ←→ choose where to search; a search made runs again there.
        if f.on_project {
            let n = f.projects.len() + 1;
            match key.code {
                KeyCode::Left | KeyCode::Right => {
                    f.project = if key.code == KeyCode::Left { (f.project + n - 1) % n } else { (f.project + 1) % n };
                    self.fetch_project = f.tracker_project();
                    f.hits = None;
                    f.ticked.clear();
                    f.error = None;
                    if !f.searched.is_empty() && f.searched == f.query.text().trim() {
                        let out = Self::start_search(f, project);
                        f.on_project = true;
                        return out;
                    }
                }
                KeyCode::Down | KeyCode::Tab | KeyCode::Enter => f.on_project = false,
                KeyCode::Esc => self.dialog = None,
                _ => {}
            }
            return vec![];
        }
        match key.code {
            KeyCode::Esc => self.dialog = None,
            KeyCode::Up | KeyCode::BackTab if !f.in_list => f.on_project = true,
            // Space ticks a row, a ticks every row that can be imported (or none, when all are).
            KeyCode::Char(' ') if f.in_list => {
                let i = f.selected;
                match blocked.get(i).copied().flatten() {
                    Some(why) => self.message = Some(format!("{} is {why}", f.hits.as_ref().map(|h| h[i].code.clone()).unwrap_or_default())),
                    None => {
                        f.ticked.resize(found, false);
                        f.ticked[i] = !f.ticked[i];
                    }
                }
            }
            KeyCode::Char('a') if f.in_list => {
                f.ticked.resize(found, false);
                let all = (0..found).filter(|i| blocked[*i].is_none()).all(|i| f.ticked[i]);
                for (i, t) in f.ticked.iter_mut().enumerate() {
                    *t = !all && blocked[i].is_none();
                }
            }
            KeyCode::Enter if f.in_list && key != FetchForm::SEARCH => {
                let hits = f.hits.clone().unwrap_or_default();
                // The ticked rows; with none ticked, the selected one.
                let mut picked: Vec<CardHit> = hits.iter().enumerate().filter(|(i, _)| f.is_ticked(*i) && blocked[*i].is_none()).map(|(_, h)| h.clone()).collect();
                if picked.is_empty() {
                    let Some(hit) = hits.get(f.selected).cloned() else { return vec![] };
                    if let Some(why) = blocked.get(f.selected).copied().flatten() {
                        let title = self.board_card(&hit).map(|c| format!(" ({}: {})", c.id, c.title)).unwrap_or_default();
                        self.message = Some(format!("{} is {why}{title}", hit.code));
                        return vec![];
                    }
                    picked.push(hit);
                }
                self.dialog = None;
                // Each one's tile on To do shows it loading.
                for h in &picked {
                    self.add_fetching(h.code.clone(), h.title.clone());
                }
                // Each by its VivaOS id and project: a code can repeat across projects.
                if let [one] = &picked[..] {
                    return vec![Effect::Send(ClientMsg::FetchCard { project, item: one.item() })];
                }
                let items = picked.iter().map(CardHit::item).collect();
                return vec![Effect::Send(ClientMsg::FetchCards { project, items })];
            }
            KeyCode::Enter => return Self::start_search(f, project),
            KeyCode::Down | KeyCode::Tab if found > 0 => {
                if f.in_list {
                    f.selected = (f.selected + 1).min(found - 1);
                } else {
                    f.in_list = true;
                }
            }
            KeyCode::Up | KeyCode::BackTab if f.in_list => {
                if f.selected == 0 {
                    f.in_list = false;
                } else {
                    f.selected -= 1;
                }
            }
            KeyCode::Home if f.in_list => f.selected = 0,
            KeyCode::End if f.in_list => f.selected = found.saturating_sub(1),
            _ => {
                if f.query.on_key(&key) {
                    f.in_list = false;
                }
            }
        }
        vec![]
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
            Some(Dialog::Fetch(_)) => return self.on_key_fetch(key, project),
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
                        self.set_busy(&card, format!("creating it in VivaOS ({tracker_project})…"), super::busy::Until::Tracker);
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
    fn the_import_searches_in_the_chosen_project() {
        let (mut app, _) = vivaos_app();
        let effects = app.on_key(Key::plain(KeyCode::Char('i')));
        assert!(matches!(&effects[..], [Effect::Send(ClientMsg::GetStatusRules { .. })]), "the projects come with the rules: {effects:?}");
        let rules = StatusRules { projects: vec!["Financfy".into(), "Financfy Enterprise For Garments".into()], ..Default::default() };
        app.on_daemon(DaemonMsg::StatusRules { project: "p".into(), rules });
        let Some(Dialog::Fetch(f)) = &app.dialog else { panic!() };
        assert_eq!(f.project_label(), FetchForm::ALL_PROJECTS);
        // Up reaches the project row; Right picks the next project.
        app.on_key(Key::plain(KeyCode::Up));
        assert!(app.hints().contains("VivaOS project"), "{}", app.hints());
        app.on_key(Key::plain(KeyCode::Right));
        app.on_key(Key::plain(KeyCode::Right));
        app.on_key(Key::plain(KeyCode::Down));
        app.on_paste("stock".into());
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        assert!(
            matches!(&effects[..], [Effect::Send(ClientMsg::SearchCards { query, tracker_project: Some(t), .. })] if query == "stock" && t == "Financfy Enterprise For Garments"),
            "{effects:?}"
        );
        app.on_daemon(DaemonMsg::SearchResults { project: "p".into(), query: "stock".into(), result: Ok(vec![]) });
        // Another project: the same search runs there at once.
        app.on_key(Key::plain(KeyCode::Up));
        let effects = app.on_key(Key::plain(KeyCode::Right));
        assert!(matches!(&effects[..], [Effect::Send(ClientMsg::SearchCards { tracker_project: None, .. })]), "back to every project: {effects:?}");
        app.on_key(Key::plain(KeyCode::Left));
        assert_eq!(app.fetch_project.as_deref(), Some("Financfy Enterprise For Garments"));
        // Opened again, the dialog starts on the project chosen last.
        app.on_key(Key::plain(KeyCode::Esc));
        app.on_key(Key::plain(KeyCode::Esc));
        app.on_key(Key::plain(KeyCode::Char('i')));
        let Some(Dialog::Fetch(f)) = &app.dialog else { panic!("{:?}", app.dialog) };
        assert_eq!(f.tracker_project().as_deref(), Some("Financfy Enterprise For Garments"));
    }

    #[test]
    fn a_list_of_codes_imports_several_cards() {
        // PLAN-29, 29.2.
        let (mut app, mut p) = vivaos_app();
        // ST-0050 of Financfy is on the board; the same code in another project is not it.
        let vivaos = |project: &str| tasktrail_core::model::Tracker { adapter: "vivaos".into(), code: "ST-0050".into(), project: project.into(), kind: Default::default(), id: None, fetched_at: None };
        let on = p.import_card("Stock", 0, vivaos("Financfy")).unwrap();
        app.on_daemon(DaemonMsg::CardChanged { project: "p".into(), card: on.clone() });
        assert!(app.on_board(&CardHit { code: "ST-0050".into(), project: "Financfy".into(), ..Default::default() }));
        assert!(!app.on_board(&CardHit { code: "ST-0050".into(), project: "Garments".into(), ..Default::default() }), "another project's ST-0050");
        let other = p.import_card("Stock (garments)", 0, vivaos("Garments")).unwrap();
        assert_eq!((on.id.as_str(), other.id.as_str(), other.code()), ("ST-0050", "ST-0050-2", "ST-0050"), "an id of its own, the code kept");
        app.on_key(Key::plain(KeyCode::Char('i')));
        app.on_paste("TK-0084, tk-0091,ST-0050 TK-0084 TK-0099".into());
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        let codes: Vec<String> = ["TK-0084", "TK-0091", "ST-0050", "TK-0099"].map(String::from).into();
        assert!(matches!(&effects[..], [Effect::Send(ClientMsg::LookupCards { codes: c, .. })] if *c == codes), "looked up, not searched: {effects:?}");
        // A search answer doesn't take a lookup's place.
        app.on_daemon(DaemonMsg::SearchResults { project: "p".into(), query: "TK-0084, tk-0091,ST-0050 TK-0084 TK-0099".into(), result: Ok(vec![]) });
        assert!(matches!(&app.dialog, Some(Dialog::Fetch(f)) if f.looking_up.is_some()));
        let hit = |code: &str, title: &str, missing: bool| CardHit { code: code.into(), title: title.into(), project: "Financfy".into(), status: "To Do".into(), missing, id: String::new() };
        let hits = vec![hit("TK-0084", "Fix GRN filter", false), hit("TK-0091", "Export", false), hit("ST-0050", "Stock", false), hit("TK-0099", "", true)];
        app.on_daemon(DaemonMsg::LookupResults { project: "p".into(), codes, result: Ok(hits) });
        let Some(Dialog::Fetch(f)) = &app.dialog else { panic!() };
        assert_eq!(f.ticked, [true, true, false, false], "every row that can be imported starts ticked");
        assert!(f.in_list);
        // Space unticks; a row on the board can't be ticked.
        app.on_key(Key::plain(KeyCode::Down));
        app.on_key(Key::plain(KeyCode::Char(' ')));
        app.on_key(Key::plain(KeyCode::Down));
        app.on_key(Key::plain(KeyCode::Char(' ')));
        assert!(app.message.as_deref().is_some_and(|m| m.contains("ST-0050 is on the board")), "{:?}", app.message);
        let Some(Dialog::Fetch(f)) = &app.dialog else { panic!() };
        assert_eq!(f.ticked, [true, false, false, false]);
        // a ticks all that can be; again, none.
        app.on_key(Key::plain(KeyCode::Char('a')));
        assert!(matches!(&app.dialog, Some(Dialog::Fetch(f)) if f.ticked == [true, true, false, false]));
        app.on_key(Key::plain(KeyCode::Char('a')));
        assert!(matches!(&app.dialog, Some(Dialog::Fetch(f)) if f.ticked == [false, false, false, false]));
        app.on_key(Key::plain(KeyCode::Char('a')));
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        assert!(
            matches!(&effects[..], [Effect::Send(ClientMsg::FetchCards { items, .. })] if items.iter().map(|i| (i.code.as_str(), i.project.as_str())).collect::<Vec<_>>() == [("TK-0084", "Financfy"), ("TK-0091", "Financfy")]),
            "the ticked rows, in the list's order: {effects:?}"
        );
        assert!(app.dialog.is_none());
        let tiles: Vec<String> = app.fetching.iter().map(|t| t.code.clone()).collect();
        assert_eq!(tiles, ["TK-0084", "TK-0091"], "a loading tile per code");
        app.on_daemon(DaemonMsg::FetchFailed { project: "p".into(), code: "TK-0091".into(), message: "not in VivaOS".into() });
        assert_eq!(app.fetching.len(), 1, "a failed one's tile goes; the other still waits");
    }

    #[test]
    fn edits_a_destination_status_rule() {
        let (mut app, _) = vivaos_app();
        app.col = 4;
        let effects = app.on_key(Key::plain(KeyCode::Char('S')));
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

        // v opens the card's worktree, which this card doesn't have yet; S is only for
        // destination columns.
        app.col = 0;
        assert!(app.on_key(Key::plain(KeyCode::Char('S'))).is_empty());
        assert!(app.dialog.is_none());
        assert!(app.on_key(Key::plain(KeyCode::Char('v'))).is_empty());
        assert!(app.message.as_deref().unwrap().contains("no workspace yet"));
    }

    #[test]
    fn fetches_and_makes_vivaos_tasks() {
        let (mut app, p) = vivaos_app();
        app.on_key(Key::plain(KeyCode::Char('i')));
        app.on_paste("grn".into());
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        assert!(matches!(&effects[..], [Effect::Send(ClientMsg::SearchCards { query, .. })] if query == "grn"), "{effects:?}");
        assert!(app.on_key(Key::plain(KeyCode::Enter)).is_empty(), "one search at a time");
        let hit = |code: &str, title: &str| CardHit { code: code.into(), title: title.into(), project: "Financfy".into(), status: "To Do".into(), missing: false, id: String::new() };
        let hits = vec![hit("ST-0050", "GRN filter"), hit("ST-0051", "GRN export")];
        app.on_daemon(DaemonMsg::SearchResults { project: "p".into(), query: "old".into(), result: Ok(vec![]) });
        assert!(matches!(&app.dialog, Some(Dialog::Fetch(f)) if f.searching.is_some()), "an older search is ignored");
        app.on_daemon(DaemonMsg::SearchResults { project: "p".into(), query: "grn".into(), result: Ok(hits) });
        app.on_key(Key::plain(KeyCode::Down));
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        assert!(matches!(&effects[..], [Effect::Send(ClientMsg::FetchCard { item, .. })] if item.code == "ST-0051" && item.project == "Financfy"), "only the picked card loads in full: {effects:?}");
        assert!(app.dialog.is_none());
        // It shows as a loading tile on Planning until it arrives or fails.
        assert_eq!(app.columns()[0].pending.iter().map(|t| t.code.as_str()).collect::<Vec<_>>(), ["ST-0051"]);
        app.on_daemon(DaemonMsg::FetchFailed { project: "p".into(), code: "ST-0051".into(), message: "signed out".into() });
        assert!(app.columns()[0].pending.is_empty());
        assert!(app.message.as_deref().unwrap().contains("signed out"));

        // Typing goes back to the text; the Search button searches from the list too.
        app.on_key(Key::plain(KeyCode::Char('i')));
        app.on_paste("x".into());
        app.on_key(Key::plain(KeyCode::Enter));
        app.on_daemon(DaemonMsg::SearchResults { project: "p".into(), query: "x".into(), result: Ok(vec![hit("ST-0001", "X")]) });
        assert!(matches!(&app.dialog, Some(Dialog::Fetch(f)) if f.in_list));
        let effects = app.on_key(FetchForm::SEARCH);
        assert!(matches!(&effects[..], [Effect::Send(ClientMsg::SearchCards { .. })]), "{effects:?}");
        app.dialog = None;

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

//! Keys for the workspace dialog and for a card's workspace: run, stop, open, quick start
//! (`W`), make a missing worktree again (`w`), run the checks (`V`).

use tasktrail_proto::{CardId, ClientMsg, OpenTarget};

use super::{App, Dialog, Effect, Screen};
use crate::keys::{Key, KeyCode};
use crate::work::{FormResult, LastChoice, WorkForm};

impl App {
    /// Opens the workspace dialog for a card and asks for the branches.
    pub(super) fn open_work(&mut self, card: CardId) -> Vec<Effect> {
        self.open_work_as(card, false)
    }

    /// Quick start (`W`): a new branch with last time's source, prefix and environment,
    /// the worktree made and the Worker started, with no questions. The dialog shows
    /// only when something needs choosing.
    pub(super) fn quick_start(&mut self, card: CardId) -> Vec<Effect> {
        let has_ws = self.model().and_then(|m| m.cards.get(&card)).is_some_and(|c| c.workspace.is_some());
        if has_ws {
            self.message = Some(format!("{card} has its worktree already: c starts its Worker"));
            return vec![];
        }
        self.open_work_as(card, true)
    }

    fn open_work_as(&mut self, card: CardId, quick: bool) -> Vec<Effect> {
        let (Some(project), Some(m)) = (self.project_id(), self.model()) else { return vec![] };
        if self.setting_up.as_ref() == Some(&card) {
            self.message = Some(format!("{card}'s workspace is being made"));
            return vec![];
        }
        // The branch's feature part is the task number (the tracker's code, else the local
        // id), so the branch names its task and commits on it get tagged (PLAN.md, Step 8).
        let code = m.cards.get(&card).map(|c| c.code().to_string()).unwrap_or_else(|| card.clone());
        let last = LastChoice { prefix: m.meta.last_prefix.as_deref(), source: m.meta.last_source.as_deref(), env: m.meta.last_env.as_deref() };
        let mut form = WorkForm::new(card.clone(), &code, last, &m.meta.settings.branch_pattern);
        form.quick = quick;
        form.shares = share_options(m, &card);
        if quick {
            self.set_busy(&card, "reading the branches…", super::busy::Until::WorkDone);
        } else {
            self.dialog = Some(Dialog::Work(Box::new(form.clone())));
        }
        self.quick_form = quick.then(|| Box::new(form));
        vec![Effect::Send(ClientMsg::GetBranches { project, card })]
    }

    /// The branches came for a workspace form: fill the dialog, or on quick start submit
    /// at once (or open the dialog with what needs choosing).
    pub(super) fn on_branches(&mut self, card: CardId, list: tasktrail_proto::BranchList) -> Vec<Effect> {
        if let Some(mut form) = self.quick_form.take().filter(|f| f.card == card) {
            self.busy.remove(&card);
            return match form.set_list(list) {
                Some(Ok(choice)) => {
                    let Some(project) = self.project_id() else { return vec![] };
                    self.setting_up = Some(card.clone());
                    vec![Effect::Send(ClientMsg::StartWork { project, card, choice })]
                }
                Some(Err(why)) => {
                    form.problem = Some(why.clone());
                    self.message = Some(format!("{card}: {why}"));
                    self.dialog = Some(Dialog::Work(form));
                    vec![]
                }
                None => vec![],
            };
        }
        if let Some(Dialog::Work(form)) = &mut self.dialog {
            if form.card == card {
                form.set_list(list);
            }
        }
        vec![]
    }

    pub(super) fn on_key_work_dialog(&mut self, key: Key) -> Vec<Effect> {
        let Some(Dialog::Work(form)) = &mut self.dialog else { return vec![] };
        match form.on_key(&key) {
            FormResult::Stay => vec![],
            FormResult::Cancel => {
                self.dialog = None;
                vec![]
            }
            FormResult::Submit(choice) => {
                let card = form.card.clone();
                self.dialog = None;
                let Some(project) = self.project_id() else { return vec![] };
                self.setting_up = Some(card.clone());
                vec![Effect::Send(ClientMsg::StartWork { project, card, choice })]
            }
        }
    }

    /// `U`: log the card's agent time on its tracker task, after checking the numbers.
    pub(super) fn open_log_work(&mut self, card: CardId) -> Vec<Effect> {
        let Some(m) = self.model() else { return vec![] };
        let Some(c) = m.cards.get(&card) else { return vec![] };
        if m.meta.settings.adapter != tasktrail_proto::Adapter::Vivaos {
            self.message = Some("logging time needs the VivaOS adapter (Settings → Tracker adapter)".into());
            return vec![];
        }
        let Some(t) = &c.tracker else {
            self.message = Some(format!("{card} is a local task: T makes it a VivaOS task first"));
            return vec![];
        };
        let form = crate::worklog::LogForm::new(card.clone(), t.code.clone(), c.unlogged_secs(), &c.title);
        self.dialog = Some(Dialog::LogWork(Box::new(form)));
        vec![]
    }

    pub(super) fn on_key_log_work(&mut self, key: Key) -> Vec<Effect> {
        let Some(Dialog::LogWork(form)) = &mut self.dialog else { return vec![] };
        match form.on_key(&key) {
            crate::worklog::LogResult::Stay => vec![],
            crate::worklog::LogResult::Cancel => {
                self.dialog = None;
                vec![]
            }
            crate::worklog::LogResult::Submit { minutes, note } => {
                let card = form.card.clone();
                self.dialog = None;
                let Some(project) = self.project_id() else { return vec![] };
                vec![Effect::Send(ClientMsg::LogWork { project, card, minutes, note })]
            }
        }
    }

    /// The card being looked at: the open one, else the selected one on the board.
    pub(super) fn current_card(&self) -> Option<CardId> {
        match (&self.screen, &self.card) {
            (Screen::Card, Some(view)) => Some(view.id.clone()),
            _ => self.selected_card(),
        }
    }

    pub(super) fn on_key_workspace(&mut self, key: Key) -> Vec<Effect> {
        let (Some(card), Some(project)) = (self.current_card(), self.project_id()) else { return vec![] };
        let ws = self.model().and_then(|m| m.cards.get(&card)).and_then(|c| c.workspace.clone());
        let has_ws = ws.is_some();
        let missing = ws.as_ref().is_some_and(|w| w.missing);
        let msg = match key.code {
            KeyCode::Char('W') => return self.quick_start(card),
            KeyCode::Char('w') if missing => {
                self.set_busy(&card, "making the worktree again…", super::busy::Until::WorkDone);
                ClientMsg::RecreateWorktree { project, card }
            }
            KeyCode::Char('w') => return self.open_work(card),
            _ if !has_ws => {
                self.message = Some(format!("{card} has no workspace yet: w picks its branch"));
                return vec![];
            }
            KeyCode::Char('r') => ClientMsg::RunDev { project, card },
            KeyCode::Char('x') => ClientMsg::StopDev { project, card },
            KeyCode::Char('o') => ClientMsg::OpenWorkspace { project, card, target: OpenTarget::Browser },
            KeyCode::Char('v') => ClientMsg::OpenWorkspace { project, card, target: OpenTarget::Editor },
            KeyCode::Char('V') => ClientMsg::RunChecks { project, card },
            KeyCode::Char('l') => {
                return match self.sessions.iter().rev().find(|s| s.card.as_deref() == Some(&card) && s.title.starts_with(tasktrail_proto::DEV_TITLE)) {
                    Some(s) => {
                        let id = s.id.clone();
                        self.open_session(id)
                    }
                    None => {
                        self.message = Some("no dev server output yet: r starts it".into());
                        vec![]
                    }
                };
            }
            _ => return vec![],
        };
        vec![Effect::Send(msg)]
    }
}

/// The cards whose worktree `card` can share (PLAN.md, 23.6): a worktree of their own,
/// there, not merged. One shared by several cards is offered once.
pub(crate) fn share_options(m: &crate::board::ProjectModel, card: &str) -> Vec<crate::work::ShareOption> {
    use tasktrail_core::model::CardStage;
    let mut out: Vec<crate::work::ShareOption> = Vec::new();
    let mut cards: Vec<_> = m.cards.values().filter(|c| c.id != card && c.stage != CardStage::Merged).collect();
    cards.sort_by(|a, b| a.created_at.cmp(&b.created_at).then(a.id.cmp(&b.id)));
    for c in cards {
        let Some(ws) = c.workspace.as_ref().filter(|w| !w.missing && !w.in_primary) else { continue };
        if let Some(o) = out.iter_mut().find(|o| m.cards.get(&o.card).and_then(|x| x.workspace.as_ref()).is_some_and(|w| w.same_worktree(ws))) {
            o.with.push(c.code().to_string());
            continue;
        }
        out.push(crate::work::ShareOption { card: c.id.clone(), code: c.code().to_string(), title: c.title.clone(), branch: ws.branch.clone(), with: Vec::new() });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::tests::open_app;
    use super::*;
    use tasktrail_proto::{BranchEntry, BranchList, DaemonMsg, WorkChoice};

    fn sent(effects: &[Effect]) -> Vec<&ClientMsg> {
        effects.iter().filter_map(|e| if let Effect::Send(m) = e { Some(m) } else { None }).collect()
    }

    #[test]
    fn moving_to_work_in_progress_asks_for_a_branch() {
        let (mut app, _) = open_app(&["Login page"]);
        let shift_right = Key { code: KeyCode::Right, mods: crate::keys::Mods { shift: true, ..Default::default() } };
        let effects = app.on_key(shift_right);
        assert!(matches!(sent(&effects)[..], [ClientMsg::GetBranches { .. }]), "{effects:?}");
        let Some(Dialog::Work(form)) = &app.dialog else { panic!() };
        let card = form.card.clone();
        assert_eq!(form.feature.text(), card.to_lowercase(), "the task number");

        let list = BranchList {
            branches: vec![BranchEntry { name: "main".into(), remote_only: false, worktree: None, in_primary: true, card: None }],
            environments: vec![],
            sources: vec!["main".into()],
            primary_branch: Some("main".into()),
            destinations: vec![],
        };
        app.on_daemon(DaemonMsg::Branches { project: "p".into(), card: card.clone(), list });
        // Enter picks the source and goes to the prefix; with no env files to choose,
        // Enter there creates it.
        assert!(app.on_key(Key::plain(KeyCode::Enter)).is_empty());
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        let [ClientMsg::StartWork { choice: WorkChoice::New { branch, source, .. }, .. }] = sent(&effects)[..] else {
            panic!("{effects:?} {:?}", app.dialog)
        };
        // No env files: the branch leaves the environment out.
        assert_eq!((branch.as_str(), source.as_str()), (format!("feature/{}", card.to_lowercase()).as_str(), "main"));
        assert_eq!(app.setting_up.as_ref(), Some(&card));
        assert!(app.dialog.is_none());
    }

    fn branches(app: &mut App, card: &str) -> Vec<Effect> {
        let entry = |name: &str| BranchEntry { name: name.into(), remote_only: false, worktree: None, in_primary: name == "main", card: None };
        let list = BranchList {
            branches: vec![entry("main"), entry("develop")],
            environments: vec!["dev".into()],
            sources: vec!["develop".into(), "main".into()],
            primary_branch: Some("main".into()),
            destinations: vec!["develop".into()],
        };
        app.on_daemon(DaemonMsg::Branches { project: "p".into(), card: card.into(), list }).0
    }

    #[test]
    fn quick_start_uses_last_choices_without_a_dialog() {
        let (mut app, _) = open_app(&["Login page"]);
        if let Some(m) = app.model_mut("p") {
            m.meta.last_prefix = Some("fix".into());
            m.meta.last_source = Some("main".into());
            m.meta.last_env = Some("dev".into());
        }
        let card = app.selected_card().unwrap();
        let effects = app.on_key(Key::plain(KeyCode::Char('W')));
        assert!(matches!(sent(&effects)[..], [ClientMsg::GetBranches { .. }]), "{effects:?}");
        assert!(app.dialog.is_none(), "no questions");
        assert_eq!(app.busy_text(&card).as_deref(), Some("reading the branches…"));
        let effects = branches(&mut app, &card);
        let [ClientMsg::StartWork { choice: WorkChoice::New { branch, source, .. }, .. }] = sent(&effects)[..] else { panic!("{effects:?}") };
        assert_eq!((branch.as_str(), source.as_str()), (format!("fix/dev@{}", card.to_lowercase()).as_str(), "main"));
        assert!(app.dialog.is_none());
    }

    #[test]
    fn quick_start_asks_when_it_cant_guess() {
        let (mut app, _) = open_app(&["Login page"]);
        let card = app.selected_card().unwrap();
        app.on_key(Key::plain(KeyCode::Char('W')));
        assert!(sent(&branches(&mut app, &card)).is_empty());
        let Some(Dialog::Work(form)) = &app.dialog else { panic!("the dialog opens: {:?}", app.message) };
        assert!(form.problem.as_deref().unwrap().contains("pick its source once"));
    }

    #[test]
    fn workspace_keys_need_a_workspace() {
        let (mut app, _) = open_app(&["a"]);
        app.on_key(Key::plain(KeyCode::Enter)); // open the card
        assert!(app.on_key(Key::plain(KeyCode::Char('r'))).is_empty());
        assert!(app.message.as_deref().unwrap().contains("no workspace"));
    }
}

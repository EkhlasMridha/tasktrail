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

    /// A card whose Planner is done and whose plan waits for the user to approve it.
    pub fn plan_ready(&self, card: &str) -> bool {
        let Some(c) = self.model().and_then(|m| m.cards.get(card)) else { return false };
        c.stage == tasktrail_proto::CardStage::Planning && c.waits.as_deref().is_some_and(|w| w.starts_with(tasktrail_core::model::PLAN_READY))
    }

    /// Quick start (`W`), and the approval of a plan: a new branch from the project's
    /// default source (else last time's), with last time's prefix and environment, the
    /// worktree made and the Worker started by itself, with no questions. The dialog shows
    /// only when something needs choosing. A card that has its worktree already (a clone)
    /// goes on to Work in Progress and its Worker starts.
    pub(super) fn quick_start(&mut self, card: CardId) -> Vec<Effect> {
        let has_ws = self.model().and_then(|m| m.cards.get(&card)).is_some_and(|c| c.workspace.is_some());
        if has_ws {
            let Some(project) = self.project_id() else { return vec![] };
            if !self.plan_ready(&card) {
                self.message = Some(format!("{card} has its worktree already: c starts its Worker"));
                return vec![];
            }
            if let Some(why) = self.provider_problem(self.default_provider()) {
                self.message = Some(format!("The Worker can't start: {why}"));
                return vec![];
            }
            let (cols, rows) = self.term_area;
            self.set_busy(&card, "starting the Worker…", super::busy::Until::Session);
            self.message = Some(format!("Plan approved: {card} goes on to Work in Progress"));
            return vec![Effect::Send(ClientMsg::StartAgent { project, card, role: tasktrail_proto::AgentRole::Worker, cols, rows })];
        }
        self.open_work_as(card, true)
    }

    /// `Y`: asks which column the clone goes to, the cursor on Planning.
    pub(super) fn ask_clone_board(&mut self, card: CardId) -> Vec<Effect> {
        let Some(m) = self.model() else { return vec![] };
        let boards: Vec<(tasktrail_proto::BoardId, String)> =
            m.boards.iter().filter(|b| !matches!(b.kind, tasktrail_proto::BoardKind::Destination { .. })).map(|b| (b.id.clone(), b.name.clone())).collect();
        let index = boards.iter().position(|(id, _)| id == tasktrail_core::model::PLANNING).unwrap_or(0);
        self.dialog = Some(Dialog::CloneTo { card, boards, index });
        vec![]
    }

    /// The column is chosen: the branch dialog first when a task there needs a branch.
    pub(super) fn clone_to(&mut self, card: CardId, board: tasktrail_proto::BoardId) -> Vec<Effect> {
        let Some(project) = self.project_id() else { return vec![] };
        let Some(b) = self.model().and_then(|m| m.boards.iter().find(|b| b.id == board)) else { return vec![] };
        if b.branch_need() == tasktrail_proto::BranchNeed::NotNeeded {
            self.message = Some(format!("Cloning {card} onto {}…", b.name));
            return vec![Effect::Send(ClientMsg::CloneCard { project, card, board, choice: None })];
        }
        let out = self.open_clone(card);
        if let Some(Dialog::Work(f)) = &mut self.dialog {
            f.clone_to = board;
        }
        out
    }

    /// Clone the card, to do the same task again on another source
    /// branch (another client's version). The dialog picks the clone's branch and
    /// environment as for any card; its worktree is made at once, so moving it to Work in
    /// Progress later makes nothing new.
    pub(super) fn open_clone(&mut self, card: CardId) -> Vec<Effect> {
        let original_branch = self.model().and_then(|m| m.cards.get(&card)).and_then(|c| c.workspace.as_ref()).map(|w| w.branch.clone());
        let out = self.open_work_as(card, false);
        if let Some(Dialog::Work(f)) = &mut self.dialog {
            f.clone = true;
            f.shares.clear();
            f.original_branch = original_branch;
        }
        out
    }

    /// The card has no worktree, and its Planner is to start: the Planner plans from the
    /// code, so the worktree comes first. With a default source branch the daemon makes it
    /// by itself (`false`); without one, the user picks the branch.
    pub fn planner_needs_branch(&self, card: &str) -> bool {
        let Some(m) = self.model() else { return false };
        let no_default = m.meta.settings.default_source.as_deref().map(str::trim).is_none_or(str::is_empty);
        // Only where Planning makes the branch (PLAN-47): else its Planner reads the checkout.
        let made_there = m.boards.iter().find(|b| b.kind == tasktrail_proto::BoardKind::Planning).is_none_or(|b| b.branch_need() == tasktrail_proto::BranchNeed::MadeHere);
        no_default && made_there && m.cards.get(card).is_some_and(|c| c.workspace.is_none() && c.stage == tasktrail_proto::CardStage::Planning)
    }

    /// The branch dialog for a card's worktree on Planning: its Planner starts there.
    pub(super) fn open_plan_work(&mut self, card: CardId) -> Vec<Effect> {
        let out = self.open_work_as(card.clone(), false);
        if let Some(Dialog::Work(f)) = &mut self.dialog {
            f.plan = true;
        }
        self.message = Some(format!("{card} needs its worktree first: the Planner plans from the code. Pick the branch to start from."));
        out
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
        // Quick start begins from the project's default source branch, when it has one.
        let default_source = m.meta.settings.default_source.as_deref().map(str::trim).filter(|s| quick && !s.is_empty());
        let last = LastChoice { prefix: m.meta.last_prefix.as_deref(), source: default_source.or(m.meta.last_source.as_deref()), env: m.meta.last_env.as_deref() };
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
            FormResult::Keep => {
                let (card, to) = (form.card.clone(), form.keep_move.clone());
                self.dialog = None;
                match to {
                    Some((board, index)) => self.move_card_to(card, board, index),
                    None => vec![],
                }
            }
            FormResult::Submit(choice) => {
                let (card, clone, plan, clone_to) = (form.card.clone(), form.clone, form.plan, form.clone_to.clone());
                self.dialog = None;
                let Some(project) = self.project_id() else { return vec![] };
                if clone {
                    let name = self.model().and_then(|m| m.boards.iter().find(|b| b.id == clone_to)).map(|b| b.name.clone()).unwrap_or_else(|| clone_to.clone());
                    self.message = Some(format!("Cloning {card} onto {name}…"));
                    return vec![Effect::Send(ClientMsg::CloneCard { project, card, board: clone_to, choice: Some(choice) })];
                }
                if plan {
                    let (cols, rows) = self.term_area;
                    self.focus = Some(card.clone());
                    self.set_busy(&card, "making the worktree, then the Planner…", super::busy::Until::Session);
                    return vec![Effect::Send(ClientMsg::PrepareWork { project, card, choice, cols, rows })];
                }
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
        // The task's time when it has a start (PLAN-29, 29.8), else its agents' as before.
        let form = match tasktrail_core::tasktime::TaskTime::of(c, &m.meta.settings.worklog.buffer, tasktrail_core::model::now()) {
            Some(time) => crate::worklog::LogForm::for_task(card.clone(), t.code.clone(), &time, &c.title),
            None => crate::worklog::LogForm::new(card.clone(), t.code.clone(), c.unlogged_secs(), &c.title),
        };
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
            // Running already: r shows its terminal; else it starts and the board stays in
            // front (PLAN-37 37.3): r again, l in the card view or the sessions list open it.
            KeyCode::Char('r') => match self.dev_session(&card) {
                Some(s) => {
                    let id = s.id.clone();
                    return self.open_session(id);
                }
                None => {
                    self.message = Some(format!("Starting {card}'s dev server…"));
                    ClientMsg::RunDev { project, card }
                }
            },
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

impl App {
    /// Moving a card off Planning to Work in Progress when it has a worktree of its own
    /// that nobody else works in and other cards have worktrees: the dialog asks whether it
    /// keeps its own (the first row, Enter) or joins one of theirs (PLAN-36). The daemon
    /// checks it hasn't been worked in.
    pub(super) fn offer_join(&mut self, card: &str, board: &str, index: Option<u32>) -> Option<Vec<Effect>> {
        use tasktrail_proto::{BoardKind, CardStage};
        let m = self.model()?;
        let to_wip = m.boards.iter().any(|b| b.id == board && b.kind == BoardKind::WorkInProgress);
        let c = m.cards.get(card).filter(|c| to_wip && c.stage == CardStage::Planning)?;
        let ws = c.workspace.as_ref().filter(|w| !w.missing && !w.in_primary)?;
        let alone = !m.cards.values().any(|o| o.id != card && o.workspace.as_ref().is_some_and(|w| w.same_worktree(ws)));
        let shares: Vec<_> = share_options(m, card).into_iter().filter(|o| o.branch != ws.branch).collect();
        if !alone || shares.is_empty() {
            return None;
        }
        let code = c.code().to_string();
        let mut form = WorkForm::new(card.to_string(), &code, LastChoice::default(), &m.meta.settings.branch_pattern);
        form.tab = crate::work::WorkTab::Share;
        form.shares = shares;
        form.keep = Some(ws.branch.clone());
        form.keep_move = Some((board.to_string(), index));
        self.dialog = Some(Dialog::Work(Box::new(form)));
        Some(vec![])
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
    fn a_card_with_an_unused_worktree_keeps_it_or_joins_another_when_it_moves() {
        let (mut app, mut p) = open_app(&["Login", "Logout"]);
        let ws = |branch: &str| tasktrail_proto::Workspace {
            branch: branch.into(),
            worktree: format!("/r.{}", branch.replace('/', "-")),
            origin: tasktrail_proto::WorkspaceOrigin::Existing,
            fork_point: None,
            env: None,
            port: None,
            domain: None,
            host: None,
            host_unlisted: false,
            provider: Default::default(),
            installed: false,
            in_primary: false,
            created: true,
            missing: false,
            deps: None,
        };
        let ids: Vec<CardId> = p.cards.keys().cloned().collect();
        let (login, logout) = if p.cards[&ids[0]].title == "Login" { (ids[0].clone(), ids[1].clone()) } else { (ids[1].clone(), ids[0].clone()) };
        p.set_workspace(&login, Some(ws("feature/login")), 1).unwrap();
        let (card, _) = p.move_card(&login, tasktrail_core::model::WIP, None, 2).unwrap();
        app.on_daemon(DaemonMsg::CardChanged { project: "p".into(), card });
        // Logout got its own worktree for its Planner, on Planning still.
        let card = p.set_workspace(&logout, Some(ws("feature/logout")), 3).unwrap();
        app.on_daemon(DaemonMsg::CardChanged { project: "p".into(), card });
        app.on_daemon(DaemonMsg::BoardsChanged { project: "p".into(), boards: p.boards.clone() });

        assert!(app.move_to(logout.clone(), tasktrail_core::model::WIP.into(), None).is_empty(), "nothing is sent yet");
        let Some(Dialog::Work(form)) = &app.dialog else { panic!("{:?}", app.dialog) };
        assert_eq!(form.keep.as_deref(), Some("feature/logout"));
        assert_eq!(form.shares.len(), 1);
        // Enter on the first row keeps its own: the card just moves.
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        assert!(matches!(sent(&effects)[..], [ClientMsg::MoveCard { .. }]), "{effects:?}");
        // Again, and join Login's worktree instead.
        app.move_to(logout.clone(), tasktrail_core::model::WIP.into(), None);
        app.on_key(Key::plain(KeyCode::Down));
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        assert!(matches!(sent(&effects)[..], [ClientMsg::StartWork { choice: WorkChoice::Share { card }, .. }] if *card == login), "{effects:?}");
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
        // The only question is the source: Enter there creates the branch, named after
        // last time's prefix (and environment, when there are env files).
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        let [ClientMsg::StartWork { choice: WorkChoice::New { branch, source, .. }, .. }] = sent(&effects)[..] else {
            panic!("{effects:?} {:?}", app.dialog)
        };
        // No env files: the branch leaves the environment out.
        assert_eq!((branch.as_str(), source.as_str()), (format!("feature/{}", card.to_lowercase()).as_str(), "main"));
        assert_eq!(app.setting_up.as_ref(), Some(&card));
        assert!(app.dialog.is_none());
    }

    #[test]
    fn a_click_goes_to_a_section_of_the_branch_dialog() {
        use crate::mouse::{Mouse, Target, CELL};
        use crate::work::{NewField, WorkTab};
        fn form(app: &App) -> &WorkForm {
            let Some(Dialog::Work(f)) = &app.dialog else { panic!("{:?}", app.dialog) };
            f
        }
        let (mut app, _) = open_app(&["Login page"]);
        let card = app.selected_card().unwrap();
        app.on_key(Key::plain(KeyCode::Char('w')));
        branches(&mut app, &card);
        if let Some(Dialog::Work(f)) = &mut app.dialog {
            f.list.as_mut().unwrap().environments.push("stylent".into());
        }
        // An environment is picked where it is clicked, not by stepping to it.
        app.on_mouse(Mouse::click(Target::Field { index: 1, step: CELL + 1 }));
        assert_eq!((form(&app).field, form(&app).chosen_env().as_deref()), (NewField::Env, Some("stylent")));
        app.on_mouse(Mouse::click(Target::Field { index: 2, step: 0 }));
        assert_eq!(form(&app).field, NewField::Prefix);
        app.on_mouse(Mouse::click(Target::Row(1)));
        assert_eq!((form(&app).field, form(&app).source, form(&app).env), (NewField::Source, 1, 1));
        app.on_mouse(Mouse::click(Target::Tab(1)));
        assert_eq!(form(&app).tab, WorkTab::Existing);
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
    fn y_clones_the_card_onto_planning_with_a_branch_of_its_own() {
        let (mut app, mut p) = open_app(&["Invoice export"]);
        let card = app.selected_card().unwrap();
        app.on_key(Key::plain(KeyCode::Char('Y')));
        assert!(matches!(&app.dialog, Some(Dialog::CloneTo { .. })), "{:?}", app.dialog);
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        assert!(matches!(sent(&effects)[..], [ClientMsg::GetBranches { .. }]), "{effects:?}");
        let Some(Dialog::Work(form)) = &app.dialog else { panic!("{:?}", app.dialog) };
        assert!(form.clone && form.shares.is_empty(), "a clone works on a branch of its own");
        branches(&mut app, &card);
        // The source: main (typed to filter); Enter makes the clone's branch.
        for ch in "main".chars() {
            app.on_key(Key::plain(KeyCode::Char(ch)));
        }
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        let [ClientMsg::CloneCard { card: from, choice: Some(WorkChoice::New { source, .. }), .. }] = sent(&effects)[..] else { panic!("{effects:?} {:?}", app.dialog) };
        assert_eq!((from, source.as_str()), (&card, "main"));
        assert!(app.setting_up.is_none(), "the original isn't getting a workspace");

        // The clone comes, on Planning with its worktree: the message says so.
        let mut clone = p.clone_card(&card, "planning", 2).unwrap();
        clone.workspace = Some(tasktrail_proto::Workspace {
            branch: "feature/dev@x".into(),
            worktree: "/w".into(),
            origin: tasktrail_proto::WorkspaceOrigin::NewFromSource { source: "main".into() },
            fork_point: None,
            env: None,
            port: None,
            domain: None,
            host: None,
            host_unlisted: false,
            provider: Default::default(),
            installed: false,
            in_primary: false,
            created: true,
            missing: false,
            deps: None,
        });
        app.on_daemon(DaemonMsg::CardChanged { project: "p".into(), card: clone.clone() });
        app.on_daemon(DaemonMsg::BoardsChanged { project: "p".into(), boards: p.boards.clone() });
        app.on_daemon(DaemonMsg::WorkDone { project: "p".into(), card: clone.id.clone(), notes: vec![] });
        let m = app.message.clone().unwrap();
        assert!(m.contains(&format!("the clone of {card}")) && m.contains("on Planning"), "{m}");
        let row = app.columns()[0].cards.iter().find(|c| c.id == clone.id).cloned().unwrap();
        assert_eq!(row.clone_of.as_deref(), Some(card.as_str()));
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

    /// A project with no default source branch: nothing can guess where a branch starts.
    fn no_default_source(cards: &[&str]) -> (App, tasktrail_core::project::ProjectState) {
        let (mut app, p) = open_app(cards);
        let mut meta = p.meta.clone();
        meta.settings.default_source = None;
        app.on_daemon(tasktrail_proto::DaemonMsg::ProjectChanged { project: meta });
        (app, p)
    }

    #[test]
    fn the_planner_gets_its_worktree_first() {
        // With a default source branch, c starts the Planner: the daemon makes the worktree.
        let (mut app, _) = open_app(&["Login page"]);
        let card = app.selected_card().unwrap();
        let effects = app.on_key(Key::plain(KeyCode::Char('c')));
        assert!(matches!(sent(&effects)[..], [ClientMsg::StartAgent { role: tasktrail_proto::AgentRole::Planner, .. }]), "{effects:?}");
        assert_eq!(app.columns()[0].cards[0].busy.as_deref(), Some("making the worktree, then the Planner…"));

        // Without one, c opens the branch dialog for planning; Enter makes the worktree on
        // Planning (PrepareWork) and the Planner starts there.
        let (mut app, _) = no_default_source(&["Login page"]);
        let effects = app.on_key(Key::plain(KeyCode::Char('c')));
        assert!(matches!(sent(&effects)[..], [ClientMsg::GetBranches { .. }]), "{effects:?}");
        let Some(Dialog::Work(form)) = &app.dialog else { panic!("{:?}", app.dialog) };
        assert!(form.plan && !form.clone);
        assert!(app.message.as_deref().unwrap().contains("the Planner plans from the code"), "{:?}", app.message);
        assert!(app.hints().contains("then the Planner"), "{}", app.hints());
        branches(&mut app, &card);
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        let [ClientMsg::PrepareWork { card: c, choice: WorkChoice::New { source, .. }, .. }] = sent(&effects)[..] else { panic!("{effects:?}") };
        assert_eq!((c.as_str(), source.as_str()), (card.as_str(), "develop"), "the first branch to start from");
        assert!(app.dialog.is_none());
        assert_eq!(app.columns()[0].cards[0].busy.as_deref(), Some("making the worktree, then the Planner…"));
    }

    #[test]
    fn quick_start_asks_when_it_cant_guess() {
        let (mut app, _) = no_default_source(&["Login page"]);
        let card = app.selected_card().unwrap();
        app.on_key(Key::plain(KeyCode::Char('W')));
        assert!(sent(&branches(&mut app, &card)).is_empty());
        let Some(Dialog::Work(form)) = &app.dialog else { panic!("the dialog opens: {:?}", app.message) };
        assert!(form.problem.as_deref().unwrap().contains("pick its source once"));
    }

    #[test]
    fn r_starts_the_dev_server_and_stays_on_the_board() {
        let (mut app, mut p) = open_app(&["Invoice export"]);
        let card = app.selected_card().unwrap();
        let mut meta = p.cards.get(&card).unwrap().clone();
        meta.workspace = Some(tasktrail_proto::Workspace {
            branch: "feature/stylent@x".into(),
            worktree: "/w".into(),
            origin: tasktrail_proto::WorkspaceOrigin::Existing,
            fork_point: None,
            env: Some("stylent".into()),
            port: Some(21970),
            domain: Some("finstylentdev.com".into()),
            host: Some("invoice.finstylentdev.com".into()),
            host_unlisted: false,
            provider: Default::default(),
            installed: true,
            in_primary: false,
            created: true,
            missing: false,
            deps: None,
        });
        p.cards.insert(card.clone(), meta.clone());
        app.on_daemon(DaemonMsg::CardChanged { project: "p".into(), card: meta });
        let effects = app.on_key(Key::plain(KeyCode::Char('r')));
        assert!(matches!(sent(&effects)[..], [ClientMsg::RunDev { .. }]), "{effects:?}");

        // The daemon starts it: the board stays in front (PLAN-37 37.3).
        let info = tasktrail_proto::SessionInfo {
            id: "s1".into(),
            title: format!("{}{card}", tasktrail_proto::DEV_TITLE),
            status: tasktrail_proto::AgentStatus::Working,
            last_event: None,
            agent_session_id: None,
            provider: None,
            card: Some(card.clone()),
            role: None,
            project: Some("p".into()),
        };
        let (effects, _) = app.on_daemon(DaemonMsg::SessionChanged { info: info.clone() });
        assert!(sent(&effects).iter().all(|m| !matches!(m, ClientMsg::Attach { .. })), "its terminal stays closed: {effects:?}");
        assert_eq!(app.attached, None);
        let (effects, _) = app.on_daemon(DaemonMsg::SessionChanged { info });
        assert!(sent(&effects).is_empty(), "a later change doesn't open it either: {effects:?}");

        // r again shows the running server instead of starting another.
        let effects = app.on_key(Key::plain(KeyCode::Char('r')));
        assert!(sent(&effects).iter().all(|m| !matches!(m, ClientMsg::RunDev { .. })), "{effects:?}");
        assert!(sent(&effects).iter().any(|m| matches!(m, ClientMsg::Attach { .. })), "{effects:?}");
    }

    #[test]
    fn workspace_keys_need_a_workspace() {
        let (mut app, _) = open_app(&["a"]);
        app.on_key(Key::plain(KeyCode::Enter)); // open the card
        assert!(app.on_key(Key::plain(KeyCode::Char('r'))).is_empty());
        assert!(app.message.as_deref().unwrap().contains("no workspace"));
    }
}

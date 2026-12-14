//! Keys for the workspace dialog and for a card's workspace: run, stop, open.

use tasktrail_proto::{CardId, ClientMsg, OpenTarget};

use super::{App, Dialog, Effect, Screen};
use crate::keys::{Key, KeyCode};
use crate::work::{FormResult, WorkForm};

impl App {
    /// Opens the workspace dialog for a card and asks for the branches.
    pub(super) fn open_work(&mut self, card: CardId) -> Vec<Effect> {
        let (Some(project), Some(m)) = (self.project_id(), self.model()) else { return vec![] };
        if self.setting_up.as_ref() == Some(&card) {
            self.message = Some(format!("{card}'s workspace is being made"));
            return vec![];
        }
        // The branch's feature part is the task number (the tracker's code, else the local
        // id), so the branch names its task and commits on it get tagged (PLAN.md, Step 8).
        let code = m.cards.get(&card).map(|c| c.code().to_string()).unwrap_or_else(|| card.clone());
        let form = WorkForm::new(card.clone(), &code, m.meta.last_prefix.as_deref(), &m.meta.settings.branch_pattern);
        self.dialog = Some(Dialog::Work(Box::new(form)));
        vec![Effect::Send(ClientMsg::GetBranches { project, card })]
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

    /// The card being looked at: the open one, else the selected one on the board.
    pub(super) fn current_card(&self) -> Option<CardId> {
        match (&self.screen, &self.card) {
            (Screen::Card, Some(view)) => Some(view.id.clone()),
            _ => self.selected_card(),
        }
    }

    pub(super) fn on_key_workspace(&mut self, key: Key) -> Vec<Effect> {
        let (Some(card), Some(project)) = (self.current_card(), self.project_id()) else { return vec![] };
        let has_ws = self.model().and_then(|m| m.cards.get(&card)).is_some_and(|c| c.workspace.is_some());
        let msg = match key.code {
            KeyCode::Char('w') => return self.open_work(card),
            _ if !has_ws => {
                self.message = Some(format!("{card} has no workspace yet: w picks its branch"));
                return vec![];
            }
            KeyCode::Char('r') => ClientMsg::RunDev { project, card },
            KeyCode::Char('x') => ClientMsg::StopDev { project, card },
            KeyCode::Char('o') => ClientMsg::OpenWorkspace { project, card, target: OpenTarget::Browser },
            KeyCode::Char('v') => ClientMsg::OpenWorkspace { project, card, target: OpenTarget::Editor },
            KeyCode::Char('l') => {
                return match self.sessions.iter().rev().find(|s| s.card.as_deref() == Some(&card)) {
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

    #[test]
    fn workspace_keys_need_a_workspace() {
        let (mut app, _) = open_app(&["a"]);
        app.on_key(Key::plain(KeyCode::Enter)); // open the card
        assert!(app.on_key(Key::plain(KeyCode::Char('r'))).is_empty());
        assert!(app.message.as_deref().unwrap().contains("no workspace"));
    }
}

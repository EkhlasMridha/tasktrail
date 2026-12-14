//! Cross-branch extras in the client (build step 8): choosing what a merge brings, and the
//! "waiting for the next stage" filter.

use tasktrail_proto::{BoardKind, ClientMsg, MergeMode};

use super::{App, Dialog, Effect};
use crate::keys::{Key, KeyCode};
use crate::text::TextInput;

impl App {
    /// The merge choice: ↑↓ / 1 / 2 pick, Enter merges, Esc leaves the card where it is.
    pub(super) fn on_key_merge_choice(&mut self, key: Key) -> Vec<Effect> {
        let Some(Dialog::MergeChoice { card, board, branch, own, index, .. }) = &mut self.dialog else { return vec![] };
        match key.code {
            KeyCode::Esc => {
                self.message = Some(format!("{card} stays where it is: nothing was merged into {branch}"));
                self.dialog = None;
            }
            KeyCode::Up | KeyCode::Down | KeyCode::Tab => *index = 1 - *index,
            KeyCode::Char('1') => *index = 0,
            KeyCode::Char('2') => *index = 1,
            KeyCode::Enter if *index == 1 && own.is_empty() => {
                self.message = Some("the task has no commits of its own here: merge the whole branch, or cancel".into());
            }
            KeyCode::Enter => {
                let mode = if *index == 1 { MergeMode::OwnCommits } else { MergeMode::Whole };
                let (card, board, branch) = (card.clone(), board.clone(), branch.clone());
                self.dialog = None;
                let Some(project) = self.project_id() else { return vec![] };
                self.message = Some(match mode {
                    MergeMode::Whole => format!("{card}: merging the whole branch into {branch}…"),
                    MergeMode::OwnCommits => format!("{card}: picking its own commits onto {branch} and merging them…"),
                });
                return vec![Effect::Send(ClientMsg::MergeCard { project, card, board, mode })];
            }
            _ => {}
        }
        vec![]
    }

    /// `f` on a destination board: the cards in its branch that aren't in the next
    /// stage's branch yet (`in:dev -in:main`). Pressed again, the filter goes.
    pub(super) fn waiting_filter(&mut self) {
        let Some(m) = self.model() else { return };
        let cols = self.columns();
        let Some(id) = cols.get(self.col).map(|c| c.board_id.clone()) else { return };
        let branches: Vec<(String, String)> = m
            .boards
            .iter()
            .filter_map(|b| match &b.kind {
                BoardKind::Destination { branch, .. } => Some((b.id.clone(), branch.clone())),
                _ => None,
            })
            .collect();
        let Some(i) = branches.iter().position(|(b, _)| *b == id) else {
            self.message = Some("f works on a destination board: it lists what waits for the next stage".into());
            return;
        };
        let this = &branches[i].1;
        let (text, note) = match branches.get(i + 1) {
            Some((_, next)) => (format!("in:{this} -in:{next}"), format!("in {this}, not yet in {next}")),
            None => (format!("in:{this}"), format!("in {this}")),
        };
        if self.filter.text() == text {
            self.filter = TextInput::default();
            self.message = Some("Filter cleared".into());
        } else {
            self.filter = TextInput::new(&text);
            self.message = Some(format!("Showing the cards {note} (f again clears)"));
        }
        self.fix_selection();
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::open_app;
    use super::*;
    use tasktrail_proto::{CommitLine, DaemonMsg, Placement, PlacementState, Stage};

    #[test]
    fn a_merge_bringing_other_work_asks_first() {
        let (mut app, _) = open_app(&["a"]);
        let card = app.selected_card().unwrap();
        let line = |s: &str| CommitLine { hash: "0123456789abcdef".into(), subject: s.into() };
        app.on_daemon(DaemonMsg::MergeChoice {
            project: "p".into(),
            card: card.clone(),
            board: "dest:main".into(),
            branch: "main".into(),
            own: vec![line("#TT-1: mine")],
            other: vec![line("someone else's")],
        });
        let Some(Dialog::MergeChoice { index: 1, .. }) = &app.dialog else { panic!("{:?}", app.dialog) };
        app.on_key(Key::plain(KeyCode::Char('1')));
        app.on_key(Key::plain(KeyCode::Down));
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        assert!(matches!(&effects[..], [Effect::Send(ClientMsg::MergeCard { mode: MergeMode::OwnCommits, board, .. })] if board == "dest:main"), "{effects:?}");

        // Nothing of its own: only the whole branch can go.
        app.on_daemon(DaemonMsg::MergeChoice { project: "p".into(), card, board: "dest:main".into(), branch: "main".into(), own: vec![], other: vec![line("x")] });
        app.on_key(Key::plain(KeyCode::Char('2')));
        assert!(app.on_key(Key::plain(KeyCode::Enter)).is_empty());
        app.on_key(Key::plain(KeyCode::Esc));
        assert!(app.dialog.is_none() && app.message.as_deref().unwrap().contains("nothing was merged"));
    }

    #[test]
    fn f_shows_what_waits_for_the_next_stage() {
        let (mut app, mut p) = open_app(&["a", "b"]);
        p.add_destination("dev", Stage::Dev).unwrap();
        p.add_destination("main", Stage::Staging).unwrap();
        let ids: Vec<String> = p.boards[0].card_ids.clone();
        let c = p.cards.get_mut(&ids[0]).unwrap();
        c.placements.push(Placement { branch: "dev".into(), state: PlacementState::Merged { commit: "x".into() }, at: 1, merge_worktree: None, base: None, newer_commits: false, picked: None });
        let meta = c.clone();
        app.on_daemon(DaemonMsg::BoardsChanged { project: "p".into(), boards: p.boards.clone() });
        app.on_daemon(DaemonMsg::CardChanged { project: "p".into(), card: meta });

        app.on_key(Key::plain(KeyCode::Char('f')));
        assert!(app.message.as_deref().unwrap().contains("destination board"));
        app.col = 4; // dev
        app.on_key(Key::plain(KeyCode::Char('f')));
        assert_eq!(app.filter.text(), "in:dev -in:main");
        let cols = app.columns();
        assert_eq!(cols[0].cards.len(), 1, "only the card in dev shows, on its own board too");
        assert_eq!(cols[4].cards.len(), 1);
        app.on_key(Key::plain(KeyCode::Char('f')));
        assert!(app.filter.is_empty());
    }
}

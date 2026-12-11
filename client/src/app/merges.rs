//! Merges in the client: an open merge's keys on the card (resolve, commit, cancel) and
//! the refresh key on the board.

use tasktrail_proto::{BoardKind, CardId, ClientMsg, Placement, Stage};

use super::{App, Effect, Screen};
use crate::keys::{Key, KeyCode};

/// One step of a card's progress line: a destination branch, its stage and whether the
/// task is in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageStep {
    pub branch: String,
    pub stage: Stage,
    pub placement: Option<Placement>,
}

impl App {
    /// The card's open merge, if there is one.
    pub fn open_merge(&self, card: &str) -> Option<&Placement> {
        self.model()?.cards.get(card)?.placements.iter().find(|p| p.state.is_open())
    }

    /// The destination branches in board order, with the card's placement in each: the
    /// "dev ✓ → staging ✓ → production …" line (PLAN.md, Step 7).
    pub fn progress(&self, card: &str) -> Vec<StageStep> {
        let Some(m) = self.model() else { return vec![] };
        let c = m.cards.get(card);
        m.boards
            .iter()
            .filter_map(|b| match &b.kind {
                BoardKind::Destination { branch, stage } => Some(StageStep {
                    branch: branch.clone(),
                    stage: *stage,
                    placement: c.and_then(|c| c.placement(branch).cloned()),
                }),
                _ => None,
            })
            .collect()
    }

    pub(super) fn refresh(&mut self) -> Vec<Effect> {
        let Some(project) = self.project_id() else { return vec![] };
        self.message = Some("Fetching and checking branches…".into());
        vec![Effect::Send(ClientMsg::Refresh { project })]
    }

    /// E open in the editor · C commit · X cancel, for the card's open merge.
    pub(super) fn on_key_merge(&mut self, key: Key) -> Vec<Effect> {
        let card: Option<CardId> = match (&self.screen, &self.card) {
            (Screen::Card, Some(v)) => Some(v.id.clone()),
            _ => self.selected_card(),
        };
        let (Some(card), Some(project)) = (card, self.project_id()) else { return vec![] };
        let Some(branch) = self.open_merge(&card).map(|p| p.branch.clone()) else {
            self.message = Some(format!("{card} has no open merge: moving it to a destination board merges it"));
            return vec![];
        };
        let msg = match key.code {
            KeyCode::Char('E') => ClientMsg::OpenMerge { project, card, branch },
            KeyCode::Char('C') => {
                self.message = Some(format!("{card}: committing the merge into {branch}…"));
                ClientMsg::FinishMerge { project, card, branch }
            }
            KeyCode::Char('X') => ClientMsg::CancelMerge { project, card, branch },
            _ => return vec![],
        };
        vec![Effect::Send(msg)]
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::open_app;
    use super::*;
    use tasktrail_proto::{DaemonMsg, PlacementState};

    #[test]
    fn open_merges_get_the_merge_keys() {
        let (mut app, mut p) = open_app(&["a"]);
        let card = app.selected_card().unwrap();
        app.on_key(Key::plain(KeyCode::Enter)); // the card screen
        assert!(app.on_key(Key::plain(KeyCode::Char('C'))).is_empty());
        assert!(app.message.as_deref().unwrap().contains("no open merge"));

        p.add_destination("dev", Stage::Dev).unwrap();
        let c = p.cards.get_mut(&card).unwrap();
        c.placements.push(Placement {
            branch: "dev".into(),
            state: PlacementState::Conflicts { count: 2 },
            at: 1,
            merge_worktree: Some("D:/m".into()),
            base: Some("abc".into()),
            newer_commits: false,
            picked: None,
        });
        let meta = c.clone();
        app.on_daemon(DaemonMsg::BoardsChanged { project: "p".into(), boards: p.boards.clone() });
        app.on_daemon(DaemonMsg::CardChanged { project: "p".into(), card: meta });

        // It shows on the dev board too, though it lives on Planning.
        let cols = app.columns();
        assert_eq!(cols.len(), 3);
        let dev = cols.iter().find(|c| c.name == "dev").unwrap();
        assert!(dev.cards[0].placed_only && matches!(dev.cards[0].placement.as_ref().unwrap().state, PlacementState::Conflicts { count: 2 }));
        assert_eq!(app.progress(&card)[0].branch, "dev");

        let effects = app.on_key(Key::plain(KeyCode::Char('C')));
        assert!(matches!(&effects[..], [Effect::Send(ClientMsg::FinishMerge { branch, .. })] if branch == "dev"), "{effects:?}");
        let effects = app.on_key(Key::plain(KeyCode::Char('F')));
        assert!(matches!(&effects[..], [Effect::Send(ClientMsg::Refresh { .. })]), "{effects:?}");
    }
}

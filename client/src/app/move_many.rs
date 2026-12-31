//! `m` with several cards (PLAN-37 37.2): on the board, `m` picks the selected card, `↑ ↓`
//! move a cursor in the same column, Space picks or unpicks the card under it and `a` picks
//! them all. `← →` (or `1`-`9`) choose where they go, Enter moves them together. The picks
//! never leave the column `m` was pressed in: the arrows move where they go, not the cursor.

use std::collections::HashSet;

use tasktrail_proto::{BoardId, BoardKind, CardId, ClientMsg};

use super::{App, Dialog, Effect, Moving};
use crate::keys::{Key, KeyCode};

impl App {
    pub(super) fn on_key_moving(&mut self, key: Key) -> Vec<Effect> {
        let cols = self.columns();
        let Some(mut moving) = self.moving.clone() else { return vec![] };
        // Picking: the column the picks come from keeps the keyboard, and a picked card
        // that left it meanwhile (an agent, another window) is no longer picked.
        if let Some(from) = &moving.from {
            let Some(i) = cols.iter().position(|c| &c.board_id == from && !c.minimized) else {
                self.moving = None;
                self.message = Some("The column the cards came from is gone: nothing moved".into());
                return vec![];
            };
            self.col = i;
            let here: HashSet<&str> = cols[i].cards.iter().map(|c| c.id.as_str()).collect();
            moving.picked.retain(|c| here.contains(c.as_str()));
        }
        let picking = moving.from.is_some();
        let (row, len) = (self.row(self.col), cols.get(self.col).map_or(0, |c| c.cards.len()));
        match key.code {
            KeyCode::Esc => {
                self.moving = None;
                return vec![];
            }
            KeyCode::Left | KeyCode::Char('h') => moving.target = moving.target.saturating_sub(1),
            KeyCode::Right | KeyCode::Char('l') => moving.target = (moving.target + 1).min(cols.len().saturating_sub(1)),
            KeyCode::Up | KeyCode::Char('k') if picking => self.set_row(self.col, row.saturating_sub(1)),
            KeyCode::Down | KeyCode::Char('j') if picking => self.set_row(self.col, (row + 1).min(len.saturating_sub(1))),
            KeyCode::Char(' ') if picking => {
                if let Some(card) = self.selected_card() {
                    match moving.picked.iter().position(|c| *c == card) {
                        Some(at) => {
                            moving.picked.remove(at);
                        }
                        None => moving.picked.push(card),
                    }
                }
            }
            KeyCode::Char('a') if picking => {
                let all: Vec<CardId> = cols[self.col].cards.iter().map(|c| c.id.clone()).collect();
                moving.picked = if all.iter().all(|c| moving.has(c)) { Vec::new() } else { all };
            }
            KeyCode::Char(c @ '1'..='9') => {
                let target = c as usize - '1' as usize;
                if target < cols.len() {
                    return self.finish_move(moving, cols[target].board_id.clone());
                }
            }
            KeyCode::Enter | KeyCode::Char('m') => {
                if let Some(col) = cols.get(moving.target) {
                    return self.finish_move(moving, col.board_id.clone());
                }
                self.moving = None;
                return vec![];
            }
            _ => {}
        }
        self.moving = Some(moving);
        vec![]
    }

    /// Moves what `moving` holds to `board`: one card as before, several together.
    fn finish_move(&mut self, moving: Moving, board: BoardId) -> Vec<Effect> {
        if moving.from.is_none() {
            self.moving = None;
            self.focus = Some(moving.card.clone());
            return self.move_to(moving.card, board, None);
        }
        match moving.picked.len() {
            0 => {
                self.message = Some("Nothing picked: Space picks the card under the cursor".into());
                self.moving = Some(moving);
                vec![]
            }
            1 => {
                self.moving = None;
                let card = moving.picked[0].clone();
                self.focus = Some(card.clone());
                self.move_to(card, board, None)
            }
            _ if moving.from.as_deref() == Some(board.as_str()) => {
                let name = self.columns().get(self.col).map(|c| c.name.clone()).unwrap_or_default();
                self.message = Some(format!("They are on {name} already: ← → picks another column"));
                self.moving = Some(moving);
                vec![]
            }
            _ => {
                self.moving = None;
                // In the order they have in their column, so they land in that order.
                let order: Vec<CardId> = self.columns().get(self.col).map(|c| c.cards.iter().map(|r| r.id.clone()).collect()).unwrap_or_default();
                let mut cards = moving.picked;
                cards.sort_by_key(|c| order.iter().position(|o| o == c).unwrap_or(usize::MAX));
                self.move_many(cards, board)
            }
        }
    }

    /// Several cards to `board`: those that can't go stay and are named; one question when
    /// agents stop, cards are merged or To do cards could start their Planners.
    pub(super) fn move_many(&mut self, cards: Vec<CardId>, board: BoardId) -> Vec<Effect> {
        let Some(project) = self.project_id() else { return vec![] };
        let Some(m) = self.model() else { return vec![] };
        let Some(target) = m.boards.iter().find(|b| b.id == board) else { return vec![] };
        let (name, kind) = (target.name.clone(), target.kind.clone());
        let mut going: Vec<CardId> = Vec::new();
        let mut stay: Vec<String> = Vec::new();
        let mut planners: Vec<CardId> = Vec::new();
        let mut stops: Vec<String> = Vec::new();
        for card in &cards {
            let Some(c) = m.cards.get(card) else { continue };
            let code = c.code().to_string();
            let leaves = c.home_board != board;
            if leaves && c.lost_its_way_back(&kind) {
                stay.push(format!("{code}'s worktree folder is gone (w makes it again)"));
            } else if kind.is_work() && c.workspace.is_none() && c.parts.is_empty() {
                stay.push(format!("{code} needs its branch first (w)"));
            } else {
                if self.is_todo_to_planning(card, &board) {
                    planners.push(card.clone());
                }
                // Its parts go along: their agents stop too, each named once.
                for id in std::iter::once(card.clone()).chain(self.parts_moving(card, &board)) {
                    if let Some(role) = self.working_agent_leaving(&id, &board) {
                        let stop = format!("the {} on {}", role.name(), m.cards.get(&id).map_or(id.as_str(), |c| c.code()));
                        if !stops.contains(&stop) {
                            stops.push(stop);
                        }
                    }
                }
                going.push(card.clone());
            }
        }
        let note = (!stay.is_empty()).then(|| format!("Staying: {}", stay.join(" · ")));
        if going.is_empty() {
            self.message = Some(format!("Nothing moved to {name}. {}", note.unwrap_or_default()).trim_end().to_string());
            return vec![];
        }
        self.focus = going.first().cloned();
        let mut asks: Vec<String> = Vec::new();
        if !stops.is_empty() {
            asks.push(format!("{} stops with the move.", and_list(&stops)));
        }
        if let BoardKind::Destination { branch, .. } = &kind {
            asks.push(format!("They are merged into {branch}, one after another."));
        }
        if !planners.is_empty() {
            asks.push(format!("y starts the Planner on the {} from To do, m only moves them.", planners.len()));
        }
        if asks.is_empty() {
            self.message = note;
            return vec![Effect::Send(ClientMsg::MoveCards { project, cards: going, board })];
        }
        let text = format!("Move {} cards to {name}? {}", going.len(), asks.join(" "));
        self.dialog = Some(Dialog::ConfirmBatch { cards: going, board, planners, text, note });
        vec![]
    }

    pub(super) fn on_key_confirm_batch(&mut self, key: Key) -> Vec<Effect> {
        let Some(Dialog::ConfirmBatch { cards, board, planners, note, .. }) = self.dialog.take() else { return vec![] };
        let Some(project) = self.project_id() else { return vec![] };
        let plan = match key.code {
            KeyCode::Char('y') | KeyCode::Enter => true,
            KeyCode::Char('m') if !planners.is_empty() => false,
            _ => {
                self.message = Some("Nothing moved".into());
                return vec![];
            }
        };
        // One card (with its parts) moves as one card does: the daemon says what went along.
        let mut out = vec![Effect::Send(match &cards[..] {
            [card] => ClientMsg::MoveCard { project: project.clone(), card: card.clone(), board, index: None },
            _ => ClientMsg::MoveCards { project: project.clone(), cards, board },
        })];
        let mut notes: Vec<String> = note.into_iter().collect();
        if plan && !planners.is_empty() {
            if let Some(why) = self.provider_problem(self.default_provider()) {
                notes.push(format!("The Planners can't start: {} is {why}", self.default_provider().name()));
            } else {
                let (cols, rows) = self.term_area;
                for card in planners {
                    // No worktree and no default source: its Workspace dialog is one card's
                    // question, so it waits for c on the card.
                    if self.planner_needs_branch(&card) {
                        notes.push(format!("{card} needs its branch before the Planner: c on it"));
                        continue;
                    }
                    self.set_busy(&card, "starting the Planner…", super::busy::Until::Session);
                    out.push(Effect::Send(ClientMsg::StartAgent { project: project.clone(), card, role: tasktrail_proto::AgentRole::Planner, cols, rows }));
                }
            }
        }
        self.message = (!notes.is_empty()).then(|| notes.join(" · "));
        out
    }
}

/// "a, b and c".
fn and_list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{open_app, open_app_with_todo, sent, with_workspace};
    use super::*;

    fn key(c: char) -> Key {
        Key::plain(KeyCode::Char(c))
    }

    /// Cards on Planning, each with its worktree.
    fn planning_with_worktrees(cards: &[&str]) -> App {
        let (mut app, mut p) = open_app(cards);
        let ids: Vec<CardId> = p.cards.keys().cloned().collect();
        for id in ids {
            with_workspace(&mut app, &mut p, &id);
        }
        app
    }

    #[test]
    fn m_then_enter_still_moves_one_card() {
        let (mut app, _) = open_app(&["a", "b", "c"]);
        app.on_key(key('m'));
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        assert!(matches!(sent(&effects)[..], [ClientMsg::MoveCard { .. }]), "{effects:?}");
        assert!(app.moving.is_none());
    }

    #[test]
    fn space_picks_more_cards_of_the_column_and_enter_moves_them_together() {
        let mut app = planning_with_worktrees(&["a", "b", "c", "d"]);
        let col = app.col;
        let order: Vec<CardId> = app.columns()[col].cards.iter().map(|c| c.id.clone()).collect();
        app.on_key(key('m'));
        app.on_key(key('j'));
        app.on_key(key('j'));
        app.on_key(key(' '));
        app.on_key(key('k'));
        app.on_key(key(' '));
        // ← → move where they go; the cursor stays in the column.
        app.on_key(Key::plain(KeyCode::Right));
        assert_eq!(app.col, col, "the picks stay in their column");
        assert_eq!(app.moving.as_ref().unwrap().picked.len(), 3);
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        let [ClientMsg::MoveCards { cards, board, .. }] = &sent(&effects)[..] else { panic!("{effects:?} {:?}", app.message) };
        assert_eq!(cards, &order[..3].to_vec(), "in the column's order");
        assert_eq!(board, "wip");
        assert!(app.moving.is_none());
    }

    #[test]
    fn space_unpicks_and_esc_moves_nothing() {
        let (mut app, _) = open_app(&["a", "b"]);
        app.on_key(key('m'));
        app.on_key(key(' ')); // unpicks the card m started on
        app.on_key(Key::plain(KeyCode::Right));
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        assert!(sent(&effects).is_empty(), "{effects:?}");
        assert!(app.message.as_deref().unwrap().contains("Nothing picked"));
        assert!(app.moving.is_some(), "still picking");
        let effects = app.on_key(Key::plain(KeyCode::Esc));
        assert!(sent(&effects).is_empty());
        assert!(app.moving.is_none());
    }

    #[test]
    fn a_picks_all_shown_cards_and_again_none() {
        let (mut app, _) = open_app(&["a", "b", "c"]);
        app.on_key(key('m'));
        app.on_key(key('a'));
        let n = app.columns()[app.col].cards.len();
        assert_eq!(app.moving.as_ref().unwrap().picked.len(), n);
        app.on_key(key('a'));
        assert!(app.moving.as_ref().unwrap().picked.is_empty());
    }

    #[test]
    fn the_same_column_moves_nothing() {
        let mut app = planning_with_worktrees(&["a", "b"]);
        app.on_key(key('m'));
        app.on_key(key('a'));
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        assert!(sent(&effects).is_empty(), "{effects:?}");
        assert!(app.message.as_deref().unwrap().contains("already"));
        assert!(app.moving.is_some());
    }

    #[test]
    fn several_to_work_in_progress_leave_the_cards_without_a_branch() {
        let (mut app, mut p) = open_app(&["a", "b"]);
        let with = app.columns()[app.col].cards[0].id.clone();
        with_workspace(&mut app, &mut p, &with);
        app.on_key(key('m'));
        app.on_key(key('a'));
        app.on_key(Key::plain(KeyCode::Right));
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        assert!(matches!(&sent(&effects)[..], [ClientMsg::MoveCards { cards, .. }] if *cards == vec![with.clone()]), "{effects:?}");
        let msg = app.message.clone().unwrap();
        assert!(msg.contains("needs its branch first"), "{msg}");
    }

    #[test]
    fn several_go_back_but_those_whose_worktree_is_gone() {
        let (mut app, mut p) = open_app(&["a", "b", "c"]);
        let ids: Vec<CardId> = app.columns()[app.col].cards.iter().map(|c| c.id.clone()).collect();
        for (i, id) in ids.iter().enumerate() {
            with_workspace(&mut app, &mut p, id);
            let (mut card, _) = p.move_card(id, "wip", None, 1).unwrap();
            card.workspace.as_mut().unwrap().missing = i == 1;
            app.on_daemon(tasktrail_proto::DaemonMsg::CardChanged { project: "p".into(), card });
        }
        let effects = app.move_many(ids.clone(), "planning".into());
        assert!(matches!(&sent(&effects)[..], [ClientMsg::MoveCards { cards, .. }] if *cards == [ids[0].clone(), ids[2].clone()]), "{effects:?}");
        assert!(app.message.as_deref().unwrap().contains("worktree folder is gone"), "{:?}", app.message);
    }

    #[test]
    fn to_do_to_planning_asks_once_about_the_planners() {
        let (mut app, _) = open_app_with_todo(&["a", "b", "c"]);
        app.on_key(key('m'));
        app.on_key(key('a'));
        app.on_key(Key::plain(KeyCode::Right));
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        assert!(sent(&effects).is_empty());
        let Some(Dialog::ConfirmBatch { planners, text, .. }) = &app.dialog else { panic!("{:?}", app.dialog) };
        assert_eq!(planners.len(), 3);
        assert!(text.contains("Planner"), "{text}");
        let saved = app.dialog.clone();
        // m only moves them.
        let effects = app.on_key(key('m'));
        assert!(matches!(&sent(&effects)[..], [ClientMsg::MoveCards { cards, .. }] if cards.len() == 3), "{effects:?}");
        // y moves them and starts three Planners.
        app.dialog = saved.clone();
        let effects = app.on_key(key('y'));
        let msgs = sent(&effects);
        assert!(matches!(msgs[0], ClientMsg::MoveCards { .. }), "{effects:?}");
        assert_eq!(msgs.iter().filter(|m| matches!(m, ClientMsg::StartAgent { role: tasktrail_proto::AgentRole::Planner, .. })).count(), 3, "{effects:?}");
        // Any other key moves nothing.
        app.dialog = saved;
        let effects = app.on_key(key('n'));
        assert!(sent(&effects).is_empty());
    }

    #[test]
    fn the_card_view_m_moves_one_card() {
        let (mut app, _) = open_app(&["a", "b"]);
        app.on_key(Key::plain(KeyCode::Enter)); // the card view
        app.on_key(key('m'));
        assert!(app.moving.as_ref().unwrap().from.is_none());
        app.on_key(key(' '));
        assert_eq!(app.moving.as_ref().unwrap().picked.len(), 1, "Space picks nothing there");
    }

    #[test]
    fn and_list_reads_as_words() {
        assert_eq!(and_list(&["a".into()]), "a");
        assert_eq!(and_list(&["a".into(), "b".into(), "c".into()]), "a, b and c");
    }
}

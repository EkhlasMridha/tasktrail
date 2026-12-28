//! A card and its parts (PLAN.md, 47): `^` goes up to the card this one is a part of, or
//! lists a card's own parts; and what moves along when a card with parts moves.

use tasktrail_core::cardwork::parts_to_move;
use tasktrail_proto::{BoardId, BoardKind, CardId};

use super::worktree::MemberRow;
use super::{App, Dialog, Effect, Key, KeyCode};
use crate::board::Filter;

impl App {
    /// The list's rows: the card this one is a part of, then its parts, in their order.
    pub fn part_rows(&self, card: &str) -> Vec<MemberRow> {
        let Some(m) = self.model() else { return vec![] };
        let Some(c) = m.cards.get(card) else { return vec![] };
        let filter = Filter::parse(&self.filter.text());
        c.parent
            .iter()
            .chain(&c.parts)
            .filter_map(|id| m.cards.get(id))
            .map(|c| MemberRow {
                id: c.id.clone(),
                code: c.code().to_string(),
                title: c.title.clone(),
                column: m.boards.iter().find(|b| b.id == c.home_board).map_or_else(String::new, |b| b.name.clone()),
                filtered: !m.keeps(&filter, c),
            })
            .collect()
    }

    /// `^`: a card with parts lists them; a part opens the card it belongs to.
    pub(super) fn open_parts(&mut self, card: CardId) -> Vec<Effect> {
        let Some(c) = self.model().and_then(|m| m.cards.get(&card)) else { return vec![] };
        let (parent, parts) = (c.parent.clone(), !c.parts.is_empty());
        if parts {
            // On the first part: the card above it is one key up.
            let index = usize::from(parent.is_some());
            self.dialog = Some(Dialog::Parts { card, index });
            return vec![];
        }
        match parent {
            Some(p) => self.open_parent(p),
            None => {
                self.message = Some("This task isn't a part of another, and has no parts.".into());
                vec![]
            }
        }
    }

    fn open_parent(&mut self, parent: CardId) -> Vec<Effect> {
        if self.model().is_some_and(|m| m.cards.contains_key(&parent)) {
            return self.open_card_view(parent);
        }
        self.message = Some(format!("{parent} is no longer on the board"));
        vec![]
    }

    pub(super) fn on_key_parts(&mut self, key: Key) -> Vec<Effect> {
        let Some(Dialog::Parts { card, index }) = self.dialog.take() else { return vec![] };
        let rows = self.part_rows(&card);
        let index = match key.code {
            KeyCode::Esc | KeyCode::Char('q') => return vec![],
            KeyCode::Enter => return rows.get(index).map(|r| r.id.clone()).map_or_else(Vec::new, |id| self.open_card_view(id)),
            KeyCode::Up | KeyCode::Char('k') => index.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => index + 1,
            _ => index,
        };
        if !rows.is_empty() {
            self.dialog = Some(Dialog::Parts { card, index: index.min(rows.len() - 1) });
        }
        vec![]
    }

    /// The parts, and theirs, that go along when `card` moves to `board`.
    pub(super) fn parts_moving(&self, card: &str, board: &str) -> Vec<CardId> {
        let Some(m) = self.model() else { return vec![] };
        let mut out: Vec<CardId> = Vec::new();
        let mut todo = vec![card.to_string()];
        while let Some(id) = todo.pop() {
            let Some(c) = m.cards.get(&id) else { continue };
            let parts = parts_to_move(&m.boards, c, board, |id| m.cards.get(id));
            todo.extend(parts.iter().cloned());
            out.extend(parts);
        }
        out
    }

    /// Asks once before a card with parts moves, when that stops agents at work or merges
    /// branches. `None`: nothing to ask, it moves like any card.
    pub(super) fn ask_group_move(&mut self, card: &CardId, board: &BoardId) -> Option<Vec<Effect>> {
        let parts = self.parts_moving(card, board);
        if parts.is_empty() {
            return None;
        }
        let m = self.model()?;
        let target = m.boards.iter().find(|b| b.id == *board)?;
        let code = |id: &CardId| m.cards.get(id).map_or_else(|| id.clone(), |c| c.code().to_string());
        let all = || std::iter::once(card).chain(&parts);
        let stops: Vec<String> = all().filter_map(|id| Some(format!("the {} on {}", self.working_agent_leaving(id, board)?.name(), code(id)))).collect();
        let n = parts.len();
        let s = if n == 1 { "" } else { "s" };
        let text = if let BoardKind::Destination { branch, .. } = &target.kind {
            let merging: Vec<&CardId> = all().filter(|id| m.cards.get(*id).is_some_and(|c| c.workspace.is_some())).collect();
            if merging.is_empty() {
                return None;
            }
            let early = merging.iter().filter(|id| m.cards.get(**id).is_some_and(|c| m.boards.iter().any(|b| b.id == c.home_board && b.kind.is_work() && b.kind != BoardKind::ReadyToMerge))).count();
            let early = if early == 0 { String::new() } else { format!(" {early} of them not ready to merge yet.") };
            format!("Merge {} into {branch}?{early} {} moves there once all its parts are in.", merging.iter().map(|id| code(id)).collect::<Vec<_>>().join(", "), code(card))
        } else if stops.is_empty() {
            return None;
        } else {
            format!("Move {} and its {n} part{s} to {}? This stops {}.", code(card), target.name, stops.join(", "))
        };
        let planners = if self.is_todo_to_planning(card, board) { vec![card.clone()] } else { vec![] };
        let text = if planners.is_empty() { text } else { format!("{text} y starts the Planner on {}, m only moves them.", code(card)) };
        self.dialog = Some(Dialog::ConfirmBatch { cards: vec![card.clone()], board: board.clone(), planners, text, note: None });
        Some(vec![])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::{open_app_with_todo, sent, with_workspace};
    use crate::app::Screen;
    use tasktrail_core::project::ProjectState;
    use tasktrail_proto::{ClientMsg, DaemonMsg, Stage};

    /// The first card with the others as its parts, all on To do.
    fn group(cards: &[&str]) -> (App, ProjectState, Vec<CardId>) {
        let (mut app, mut p) = open_app_with_todo(cards);
        p.add_destination("dev", Stage::Dev).unwrap();
        app.on_daemon(DaemonMsg::BoardsChanged { project: "p".into(), boards: p.boards.clone() });
        let mut ids: Vec<CardId> = p.cards.keys().cloned().collect();
        ids.sort();
        p.cards.get_mut(&ids[0]).unwrap().parts = ids[1..].to_vec();
        for id in &ids[1..] {
            p.cards.get_mut(id).unwrap().parent = Some(ids[0].clone());
        }
        for c in p.cards.values() {
            app.on_daemon(DaemonMsg::CardChanged { project: "p".into(), card: c.clone() });
        }
        (app, p, ids)
    }

    #[test]
    fn the_link_goes_up_and_the_list_goes_down() {
        let (mut app, _, ids) = group(&["a", "b", "c"]);
        let row = |app: &App, id: &str| app.columns().iter().flat_map(|c| c.cards.clone()).find(|r| r.id == id).unwrap();
        assert_eq!(row(&app, &ids[1]).part_of, Some((ids[0].clone(), "a".to_string())));
        assert!(row(&app, &ids[0]).has_parts && row(&app, &ids[0]).part_of.is_none());
        // A new title of the parent shows on its parts' tiles.
        let mut top = app.model().unwrap().cards[&ids[0]].clone();
        top.title = "Prints".into();
        app.on_daemon(DaemonMsg::CardChanged { project: "p".into(), card: top });
        assert_eq!(row(&app, &ids[1]).part_of.unwrap().1, "Prints");

        app.focus = Some(ids[2].clone());
        app.fix_selection();
        app.on_key(Key::plain(KeyCode::Char('^')));
        assert!(app.screen == Screen::Card && app.card.as_ref().unwrap().id == ids[0]);
        // There, the same key lists the parts.
        app.on_key(Key::plain(KeyCode::Char('^')));
        assert_eq!(app.part_rows(&ids[0]).len(), 2);
        app.on_key(Key::plain(KeyCode::Down));
        app.on_key(Key::plain(KeyCode::Down));
        app.on_key(Key::plain(KeyCode::Enter));
        assert_eq!(app.card.as_ref().unwrap().id, ids[2]);
    }

    #[test]
    fn a_card_with_parts_moves_without_a_branch_of_its_own() {
        let (mut app, _, ids) = group(&["a", "b", "c"]);
        let effects = app.move_card_to(ids[0].clone(), "wip".into(), None);
        assert!(matches!(&sent(&effects)[..], [ClientMsg::MoveCard { card, .. }] if *card == ids[0]), "{effects:?} {:?}", app.dialog);
        // A part on its own still needs one.
        let effects = app.move_card_to(ids[1].clone(), "wip".into(), None);
        assert!(!sent(&effects).iter().any(|m| matches!(m, ClientMsg::MoveCard { .. })), "{effects:?}");
    }

    #[test]
    fn merging_a_group_is_asked_once() {
        let (mut app, mut p, ids) = group(&["a", "b", "c"]);
        with_workspace(&mut app, &mut p, &ids[1]);
        let dev = p.boards.iter().find(|b| b.name == "dev").unwrap().id.clone();
        let effects = app.move_card_to(ids[0].clone(), dev, None);
        assert!(sent(&effects).is_empty(), "{effects:?}");
        let Some(Dialog::ConfirmBatch { text, .. }) = &app.dialog else { panic!("{:?}", app.dialog) };
        assert!(text.contains(&format!("Merge {} into dev?", ids[1])), "{text}");
        let effects = app.on_key(Key::plain(KeyCode::Char('y')));
        assert!(matches!(&sent(&effects)[..], [ClientMsg::MoveCard { card, .. }] if *card == ids[0]), "{effects:?}");
    }
}

//! Archiving from a branch column (PLAN-39). `Ctrl+A` asks how: a number of cards from the
//! bottom of the column, or cards picked one by one. `Ctrl+O` flips the board to the
//! archive: a page at a time, searchable, where picked cards are brought back.

use tasktrail_proto::{ArchivedCard, BoardId, BoardKind, CardId, ClientMsg};

use super::{App, Dialog, Effect, Screen};
use crate::board::{Column, ColumnKind};
use crate::keys::{Key, KeyCode};
use crate::text::TextInput;

/// Cards shown on a page of the archive, at most.
pub const PAGE: u32 = 20;

/// Picking the cards of one column to archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Archiving {
    pub board: BoardId,
    pub picked: Vec<CardId>,
}

impl Archiving {
    pub fn has(&self, card: &str) -> bool {
        self.picked.iter().any(|c| c == card)
    }
}

/// What `Ctrl+A` found on the column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchivePlan {
    pub board: BoardId,
    pub name: String,
    /// The cards that can be archived, top to bottom.
    pub ready: Vec<CardId>,
    /// How many of the cards shown can't be.
    pub blocked: usize,
}

/// The archive screen.
#[derive(Debug, Clone, Default)]
pub struct ArchiveView {
    /// The column it was opened from.
    pub branch: String,
    /// Every branch's archived cards, not only `branch`'s.
    pub all: bool,
    pub query: TextInput,
    /// Typing goes into `query`.
    pub searching: bool,
    pub page: u32,
    pub pages: u32,
    /// Cards that match, on every page.
    pub total: u32,
    pub rows: Vec<ArchivedCard>,
    pub loading: bool,
    pub cursor: usize,
    /// Kept across pages and searches.
    pub picked: Vec<CardId>,
}

impl ArchiveView {
    fn toggle(&mut self, card: CardId) {
        match self.picked.iter().position(|c| *c == card) {
            Some(at) => {
                self.picked.remove(at);
            }
            None => self.picked.push(card),
        }
    }

    /// Picks every card of the page, or unpicks them when they all are.
    fn toggle_page(&mut self) {
        let ids: Vec<CardId> = self.rows.iter().map(|c| c.id.clone()).collect();
        if ids.iter().all(|c| self.picked.contains(c)) {
            self.picked.retain(|c| !ids.contains(c));
        } else {
            for c in ids {
                if !self.picked.contains(&c) {
                    self.picked.push(c);
                }
            }
        }
    }
}

impl App {
    /// Why `card` can't be archived now, if it can't. The daemon checks again.
    pub fn archive_reason(&self, card: &str) -> Option<&'static str> {
        let m = self.model()?;
        let c = m.cards.get(card)?;
        let home = m.boards.iter().find(|b| b.id == c.home_board).map(|b| &b.kind);
        if let Some(why) = tasktrail_core::archive::archive_block(c, home) {
            return Some(why);
        }
        if self.project_sessions().iter().any(|s| s.status.is_running() && s.card.as_deref() == Some(card)) {
            return Some("an agent or its dev server is running");
        }
        if self.queue.iter().any(|q| q.project == m.meta.id && q.card == card) {
            return Some("its Worker is waiting for a slot");
        }
        if self.busy.contains_key(card) || self.setting_up.as_deref() == Some(card) {
            return Some("something is running on it");
        }
        None
    }

    /// The selected column, if it is a branch column; else a message saying so.
    fn branch_column(&mut self) -> Option<Column> {
        let col = self.columns().get(self.col).cloned()?;
        if col.kind != ColumnKind::Destination {
            self.message = Some("Archiving works on branch columns: select one first".into());
            return None;
        }
        Some(col)
    }

    /// `Ctrl+A`.
    pub(super) fn open_archive_menu(&mut self) -> Vec<Effect> {
        let Some(col) = self.branch_column() else { return vec![] };
        if col.minimized {
            self.message = Some(format!("Open {} first (z)", col.name));
            return vec![];
        }
        let ready: Vec<CardId> = col.cards.iter().filter(|c| self.archive_reason(&c.id).is_none()).map(|c| c.id.clone()).collect();
        if ready.is_empty() {
            let why = col.cards.first().and_then(|c| Some(format!(": {} can't, {}", c.code, self.archive_reason(&c.id)?)));
            self.message = Some(format!("Nothing on {} can be archived{}", col.name, why.unwrap_or_default()));
            return vec![];
        }
        let blocked = col.cards.len() - ready.len();
        self.dialog = Some(Dialog::ArchiveMenu { plan: Box::new(ArchivePlan { board: col.board_id, name: col.name, ready, blocked }), index: 0 });
        vec![]
    }

    /// `Ctrl+O`.
    pub(super) fn open_archive(&mut self) -> Vec<Effect> {
        let Some(col) = self.branch_column() else { return vec![] };
        let branch = self.model().and_then(|m| {
            m.boards.iter().find(|b| b.id == col.board_id).and_then(|b| match &b.kind {
                BoardKind::Destination { branch, .. } => Some(branch.clone()),
                _ => None,
            })
        });
        let Some(branch) = branch else { return vec![] };
        self.archive = ArchiveView { branch, ..Default::default() };
        self.screen = Screen::Archive;
        self.list_archive()
    }

    /// Asks for the archive's page as it is now.
    pub(super) fn list_archive(&mut self) -> Vec<Effect> {
        let Some(project) = self.project_id() else { return vec![] };
        self.archive.loading = true;
        let per_page = match self.term_area.1 {
            0 => PAGE,
            rows => u32::from(rows.saturating_sub(3)).clamp(5, PAGE),
        };
        let v = &self.archive;
        vec![Effect::Send(ClientMsg::ListArchive { project, branch: (!v.all).then(|| v.branch.clone()), query: v.query.text(), page: v.page, per_page })]
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn on_archive_page(&mut self, project: &str, branch: Option<String>, query: String, page: u32, pages: u32, total: u32, cards: Vec<ArchivedCard>) {
        if self.project_id().as_deref() != Some(project) {
            return;
        }
        let v = &mut self.archive;
        // An answer to something asked before the search or the page changed.
        if branch != (!v.all).then(|| v.branch.clone()) || query != v.query.text() || (page != v.page && v.page < pages) {
            return;
        }
        (v.page, v.pages, v.total, v.rows, v.loading) = (page, pages, total, cards, false);
        v.cursor = v.cursor.min(v.rows.len().saturating_sub(1));
    }

    pub(super) fn on_key_archive_dialog(&mut self, key: Key) -> Vec<Effect> {
        let Some(dialog) = self.dialog.take() else { return vec![] };
        match dialog {
            Dialog::ArchiveMenu { plan, mut index } => {
                match key.code {
                    KeyCode::Esc | KeyCode::Char('q') => return vec![],
                    KeyCode::Up | KeyCode::Down | KeyCode::Tab | KeyCode::BackTab | KeyCode::Char('j' | 'k') => index = 1 - index,
                    KeyCode::Char('1') => return self.ask_archive_count(plan),
                    KeyCode::Char('2') => return self.start_archive_picking(plan.board),
                    KeyCode::Enter if index == 0 => return self.ask_archive_count(plan),
                    KeyCode::Enter => return self.start_archive_picking(plan.board),
                    _ => {}
                }
                self.dialog = Some(Dialog::ArchiveMenu { plan, index });
            }
            Dialog::ArchiveCount { plan, mut number } => {
                match key.code {
                    KeyCode::Esc => return vec![],
                    KeyCode::Backspace => {
                        number.pop();
                    }
                    // A digit that would ask for more than there are isn't taken.
                    KeyCode::Char(c @ '0'..='9') => {
                        let typed = format!("{number}{c}");
                        match typed.parse::<usize>() {
                            Ok(n) if n >= 1 && n <= plan.ready.len() => number = typed,
                            _ => self.message = Some(format!("Type 1 to {}", plan.ready.len())),
                        }
                    }
                    KeyCode::Enter => match number.parse::<usize>() {
                        Ok(n) if n >= 1 && n <= plan.ready.len() => {
                            let cards = plan.ready[plan.ready.len() - n..].to_vec();
                            self.dialog = Some(Dialog::ArchiveConfirm { name: plan.name, cards });
                            return vec![];
                        }
                        _ => self.message = Some(format!("Type 1 to {}", plan.ready.len())),
                    },
                    _ => {}
                }
                self.dialog = Some(Dialog::ArchiveCount { plan, number });
            }
            Dialog::ArchiveConfirm { name, cards } => match key.code {
                KeyCode::Char('y') | KeyCode::Enter => {
                    self.archiving = None;
                    let Some(project) = self.project_id() else { return vec![] };
                    return vec![Effect::Send(ClientMsg::ArchiveCards { project, cards })];
                }
                // Back to the picks, if they came from picking.
                KeyCode::Char('n') | KeyCode::Char('q') | KeyCode::Esc => {}
                _ => self.dialog = Some(Dialog::ArchiveConfirm { name, cards }),
            },
            other => self.dialog = Some(other),
        }
        vec![]
    }

    fn ask_archive_count(&mut self, plan: Box<ArchivePlan>) -> Vec<Effect> {
        self.dialog = Some(Dialog::ArchiveCount { plan, number: String::new() });
        vec![]
    }

    fn start_archive_picking(&mut self, board: BoardId) -> Vec<Effect> {
        self.archiving = Some(Archiving { board, picked: Vec::new() });
        vec![]
    }

    /// Keys while cards are picked on the board.
    pub(super) fn on_key_archiving(&mut self, key: Key) -> Vec<Effect> {
        let cols = self.columns();
        let Some(mut picking) = self.archiving.take() else { return vec![] };
        let Some(i) = cols.iter().position(|c| c.board_id == picking.board && !c.minimized) else {
            self.message = Some("The column is gone: nothing archived".into());
            return vec![];
        };
        self.col = i;
        let col = &cols[i];
        picking.picked.retain(|c| col.cards.iter().any(|r| &r.id == c));
        let (row, last) = (self.row(i), col.cards.len().saturating_sub(1));
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => return vec![],
            KeyCode::Up | KeyCode::Char('k') => self.set_row(i, row.saturating_sub(1)),
            KeyCode::Down | KeyCode::Char('j') => self.set_row(i, (row + 1).min(last)),
            KeyCode::Home | KeyCode::Char('g') => self.set_row(i, 0),
            KeyCode::End | KeyCode::Char('G') => self.set_row(i, last),
            KeyCode::Enter | KeyCode::Char(' ') => {
                if let Some(card) = self.selected_card() {
                    match picking.picked.iter().position(|c| *c == card) {
                        Some(at) => {
                            picking.picked.remove(at);
                        }
                        None => match self.archive_reason(&card) {
                            Some(why) => self.message = Some(format!("Can't archive it: {why}")),
                            None => picking.picked.push(card),
                        },
                    }
                }
            }
            KeyCode::Char('*') => {
                let all: Vec<CardId> = col.cards.iter().filter(|c| self.archive_reason(&c.id).is_none()).map(|c| c.id.clone()).collect();
                picking.picked = if all.iter().all(|c| picking.has(c)) { Vec::new() } else { all };
            }
            KeyCode::Char('a') => {
                if picking.picked.is_empty() {
                    self.message = Some("Nothing picked: Enter picks the card under the cursor".into());
                } else {
                    // As they stand in the column.
                    let cards = col.cards.iter().filter(|c| picking.has(&c.id)).map(|c| c.id.clone()).collect();
                    self.dialog = Some(Dialog::ArchiveConfirm { name: col.name.clone(), cards });
                }
            }
            _ => {}
        }
        self.archiving = Some(picking);
        vec![]
    }

    /// Keys on the archive screen.
    pub(super) fn on_key_archive(&mut self, key: Key) -> Vec<Effect> {
        let v = &mut self.archive;
        match key.code {
            KeyCode::Up => v.cursor = v.cursor.saturating_sub(1),
            KeyCode::Down => v.cursor = (v.cursor + 1).min(v.rows.len().saturating_sub(1)),
            KeyCode::PageUp | KeyCode::Left if !(v.searching && key.code == KeyCode::Left) => return self.turn_archive_page(-1),
            KeyCode::PageDown | KeyCode::Right if !(v.searching && key.code == KeyCode::Right) => return self.turn_archive_page(1),
            KeyCode::Enter if v.searching => v.searching = false,
            KeyCode::Esc if v.searching || !v.query.text().is_empty() => {
                v.searching = false;
                if !v.query.text().is_empty() {
                    v.query = TextInput::default();
                    (v.page, v.cursor) = (0, 0);
                    return self.list_archive();
                }
            }
            _ if v.searching => {
                let before = v.query.text();
                v.query.on_key(&key);
                if v.query.text() != before {
                    (v.page, v.cursor) = (0, 0);
                    return self.list_archive();
                }
            }
            KeyCode::Esc | KeyCode::Char('q') => self.screen = Screen::Board,
            KeyCode::Char('k') => v.cursor = v.cursor.saturating_sub(1),
            KeyCode::Char('j') => v.cursor = (v.cursor + 1).min(v.rows.len().saturating_sub(1)),
            KeyCode::Char('h') => return self.turn_archive_page(-1),
            KeyCode::Char('l') => return self.turn_archive_page(1),
            KeyCode::Home | KeyCode::Char('g') => v.cursor = 0,
            KeyCode::End | KeyCode::Char('G') => v.cursor = v.rows.len().saturating_sub(1),
            KeyCode::Char('/') => v.searching = true,
            KeyCode::Tab => {
                v.all = !v.all;
                (v.page, v.cursor) = (0, 0);
                return self.list_archive();
            }
            KeyCode::Enter | KeyCode::Char(' ') => {
                if let Some(card) = v.rows.get(v.cursor).map(|c| c.id.clone()) {
                    v.toggle(card);
                }
            }
            KeyCode::Char('*') => v.toggle_page(),
            KeyCode::Char('u') => {
                let mut cards = std::mem::take(&mut v.picked);
                if cards.is_empty() {
                    cards.extend(v.rows.get(v.cursor).map(|c| c.id.clone()));
                }
                let Some(project) = self.project_id().filter(|_| !cards.is_empty()) else { return vec![] };
                return vec![Effect::Send(ClientMsg::UnarchiveCards { project, cards })];
            }
            _ => {}
        }
        vec![]
    }

    fn turn_archive_page(&mut self, delta: i32) -> Vec<Effect> {
        let v = &mut self.archive;
        let to = v.page.saturating_add_signed(delta);
        if to == v.page || to >= v.pages {
            return vec![];
        }
        (v.page, v.cursor) = (to, 0);
        self.list_archive()
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{open_app, sent};
    use super::*;
    use tasktrail_proto::{DaemonMsg, Stage};

    /// Three cards merged into `dev`, on its column top to bottom: c, b, a.
    fn on_dev() -> (App, Vec<CardId>) {
        let (mut app, mut p) = open_app(&["a", "b", "c"]);
        let dev = p.add_destination("dev", Stage::Dev).unwrap();
        for i in 1..=3 {
            let (card, _) = p.move_card(&format!("TT-{i}"), &dev, None, i).unwrap();
            app.on_daemon(DaemonMsg::CardChanged { project: "p".into(), card });
        }
        app.on_daemon(DaemonMsg::BoardsChanged { project: "p".into(), boards: p.boards.clone() });
        app.col = app.columns().iter().position(|c| c.board_id == dev).unwrap();
        (app, vec!["TT-3".into(), "TT-2".into(), "TT-1".into()])
    }

    fn press(app: &mut App, code: KeyCode) -> Vec<Effect> {
        app.on_key(Key::plain(code))
    }

    fn type_keys(app: &mut App, keys: &str) -> Vec<Effect> {
        keys.chars().flat_map(|c| press(app, KeyCode::Char(c))).collect()
    }

    fn archived(effects: &[Effect]) -> Vec<CardId> {
        sent(effects).iter().find_map(|m| if let ClientMsg::ArchiveCards { cards, .. } = m { Some(cards.clone()) } else { None }).unwrap_or_default()
    }

    #[test]
    fn a_number_takes_cards_from_the_bottom() {
        let (mut app, ids) = on_dev();
        app.on_key(Key::ctrl('a'));
        type_keys(&mut app, "1");
        type_keys(&mut app, "9");
        assert!(matches!(&app.dialog, Some(Dialog::ArchiveCount { number, .. }) if number.is_empty()), "more than there are isn't taken");
        type_keys(&mut app, "2");
        press(&mut app, KeyCode::Enter);
        let effects = type_keys(&mut app, "y");
        assert_eq!(archived(&effects), ids[1..]);
        assert!(app.dialog.is_none());
    }

    #[test]
    fn picked_cards_are_archived() {
        let (mut app, ids) = on_dev();
        app.on_key(Key::ctrl('a'));
        type_keys(&mut app, "2");
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Up);
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Enter);
        type_keys(&mut app, "a");
        let effects = press(&mut app, KeyCode::Enter);
        assert_eq!(archived(&effects), [ids[2].clone()], "Enter picks and unpicks");
        assert!(app.archiving.is_none());
    }

    #[test]
    fn only_branch_columns_archive() {
        let (mut app, _) = on_dev();
        app.col = 0;
        assert!(app.on_key(Key::ctrl('a')).is_empty() && app.dialog.is_none());
        assert!(app.on_key(Key::ctrl('o')).is_empty() && app.screen == Screen::Board);
        assert!(app.message.is_some());
    }

    #[test]
    fn the_archive_pages_searches_and_unarchives() {
        let (mut app, _) = on_dev();
        let effects = app.on_key(Key::ctrl('o'));
        assert!(matches!(sent(&effects)[..], [ClientMsg::ListArchive { branch: Some(b), page: 0, .. }] if b == "dev"));
        let card = |id: &str| ArchivedCard { id: id.into(), code: id.into(), title: "t".into(), tags: vec![], branches: vec!["dev".into()], git_branch: None, worktree: false, tracker: None, archived_at: 1 };
        let answer = |page: u32, query: &str, id: &str| DaemonMsg::ArchivePage { project: "p".into(), branch: Some("dev".into()), query: query.into(), page, pages: 2, total: 2, cards: vec![card(id)] };
        app.on_daemon(answer(0, "", "TT-9"));
        press(&mut app, KeyCode::Enter);
        let effects = press(&mut app, KeyCode::Right);
        assert!(matches!(sent(&effects)[..], [ClientMsg::ListArchive { page: 1, .. }]));
        app.on_daemon(answer(1, "", "TT-8"));
        press(&mut app, KeyCode::Enter);
        type_keys(&mut app, "/");
        let effects = type_keys(&mut app, "u");
        assert!(matches!(sent(&effects)[..], [ClientMsg::ListArchive { page: 0, query, .. }] if query == "u"), "typing searches, it doesn't unarchive");
        app.on_daemon(answer(1, "", "TT-8"));
        assert!(app.archive.loading, "an answer to the old search is dropped");
        press(&mut app, KeyCode::Enter);
        let effects = type_keys(&mut app, "u");
        assert!(matches!(sent(&effects)[..], [ClientMsg::UnarchiveCards { cards, .. }] if cards == &["TT-9", "TT-8"]), "picks stay across pages");
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.screen, Screen::Board);
    }
}

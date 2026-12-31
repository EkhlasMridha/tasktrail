//! What a click, a drag or the wheel does. The front end says what was under the pointer;
//! most targets then act as the key that does the same thing, so the mouse and the keys
//! can't drift apart.

use super::{App, Dialog, Effect, Field, Moving, ProjectStatus, Screen};
use crate::keys::{terminal_bytes, Key, KeyCode};
use crate::mouse::{terminal_mouse, Mouse, MouseKind, Target, CELL};
use crate::settings::Tab;
use crate::work::{NewField, WorkTab};

/// A card being dragged on the board.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Drag {
    card: tasktrail_proto::CardId,
    /// Column and row it was picked up from.
    col: usize,
    row: usize,
}

/// Lines the wheel scrolls text by; in lists it moves the selection one row.
const WHEEL_LINES: usize = 3;

impl App {
    pub fn on_mouse(&mut self, m: Mouse) -> Vec<Effect> {
        self.settle();
        let out = self.on_mouse_untracked(m);
        self.view_changed();
        out
    }

    fn on_mouse_untracked(&mut self, m: Mouse) -> Vec<Effect> {
        if self.attached.is_some() {
            return self.on_mouse_attached(m);
        }
        // The task view's text selects like a terminal (29.4).
        if let Some(out) = self.on_text_mouse(&m) {
            return out;
        }
        if let Some(out) = self.on_typed_mouse(&m) {
            return out;
        }
        match m.kind {
            MouseKind::RightDown => self.on_right_press(m.target),
            MouseKind::ScrollUp | MouseKind::ScrollDown => self.on_wheel(m.target, m.kind == MouseKind::ScrollUp),
            MouseKind::Down => self.on_press(m.target, m.double),
            MouseKind::Drag => {
                self.on_drag(m.target);
                vec![]
            }
            MouseKind::Up => self.on_release(m.target),
        }
    }

    fn press(&mut self, code: KeyCode) -> Vec<Effect> {
        self.on_key(Key::plain(code))
    }

    // --- the wheel ---------------------------------------------------------------------

    fn on_wheel(&mut self, target: Target, up: bool) -> Vec<Effect> {
        let arrow = if up { KeyCode::Up } else { KeyCode::Down };
        let on_board = self.dialog.is_none() && self.screen == Screen::Board && matches!(self.project, ProjectStatus::Open(_));
        match target {
            // Over a column: that column's selection moves.
            Target::Card { col, .. } | Target::CardKey { col, .. } | Target::Column(col) if on_board && !self.filtering => {
                if self.moving.is_some() || (self.archiving.is_some() && col != self.col) {
                    return vec![];
                }
                if col != self.col && self.columns().get(col).is_some_and(|c| !c.minimized) {
                    self.col = col;
                    self.focus = self.selected_card();
                }
                self.press(arrow)
            }
            Target::ResolverPane(pane) if self.dialog.is_none() => {
                if let Some(v) = self.resolver.as_mut().filter(|v| v.popup.is_none()) {
                    let lines = WHEEL_LINES as isize;
                    v.r.scroll_by(pane, if up { -lines } else { lines });
                }
                vec![]
            }
            _ => {
                // Text scrolls a few lines a notch; a list moves one row.
                let text = matches!(self.dialog, Some(Dialog::Help { .. })) || (self.dialog.is_none() && self.screen == Screen::Card);
                let times = if text { WHEEL_LINES } else { 1 };
                (0..times).flat_map(|_| self.press(arrow)).collect()
            }
        }
    }

    // --- clicks ------------------------------------------------------------------------

    fn on_press(&mut self, target: Target, double: bool) -> Vec<Effect> {
        if let Target::Key(key) = target {
            return self.on_key(key);
        }
        // A click elsewhere keeps the filter typed so far, as Enter does.
        if self.filtering && target != Target::Message {
            self.filtering = false;
        }
        // Picking cards to archive: a click picks a card of the column; the rest waits.
        if self.archiving.is_some() && self.dialog.is_none() && self.screen == Screen::Board && !matches!(target, Target::Message | Target::Home | Target::Sessions) {
            if let Target::Card { col, row } | Target::CardKey { col, row, .. } = target {
                if col == self.col {
                    self.set_row(col, row);
                    return self.press(KeyCode::Char(' '));
                }
            }
            return vec![];
        }
        match target {
            Target::Key(_) => unreachable!("handled above"),
            Target::Message => self.message = None,
            Target::Home | Target::Sessions => return self.go_to(target == Target::Sessions),
            Target::Outside => {
                if self.dialog.as_ref().is_some_and(closes_on_outside_click) {
                    return self.press(KeyCode::Esc);
                }
                if self.resolver.as_ref().is_some_and(|v| matches!(v.popup, Some(super::ResPopup::Model { .. } | super::ResPopup::ConfirmCommit | super::ResPopup::ConfirmClose))) {
                    return self.press(KeyCode::Esc);
                }
            }
            Target::Dialog => {}
            Target::Column(col) => return self.click_column(col),
            Target::BoardAgent(col) if self.moving.is_none() && self.dialog.is_none() => return self.open_give(None, col),
            Target::BoardAgent(col) => return self.click_column(col),
            Target::Minimize(col) => {
                if self.moving.is_some() {
                    return self.click_column(col);
                }
                self.col = col;
                return self.toggle_minimized();
            }
            Target::CardKey { col, row, key } if self.moving.is_none() => {
                self.col = col;
                self.set_row(col, row);
                return self.on_key(key);
            }
            Target::Card { col, row } | Target::CardKey { col, row, .. } => {
                // Picking cards to move (PLAN-37 37.2): a card of the column they come from
                // is picked or unpicked; any other column is where they go.
                if self.moving.as_ref().is_some_and(|m| m.from.is_some()) && col == self.col {
                    self.set_row(col, row);
                    return self.press(KeyCode::Char(' '));
                }
                if self.moving.is_some() {
                    return self.click_column(col);
                }
                self.col = col;
                self.set_row(col, row);
                if double {
                    self.drag = None;
                    return self.press(KeyCode::Enter);
                }
                self.drag = self.selected_card().map(|card| Drag { card, col, row });
            }
            Target::Row(i) => {
                self.select_row(i);
                if self.dialog.is_none() && self.screen == Screen::Archive {
                    return if double { vec![] } else { self.press(KeyCode::Char(' ')) };
                }
                // A search result: a click ticks it, a double click imports the ticked rows
                // (PLAN-29, 29.2).
                if matches!(&self.dialog, Some(Dialog::Fetch(f)) if f.in_list) {
                    return self.press(if double { KeyCode::Enter } else { KeyCode::Char(' ') });
                }
                // A second click on a delete box only ticks it again; deleting is the button's.
                if double && !matches!(self.dialog, Some(Dialog::Delete(_))) {
                    let activate = if matches!(self.dialog, Some(Dialog::AlsoOpen { .. })) { KeyCode::Char(' ') } else { KeyCode::Enter };
                    return self.press(activate);
                }
            }
            Target::Tab(i) => self.select_tab(i),
            Target::Agent(i) if self.settings.tab == Tab::Links => self.pick_link_agent(i),
            Target::Agent(i) => self.pick_rules_agent(i),
            Target::Field { index, step } if self.dialog.is_none() && self.screen == Screen::Settings => {
                self.settings.row = index.min(self.settings_len().saturating_sub(1));
                self.clamp_settings_row();
                match step {
                    // A file's checkbox: 1 to 4 tick them.
                    s if s >= CELL => return self.press(KeyCode::Char((b'1' + (s - CELL) as u8) as char)),
                    s if s < 0 => return self.press(KeyCode::Left),
                    s if s > 0 => return self.press(KeyCode::Right),
                    _ => return self.press(KeyCode::Char(' ')),
                }
            }
            Target::Field { index, step } => {
                self.select_field(index);
                match step {
                    // One of the environments in the Workspace dialog.
                    s if s >= CELL => {
                        if let Some(Dialog::Work(f)) = &mut self.dialog {
                            f.env = ((s - CELL) as usize).min(f.environments().len().saturating_sub(1));
                        }
                    }
                    s if s < 0 => return self.press(KeyCode::Left),
                    s if s > 0 => return self.press(KeyCode::Right),
                    _ if double && matches!(self.dialog, Some(Dialog::StatusRule(_))) && index == 3 => return self.press(KeyCode::Char(' ')),
                    _ => {}
                }
            }
            Target::ResolverFile(i) => {
                if let Some(v) = self.resolver.as_mut().filter(|v| v.popup.is_none()) {
                    v.r.select_file(i, Some(super::resolver::highlighter()));
                }
            }
            Target::ResolverPane(pane) => {
                if let Some(v) = self.resolver.as_mut().filter(|v| v.popup.is_none()) {
                    v.r.focus = pane;
                }
            }
            Target::Terminal { .. } | Target::Text { .. } | Target::Typed { .. } => {}
        }
        vec![]
    }

    /// The top bar: back to the board, or to the agent sessions.
    fn go_to(&mut self, sessions: bool) -> Vec<Effect> {
        if self.screen == Screen::Resolver && self.dialog.is_none() {
            // The resolver asks before it drops unsaved choices.
            return self.press(KeyCode::Esc);
        }
        self.dialog = None;
        self.moving = None;
        self.archiving = None;
        self.drag = None;
        self.card = None;
        self.screen = if sessions { Screen::Sessions } else { Screen::Board };
        vec![]
    }

    /// A click on a column: picks it, moves the card being moved there, or opens it.
    fn click_column(&mut self, col: usize) -> Vec<Effect> {
        let cols = self.columns();
        let Some(column) = cols.get(col) else { return vec![] };
        if let Some(m) = self.moving.clone() {
            self.moving = Some(Moving { target: col, ..m });
            return self.press(KeyCode::Enter);
        }
        if self.dialog.is_some() || self.screen != Screen::Board {
            return vec![];
        }
        self.col = col;
        if column.minimized {
            return self.toggle_minimized();
        }
        self.focus = self.selected_card();
        vec![]
    }

    // --- dragging a card ---------------------------------------------------------------

    fn on_drag(&mut self, target: Target) {
        let Some(drag) = &self.drag else { return };
        let col = match target {
            Target::Card { col, .. } | Target::Column(col) | Target::Minimize(col) => col,
            _ => return,
        };
        // Over another column it shows "move here", as moving with m does.
        self.moving = (col != drag.col).then(|| Moving::one(drag.card.clone(), col));
    }

    fn on_release(&mut self, target: Target) -> Vec<Effect> {
        let Some(drag) = self.drag.take() else { return vec![] };
        let dropped_elsewhere = self.moving.take().is_some();
        match target {
            Target::Card { col, .. } | Target::Column(col) | Target::Minimize(col) if dropped_elsewhere && col != drag.col => {
                self.moving = Some(Moving::one(drag.card, col));
                self.press(KeyCode::Enter)
            }
            // Dropped on another card of its own column: it takes that card's place.
            Target::Card { col, row } if col == drag.col && row != drag.row => self.reorder_to(drag.card, col, row),
            _ => vec![],
        }
    }

    /// Moves `card` to where the card at `row` of column `col` is.
    fn reorder_to(&mut self, card: tasktrail_proto::CardId, col: usize, row: usize) -> Vec<Effect> {
        let cols = self.columns();
        let Some(column) = cols.get(col) else { return vec![] };
        let Some(other) = column.cards.get(row) else { return vec![] };
        let Some(board) = self.model().and_then(|m| m.boards.iter().find(|b| b.id == column.board_id)) else { return vec![] };
        let Some(index) = board.card_ids.iter().position(|c| *c == other.id) else { return vec![] };
        if !board.card_ids.contains(&card) {
            return vec![];
        }
        self.focus = Some(card.clone());
        self.move_to(card, column.board_id.clone(), Some(index as u32))
    }

    // --- picking rows, tabs and fields -------------------------------------------------

    /// Selects row `i` of the list on screen.
    fn select_row(&mut self, i: usize) {
        if let Some(v) = self.resolver.as_mut().filter(|_| self.screen == Screen::Resolver) {
            if let Some(super::ResPopup::Model { index }) = &mut v.popup {
                *index = i;
                return;
            }
        }
        if let Some(Dialog::CardAgents { card, .. }) = &self.dialog {
            let last = self.card_agents(card).len().saturating_sub(1);
            if let Some(Dialog::CardAgents { index, .. }) = &mut self.dialog {
                *index = i.min(last);
            }
            return;
        }
        if let Some(Dialog::Worktree { key, .. }) = &self.dialog {
            let rows = self.worktree_members(key);
            if let (Some(row), Some(Dialog::Worktree { card, index, .. })) = (rows.get(i), &mut self.dialog) {
                (*card, *index) = (row.id.clone(), i);
            }
            return;
        }
        if let Some(Dialog::Parts { card, .. }) = &self.dialog {
            let last = self.part_rows(card).len().saturating_sub(1);
            if let Some(Dialog::Parts { index, .. }) = &mut self.dialog {
                *index = i.min(last);
            }
            return;
        }
        let rows: Vec<String> = match &self.dialog {
            Some(Dialog::Give(f)) => self.give_choices(&f.board).into_iter().map(|c| c.name).collect(),
            _ => vec![],
        };
        match &mut self.dialog {
            Some(Dialog::ArchiveMenu { index, .. } | Dialog::NewAgentType { index }) => *index = i.min(1),
            Some(Dialog::AlsoOpen { index, .. }) => *index = i,
            Some(Dialog::Give(f)) => {
                f.field = super::give::GiveField::Agent;
                f.picked = Some(rows.get(i).cloned().unwrap_or_else(|| super::give::NEW_AGENT.into()));
            }
            Some(Dialog::Changes(f)) if f.edit.is_none() => {
                // A click on the selected one ticks it.
                if f.index == i {
                    if let Some(id) = f.selected().map(|c| c.id) {
                        if !f.off.remove(&id) {
                            f.off.insert(id);
                        }
                    }
                }
                (f.index, f.scroll) = (i, 0);
            }
            Some(Dialog::SettingsSearch { index, .. }) => *index = i,
            Some(Dialog::SettingEdit(e)) => {
                if let super::settings_edit::Editor::Choice { options, cursor } = &mut e.editor {
                    *cursor = i.min(options.len() - 1);
                }
            }
            Some(Dialog::Switch(f)) => f.index = i.min(f.options.len().saturating_sub(1)),
            // Clicking a row ticks it (PLAN-32 32.3.2).
            Some(Dialog::Delete(d)) => d.toggle(i),
            Some(Dialog::MergeChoice { index, needs, .. }) => *index = i.min(if needs.is_empty() { 1 } else { 2 }),
            Some(Dialog::AddColumn(f)) => f.selected = i,
            Some(Dialog::Projects { list, index }) => *index = i.min(list.as_ref().map_or(0, Vec::len).saturating_sub(1)),
            Some(Dialog::Work(f)) if f.tab == WorkTab::New => {
                f.source = i.min(f.source_matches().len().saturating_sub(1));
                f.go_to(NewField::Source);
            }
            Some(Dialog::Work(f)) => {
                f.on_tabs = false;
                match f.tab {
                    WorkTab::Share => f.share = i.min(f.share_rows().saturating_sub(1)),
                    _ => f.selected = i,
                }
            }
            Some(Dialog::Fetch(f)) => {
                if f.hits.as_ref().is_some_and(|h| i < h.len()) {
                    f.selected = i;
                    f.in_list = true;
                }
            }
            Some(_) => {}
            None => match self.screen {
                Screen::Settings => {
                    self.settings.row = i.min(self.settings_len().saturating_sub(1));
                    self.clamp_settings_row();
                }
                Screen::Sessions => self.selected = i.min(self.project_sessions().len().saturating_sub(1)),
                Screen::Archive => self.archive.cursor = i.min(self.archive.rows.len().saturating_sub(1)),
                Screen::Jobs => self.jobs_screen.selected = i.min(self.visible_jobs().len().saturating_sub(1)),
                _ => {}
            },
        }
    }

    fn select_tab(&mut self, i: usize) {
        match &mut self.dialog {
            Some(Dialog::AddColumn(f)) => {
                let kind = if i == 0 { crate::columns::ColumnType::Branch } else { crate::columns::ColumnType::Regular };
                if f.kind != kind {
                    f.on_key(&Key::plain(KeyCode::Tab));
                }
            }
            Some(Dialog::Work(f)) => {
                if let Some(&tab) = f.tabs().get(i) {
                    f.pick_tab(tab);
                }
            }
            Some(_) => {}
            None if self.screen == Screen::Settings => {
                let tabs: Vec<Tab> = Tab::ALL.into_iter().filter(|t| !matches!(t, Tab::Project | Tab::Events) || self.model().is_some()).collect();
                if let Some(tab) = tabs.get(i).filter(|t| **t != self.settings.tab) {
                    self.go_to_tab(*tab);
                }
            }
            None => {}
        }
    }

    pub(super) fn select_field(&mut self, i: usize) {
        match &mut self.dialog {
            Some(Dialog::Task(f)) => f.focus = match i {
                0 => Field::Title,
                2 if f.editing.is_none() => Field::Number,
                _ => Field::Story,
            },
            Some(Dialog::Work(f)) => {
                f.go_to(f.fields()[i.min(f.fields().len() - 1)]);
            }
            Some(Dialog::StatusRule(f)) => f.field = i.min(3),
            Some(Dialog::MoveEvent(f)) => f.field = i.min(f.fields() - 1),
            Some(Dialog::MakeTask(f)) => f.field = i.min(1),
            Some(Dialog::LogWork(f)) => f.field = i.min(1),
            Some(Dialog::Fetch(f)) => {
                // 0 is the search text, 1 the project row.
                f.in_list = false;
                f.on_project = i == 1;
            }
            Some(Dialog::Agent(f)) => match f.editor.as_mut() {
                Some(e) => e.field = i.min(super::agents::EDIT_TEXT),
                None => f.field = i.min(super::agents::PANEL_TEMPLATE),
            },
            _ => {}
        }
    }

    // --- the live agent window ---------------------------------------------------------

    fn on_mouse_attached(&mut self, m: Mouse) -> Vec<Effect> {
        let Some(session) = self.attached.clone() else { return vec![] };
        match m.target {
            Target::Text { .. } => self.on_mouse_log(m),
            Target::Terminal { col, row } => {
                let modes = self.term.cursor.modes;
                let data = match terminal_mouse(m.kind, col, row, modes) {
                    Some(data) => data,
                    // A full-screen program that takes no mouse reports gets arrow keys for
                    // the wheel, as xterm sends them.
                    None if modes.alt_screen && matches!(m.kind, MouseKind::ScrollUp | MouseKind::ScrollDown) => {
                        let arrow = Key::plain(if m.kind == MouseKind::ScrollUp { KeyCode::Up } else { KeyCode::Down });
                        terminal_bytes(&arrow, false).unwrap_or_default().repeat(WHEEL_LINES)
                    }
                    None => return vec![],
                };
                vec![Effect::Send(tasktrail_proto::ClientMsg::TermInput { session, data })]
            }
            Target::Key(key) if m.kind == MouseKind::Down => self.on_key(key),
            Target::Home | Target::Sessions if m.kind == MouseKind::Down => {
                let mut out = self.close_session();
                out.extend(self.go_to(m.target == Target::Sessions));
                out
            }
            _ => vec![],
        }
    }
}

/// Dialogs a click outside closes; ones with typed text stay, so nothing typed is lost.
fn closes_on_outside_click(d: &Dialog) -> bool {
    if let Dialog::Changes(f) = d {
        return f.edit.is_none() && f.comment.is_none();
    }
    !matches!(d, Dialog::Task(_) | Dialog::Input { .. } | Dialog::SettingEdit(_) | Dialog::RenameProject { .. } | Dialog::Fetch(_) | Dialog::Give(_) | Dialog::AddColumn(_) | Dialog::Work(_) | Dialog::Agent(_) | Dialog::LogWork(_) | Dialog::ModelPick(_) | Dialog::ArchiveCount { .. })
}

#[cfg(test)]
mod tests {
    use super::super::tests::open_app;
    use super::*;
    use crate::mouse::Mouse;
    use tasktrail_proto::{ClientMsg, DaemonMsg};

    fn sent(effects: &[Effect]) -> Vec<&ClientMsg> {
        effects.iter().filter_map(|e| if let Effect::Send(m) = e { Some(m) } else { None }).collect()
    }

    #[test]
    fn clicks_select_and_double_clicks_open() {
        let (mut app, _) = open_app(&["a", "b"]);
        app.on_mouse(Mouse::click(Target::Card { col: 0, row: 1 }));
        assert_eq!(app.row(0), 1);
        let effects = app.on_mouse(Mouse::double_click(Target::Card { col: 0, row: 1 }));
        assert!(matches!(sent(&effects)[..], [ClientMsg::GetCard { .. }]));
        assert_eq!(app.screen, Screen::Card);
        app.on_mouse(Mouse::click(Target::Home));
        assert_eq!(app.screen, Screen::Board);
        app.on_mouse(Mouse::click(Target::Column(1)));
        assert_eq!(app.col, 1);
    }

    #[test]
    fn dragging_a_card_moves_it() {
        let (mut app, mut p) = open_app(&["a", "b"]);
        p.add_regular("QA").unwrap();
        app.on_daemon(DaemonMsg::BoardsChanged { project: "p".into(), boards: p.boards.clone() });
        let review = app.columns().iter().position(|c| c.name == "QA").unwrap();
        app.on_mouse(Mouse::click(Target::Card { col: 0, row: 0 }));
        let card = app.selected_card().unwrap();
        app.on_mouse(Mouse::new(MouseKind::Drag, Target::Column(review)));
        assert_eq!(app.moving.as_ref().map(|m| m.target), Some(review), "shows where it goes");
        let effects = app.on_mouse(Mouse::new(MouseKind::Up, Target::Column(review)));
        assert!(matches!(sent(&effects)[..], [ClientMsg::MoveCard { card: c, board, .. }] if *c == card && board == "col:qa"), "{effects:?}");
        assert!(app.moving.is_none());

        // Dropped on a card of its own column: it takes that card's place.
        app.on_mouse(Mouse::click(Target::Card { col: 0, row: 1 }));
        let effects = app.on_mouse(Mouse::new(MouseKind::Up, Target::Card { col: 0, row: 0 }));
        assert!(matches!(sent(&effects)[..], [ClientMsg::MoveCard { index: Some(0), .. }]), "{effects:?}");
        // A plain click moves nothing.
        app.on_mouse(Mouse::click(Target::Card { col: 0, row: 1 }));
        assert!(app.on_mouse(Mouse::new(MouseKind::Up, Target::Card { col: 0, row: 1 })).is_empty());
    }

    #[test]
    fn chips_press_keys_and_outside_clicks_close_dialogs() {
        let (mut app, _) = open_app(&["a"]);
        app.on_mouse(Mouse::click(Target::Key(Key::plain(KeyCode::Char('?')))));
        assert!(matches!(app.dialog, Some(Dialog::Help { .. })));
        app.on_mouse(Mouse::new(MouseKind::ScrollDown, Target::Dialog));
        assert!(matches!(app.dialog, Some(Dialog::Help { scroll: 3 })), "{:?}", app.dialog);
        app.on_mouse(Mouse::click(Target::Outside));
        assert!(app.dialog.is_none());

        // A dialog with typed text stays.
        app.on_key(Key::plain(KeyCode::Char('n')));
        app.on_mouse(Mouse::click(Target::Outside));
        assert!(matches!(app.dialog, Some(Dialog::Task(_))));
        app.on_mouse(Mouse::click(Target::Field { index: 1, step: 0 }));
        assert!(matches!(&app.dialog, Some(Dialog::Task(f)) if f.focus == Field::Story));
    }

    #[test]
    fn lists_and_tabs_follow_the_pointer() {
        let (mut app, _) = open_app(&[]);
        app.on_key(Key::plain(KeyCode::Char('s')));
        app.on_mouse(Mouse::click(Target::Tab(1)));
        assert_eq!(app.settings.tab, Tab::Global);
        app.on_mouse(Mouse::click(Target::Row(2)));
        assert_eq!(app.settings.row, 2);
        app.on_mouse(Mouse::new(MouseKind::ScrollDown, Target::Row(2)));
        assert_eq!(app.settings.row, 3, "the wheel moves the selection");
    }

    #[test]
    fn the_agent_window_gets_mouse_reports_when_it_asks() {
        use tasktrail_proto::{Cursor, MouseMode, TermModes};
        let (mut app, _) = open_app(&[]);
        app.attached = Some("s1".into());
        let at = Target::Terminal { col: 2, row: 1 };
        assert!(app.on_mouse(Mouse::click(at)).is_empty(), "no mouse mode: nothing sent");
        app.term.cursor = Cursor { modes: TermModes { mouse: MouseMode::PressRelease, sgr_mouse: true, alt_screen: false }, ..Cursor::default() };
        let effects = app.on_mouse(Mouse::click(at));
        assert!(matches!(sent(&effects)[..], [ClientMsg::TermInput { data, .. }] if data == "\x1b[<0;3;2M"));
        app.term.cursor.modes = TermModes { mouse: MouseMode::Off, sgr_mouse: false, alt_screen: true };
        let effects = app.on_mouse(Mouse::new(MouseKind::ScrollUp, at));
        assert!(matches!(sent(&effects)[..], [ClientMsg::TermInput { data, .. }] if data == "\x1b[A\x1b[A\x1b[A"));
    }
}

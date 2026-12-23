//! The dev server's window: read-only, with a terminal's scrolling and text selection.
//!
//! While you watch the newest output, the window is the live screen. Scrolling up or
//! pressing the mouse button holds a copy of it still ([`LogView`]), so nothing moves under
//! the pointer, and asks the daemon for the rows above it. Scrolling back to the end with
//! nothing selected is live again.

use tasktrail_proto::{ClientMsg, Line, SessionId};

use super::{App, Effect};
use crate::keys::{Key, KeyCode};
use crate::mouse::{Mouse, MouseKind, Target};
use crate::select::{self, Part, Pos, TextRow, TextSelect, Unit};
use crate::term::TermView;
use crate::width;

/// Rows the wheel moves.
const WHEEL: isize = 3;

/// The output held still while the user reads or selects it.
#[derive(Debug, Clone, Default)]
pub struct LogView {
    pub lines: Vec<Line>,
    /// `lines` as text, for the selection.
    pub rows: Vec<TextRow>,
    /// The first row shown.
    pub top: usize,
    pub select: Option<TextSelect>,
    /// Output came since the copy was made.
    pub newer: bool,
    /// The mouse button is down.
    drag: bool,
    /// The rows above the screen haven't come yet; how far up into them to go when they do.
    above: Option<usize>,
    /// Ctrl+A came before they did.
    all: bool,
}

impl LogView {
    fn hold(term: &TermView, height: usize) -> LogView {
        let lines = term.lines.clone();
        LogView {
            rows: text_rows(&lines, &[], term.cols),
            top: lines.len().saturating_sub(height),
            lines,
            above: Some(0),
            ..LogView::default()
        }
    }

    /// The last value `top` can have.
    fn max_top(&self, height: usize) -> usize {
        self.lines.len().saturating_sub(height)
    }

    /// How many rows are below the ones shown.
    pub fn below(&self, height: usize) -> usize {
        self.max_top(height).saturating_sub(self.top)
    }

    fn scroll(&mut self, by: isize, height: usize) {
        let n = by.unsigned_abs();
        if by < 0 {
            let rest = n.saturating_sub(self.top);
            self.top = self.top.saturating_sub(n);
            self.above = self.above.map(|a| a.saturating_add(rest));
        } else {
            let waiting = self.above.unwrap_or(0);
            self.above = self.above.map(|a| a.saturating_sub(n));
            self.top = (self.top + n.saturating_sub(waiting)).min(self.max_top(height));
        }
    }

    /// Nothing holds it: it shows the newest rows, with nothing selected.
    fn at_rest(&self, height: usize) -> bool {
        self.select.is_none() && !self.drag && self.above.unwrap_or(0) == 0 && self.top >= self.max_top(height)
    }

    fn pos(&self, row: usize, cell: usize) -> Pos {
        let row = row.min(self.rows.len().saturating_sub(1));
        let col = select::col_at_cell(&self.rows, row, cell).min(select::last_col(&self.rows, row));
        select::snap(&self.rows, Pos::new(row, col))
    }

    fn select_all(&mut self) {
        let Some(last) = self.rows.iter().rposition(|r| !r.text.trim().is_empty()) else { return };
        self.select = Some(TextSelect { anchor: Pos::new(0, 0), head: Pos::new(last, select::last_col(&self.rows, last)), extend: true, ..TextSelect::default() });
    }

    /// The whole output came: what is shown and selected stays where it is.
    fn put_history(&mut self, lines: Vec<Line>, soft: &[u32], cols: u16) {
        let Some(above) = self.above else { return };
        let offset = match offset_of(&self.lines, &lines) {
            Some(offset) => offset,
            // The screen isn't in it any more. A selection keeps the rows it was made on.
            None if self.select.is_some() => {
                self.above = None;
                return;
            }
            None => lines.len().saturating_sub(self.lines.len()),
        };
        self.above = None;
        self.top = (self.top + offset).saturating_sub(above);
        if let Some(s) = &mut self.select {
            s.anchor.row += offset;
            s.head.row += offset;
        }
        self.rows = text_rows(&lines, soft, cols);
        self.lines = lines;
        if std::mem::take(&mut self.all) {
            self.select_all();
        }
    }
}

/// Where the held `screen` is in `all`, looking from the end. Its last written row isn't
/// compared: the program may have gone on writing there.
fn offset_of(screen: &[Line], all: &[Line]) -> Option<usize> {
    let written = screen.iter().rposition(|l| !l.is_empty()).unwrap_or(0);
    let last = all.len().checked_sub(screen.len())?;
    (0..=last).rev().find(|&at| all[at..at + written] == screen[..written])
}

/// The lines as text. `soft`: the rows that go on from the one above; the row before one is
/// padded to the width, as the spaces it ended with aren't sent.
fn text_rows(lines: &[Line], soft: &[u32], cols: u16) -> Vec<TextRow> {
    let mut rows: Vec<TextRow> = lines
        .iter()
        .map(|l| TextRow { text: l.iter().map(|s| s.text.as_str()).collect::<String>().trim_end().to_string(), soft: false, part: Part::Other })
        .collect();
    for i in soft.iter().map(|i| *i as usize).filter(|i| (1..lines.len()).contains(i)) {
        rows[i].soft = true;
        rows[i - 1].text = width::pad(&rows[i - 1].text, cols as usize);
    }
    rows
}

impl App {
    /// The open window only shows output: the dev server's.
    pub fn read_only(&self) -> bool {
        self.attached_info().is_some_and(tasktrail_proto::is_dev_session)
    }

    fn log_height(&self) -> usize {
        self.term_area.1.max(1) as usize
    }

    /// Holds the output still; asks for the rows above it the first time.
    fn hold_log(&mut self) -> Vec<Effect> {
        let Some(session) = self.attached.clone().filter(|_| self.log_view.is_none()) else { return vec![] };
        self.log_view = Some(LogView::hold(&self.term, self.log_height()));
        vec![Effect::Send(ClientMsg::GetTermHistory { session })]
    }

    /// Goes back to the live output once nothing holds the copy.
    fn settle_log(&mut self) {
        let height = self.log_height();
        if self.log_view.as_ref().is_some_and(|v| v.at_rest(height)) {
            self.log_view = None;
        }
    }

    pub(super) fn fit_log(&mut self) {
        let height = self.log_height();
        if let Some(v) = &mut self.log_view {
            v.top = v.top.min(v.max_top(height));
        }
    }

    fn scroll_log(&mut self, by: isize) -> Vec<Effect> {
        if by > 0 && self.log_view.is_none() {
            return vec![];
        }
        let out = self.hold_log();
        let height = self.log_height();
        if let Some(v) = &mut self.log_view {
            v.scroll(by, height);
        }
        self.settle_log();
        out
    }

    pub(super) fn on_term_history(&mut self, session: &SessionId, lines: Vec<Line>, soft: &[u32]) -> bool {
        if self.attached.as_ref() != Some(session) || self.log_view.is_none() {
            return false;
        }
        let cols = self.term.cols;
        if let Some(v) = &mut self.log_view {
            v.put_history(lines, soft, cols);
        }
        self.fit_log();
        self.settle_log();
        true
    }

    /// Copies the selection; `keep` leaves it selected.
    fn copy_log(&mut self, keep: bool) -> Vec<Effect> {
        let Some(v) = &mut self.log_view else { return vec![] };
        let Some(sel) = v.select.filter(TextSelect::is_range) else { return vec![] };
        let text = sel.plain_text(&v.rows);
        if !keep {
            v.select = None;
            self.settle_log();
        }
        self.copy_text(text)
    }

    pub(super) fn on_key_log(&mut self, key: Key) -> Vec<Effect> {
        self.message = None;
        let page = self.log_height().saturating_sub(1).max(1) as isize;
        let selected = self.log_view.as_ref().is_some_and(|v| v.select.is_some());
        if key.mods.ctrl {
            return match key.code {
                KeyCode::Char('c' | 'C') if selected => self.copy_log(false),
                KeyCode::Char('a' | 'A') => {
                    let out = self.hold_log();
                    if let Some(v) = &mut self.log_view {
                        v.all = v.above.is_some();
                        v.select_all();
                    }
                    self.settle_log();
                    out
                }
                _ => self.say_read_only(),
            };
        }
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.scroll_log(-1),
            KeyCode::Down | KeyCode::Char('j') => self.scroll_log(1),
            KeyCode::PageUp => self.scroll_log(-page),
            KeyCode::PageDown | KeyCode::Char(' ') => self.scroll_log(page),
            KeyCode::Home | KeyCode::Char('g') => self.scroll_log(isize::MIN),
            KeyCode::End | KeyCode::Char('G') => {
                self.log_view = None;
                vec![]
            }
            KeyCode::Char('y') | KeyCode::Enter if selected => self.copy_log(false),
            // One step back at a time: the selection, the scrolling, the window.
            KeyCode::Esc => {
                match &mut self.log_view {
                    Some(v) if v.select.is_some() => {
                        v.select = None;
                        v.all = false;
                        self.settle_log();
                    }
                    Some(_) => self.log_view = None,
                    None => return self.close_session(),
                }
                vec![]
            }
            _ => self.say_read_only(),
        }
    }

    pub(super) fn say_read_only(&mut self) -> Vec<Effect> {
        self.message = Some("This window only shows the output: Esc goes back, and x there stops the dev server".into());
        vec![]
    }

    pub(super) fn on_mouse_log(&mut self, m: Mouse) -> Vec<Effect> {
        let height = self.log_height();
        match (m.kind, m.target) {
            (MouseKind::ScrollUp, Target::Text { .. }) => self.scroll_log(-WHEEL),
            (MouseKind::ScrollDown, Target::Text { .. }) => self.scroll_log(WHEEL),
            (MouseKind::Down, Target::Text { row, col }) => {
                let out = self.hold_log();
                if let Some(v) = &mut self.log_view {
                    let unit = match (m.triple, m.double) {
                        (true, _) => Unit::Line,
                        (_, true) => Unit::Word,
                        _ => Unit::Char,
                    };
                    v.select = Some(TextSelect::at(v.pos(v.top + row.max(0) as usize, col as usize), unit));
                    v.all = false;
                    v.drag = true;
                }
                out
            }
            (MouseKind::Drag, Target::Text { row, col }) => {
                let Some(v) = self.log_view.as_mut().filter(|v| v.drag) else { return vec![] };
                // Past the top or the bottom edge: scroll a row and keep selecting.
                if row < 0 {
                    v.scroll(-1, height);
                } else if row as usize >= height {
                    v.scroll(1, height);
                }
                let shown = (row.max(0) as usize).min(height - 1);
                let head = v.pos(v.top + shown, col as usize);
                if let Some(s) = &mut v.select {
                    // Letting go on the cell it began on is still a click.
                    s.extend |= head != s.anchor;
                    s.head = head;
                }
                vec![]
            }
            (MouseKind::Up, _) => {
                let Some(v) = self.log_view.as_mut().filter(|v| v.drag) else { return vec![] };
                v.drag = false;
                if !v.select.is_some_and(|s| s.is_range()) {
                    v.select = None;
                    self.settle_log();
                    return vec![];
                }
                if self.config.as_ref().is_some_and(|c| c.settings.copy_on_select) {
                    return self.copy_log(true);
                }
                vec![]
            }
            (MouseKind::RightDown, _) => self.copy_log(false),
            _ => vec![],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{open_app, sent};
    use super::*;
    use tasktrail_proto::{AgentStatus, Cursor, DaemonMsg, RowUpdate, SessionInfo, Span};

    const ROWS: usize = 4;

    fn line(text: &str) -> Line {
        if text.is_empty() {
            return vec![];
        }
        vec![Span { text: text.into(), ..Span::default() }]
    }

    fn lines(from: usize, to: usize) -> Vec<Line> {
        (from..to).map(|i| line(&format!("line {i}"))).collect()
    }

    /// A dev server's window of 4 rows showing lines 16 to 19 of 20.
    fn app() -> App {
        let (mut app, p) = open_app(&["a"]);
        let card = p.cards.keys().next().unwrap().clone();
        app.set_term_area(20, ROWS as u16);
        app.on_daemon(DaemonMsg::SessionChanged {
            info: SessionInfo {
                id: "d".into(),
                title: format!("{}{card}", tasktrail_proto::DEV_TITLE),
                status: AgentStatus::Working,
                last_event: None,
                agent_session_id: None,
                provider: None,
                card: Some(card),
                role: None,
                project: Some("p".into()),
            },
        });
        app.open_session("d".into());
        app.on_daemon(DaemonMsg::TermGrid { session: "d".into(), cols: 20, rows: ROWS as u16, lines: lines(16, 20), cursor: Cursor::default() });
        app
    }

    fn history(app: &mut App, lines: Vec<Line>, soft: Vec<u32>) {
        app.on_daemon(DaemonMsg::TermHistory { session: "d".into(), lines, soft });
    }

    fn at(row: i16, col: u16) -> Target {
        Target::Text { row, col }
    }

    fn mouse(app: &mut App, kind: MouseKind, row: i16, col: u16) -> Vec<Effect> {
        app.on_mouse(Mouse::new(kind, at(row, col)))
    }

    fn copied(effects: &[Effect]) -> &str {
        match effects {
            [Effect::Copy(t)] => t,
            other => panic!("nothing copied: {other:?}"),
        }
    }

    fn press(app: &mut App, code: KeyCode) -> Vec<Effect> {
        app.on_key(Key::plain(code))
    }

    #[test]
    fn nothing_typed_pasted_or_clicked_reaches_the_dev_server() {
        let mut app = app();
        let mut all = Vec::new();
        for c in ['r', 'q', 'x', 'y'] {
            all.extend(press(&mut app, KeyCode::Char(c)));
        }
        all.extend(app.on_key(Key::ctrl('c')));
        all.extend(app.on_paste("rm".into()));
        all.extend(mouse(&mut app, MouseKind::Down, 0, 0));
        all.extend(mouse(&mut app, MouseKind::Up, 0, 0));
        assert!(!sent(&all).iter().any(|m| matches!(m, ClientMsg::TermInput { .. })), "{all:?}");
        assert!(app.attached.is_some() && app.log_view.is_none(), "a click alone holds nothing");
        press(&mut app, KeyCode::Esc);
        assert!(app.attached.is_none());
    }

    #[test]
    fn the_wheel_scrolls_up_through_the_history_and_back_to_live() {
        let mut app = app();
        assert!(mouse(&mut app, MouseKind::ScrollDown, 0, 0).is_empty() && app.log_view.is_none());
        let effects = mouse(&mut app, MouseKind::ScrollUp, 0, 0);
        assert!(matches!(sent(&effects)[..], [ClientMsg::GetTermHistory { .. }]), "{effects:?}");
        // A second notch before the answer isn't lost, and doesn't ask again.
        assert!(mouse(&mut app, MouseKind::ScrollUp, 0, 0).is_empty());
        history(&mut app, lines(0, 20), vec![]);
        assert_eq!(app.log_view.as_ref().unwrap().top, 10);
        // Output that comes meanwhile moves nothing, and draws once.
        let row = || DaemonMsg::TermRows { session: "d".into(), rows: vec![RowUpdate { row: 3, line: line("new") }], cursor: Cursor::default() };
        assert!(app.on_daemon(row()).1);
        assert!(!app.on_daemon(row()).1);
        let v = app.log_view.as_ref().unwrap();
        assert!(v.top == 10 && v.newer && v.below(ROWS) == 6);
        for _ in 0..2 {
            mouse(&mut app, MouseKind::ScrollDown, 0, 0);
        }
        assert!(app.log_view.is_none(), "live again at the end");
        assert!(app.term.text().contains("new"));
        press(&mut app, KeyCode::Home);
        history(&mut app, lines(0, 20), vec![]);
        assert_eq!(app.log_view.as_ref().unwrap().top, 0);
        press(&mut app, KeyCode::End);
        assert!(app.log_view.is_none());
    }

    #[test]
    fn a_drag_selects_the_same_text_when_the_history_comes() {
        let mut app = app();
        mouse(&mut app, MouseKind::Down, 1, 0);
        mouse(&mut app, MouseKind::Drag, 2, 6);
        // Two more lines were written meanwhile.
        history(&mut app, lines(0, 22), vec![]);
        mouse(&mut app, MouseKind::Up, 2, 6);
        let v = app.log_view.as_ref().unwrap();
        assert_eq!(v.top, 16, "what is shown stays");
        assert_eq!(copied(&app.on_key(Key::ctrl('c'))), "line 17\nline 18");
        // Past the top edge it scrolls and goes on selecting.
        mouse(&mut app, MouseKind::Down, 0, 0);
        mouse(&mut app, MouseKind::Drag, -1, 0);
        mouse(&mut app, MouseKind::Drag, -1, 0);
        mouse(&mut app, MouseKind::Up, -1, 0);
        assert_eq!(copied(&mouse(&mut app, MouseKind::RightDown, 0, 0)), "line 14\nline 15\nl");
    }

    #[test]
    fn copies_exactly_what_was_printed_and_joins_wrapped_rows() {
        let mut app = app();
        press(&mut app, KeyCode::Up);
        // A wrapped row that ended in a space, an indent, and a table: all as printed.
        let printed = ["GET /a/long/path in", "20ms", "  at x.ts", "a │ b", "", "", ""];
        history(&mut app, printed.iter().map(|t| line(t)).collect(), vec![1]);
        app.on_key(Key::ctrl('a'));
        assert_eq!(copied(&press(&mut app, KeyCode::Char('y'))), "GET /a/long/path in 20ms\n  at x.ts\na │ b");
        // A double click takes the word.
        press(&mut app, KeyCode::Home);
        app.on_mouse(Mouse::double_click(at(0, 6)));
        mouse(&mut app, MouseKind::Up, 0, 6);
        assert_eq!(copied(&press(&mut app, KeyCode::Enter)), "/a/long/path");
    }

    #[test]
    fn select_all_takes_the_history_too_and_esc_steps_back() {
        let mut app = app();
        app.on_key(Key::ctrl('a'));
        history(&mut app, lines(0, 20), vec![]);
        let all = app.log_view.as_ref().unwrap();
        assert!(all.select.unwrap().plain_text(&all.rows).starts_with("line 0\n"));
        press(&mut app, KeyCode::Up);
        press(&mut app, KeyCode::Esc);
        assert!(app.log_view.as_ref().is_some_and(|v| v.select.is_none()), "the selection first");
        press(&mut app, KeyCode::Esc);
        assert!(app.log_view.is_none() && app.attached.is_some(), "then the scrolling");
        press(&mut app, KeyCode::Esc);
        assert!(app.attached.is_none(), "then the window");
    }
}

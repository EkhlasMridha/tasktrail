//! The task view's text selection (PLAN-29, 29.4): the mouse as in Windows Terminal, and
//! `s` for the keys. The front end draws it; the rows come from its last drawing.

use super::{App, Effect, Screen};
use crate::keys::{Key, KeyCode};
use crate::mouse::{Mouse, MouseKind, Target};
use crate::select::{self, Part, Pos, TextSelect, Unit};

impl App {
    /// The text area's height as last drawn (at least one row).
    fn text_height_rows(&self) -> usize {
        self.text_height.get().max(1) as usize
    }

    fn text_scroll(&self) -> usize {
        self.card.as_ref().map(|v| v.scroll as usize).unwrap_or(0)
    }

    /// Keeps `row` on screen, scrolling the task view.
    fn scroll_to_row(&mut self, row: usize) {
        let height = self.text_height_rows();
        if let Some(v) = &mut self.card {
            let top = v.scroll as usize;
            if row < top {
                v.scroll = row as u16;
            } else if row >= top + height {
                v.scroll = (row + 1 - height) as u16;
            }
        }
    }

    /// A position on a drawn row, kept inside the text.
    fn clamp_pos(&self, row: usize, col: usize) -> Pos {
        let rows = self.text_rows.borrow();
        let row = row.min(rows.len().saturating_sub(1));
        select::snap(&rows, Pos::new(row, col.min(select::last_col(&rows, row))))
    }

    /// The text position under `cell` of shown row `row` (counted from the top of the text).
    fn pos_at_cell(&self, row: usize, cell: usize) -> Pos {
        let col = {
            let rows = self.text_rows.borrow();
            select::col_at_cell(&rows, row.min(rows.len().saturating_sub(1)), cell)
        };
        self.clamp_pos(row, col)
    }

    /// Puts `text` on the clipboard and says so.
    pub(super) fn copy_text(&mut self, text: String) -> Vec<Effect> {
        if text.is_empty() {
            self.message = Some("Nothing to copy there".into());
            return vec![];
        }
        self.message = Some(select::copied_note(&text));
        vec![Effect::Copy(text)]
    }

    fn copy_selection(&mut self) -> Vec<Effect> {
        let Some(sel) = self.select.take() else { return vec![] };
        let text = sel.text(&self.text_rows.borrow());
        self.copy_text(text)
    }

    /// The part the cursor is in, the story when it is in neither.
    fn cursor_part(&self) -> Part {
        let rows = self.text_rows.borrow();
        match self.select.and_then(|s| rows.get(s.head.row)).map(|r| r.part) {
            Some(Part::Plan) => Part::Plan,
            _ => Part::Story,
        }
    }

    /// Ctrl+A: the story, or the plan when the cursor is in it.
    fn select_part(&mut self) -> Vec<Effect> {
        let part = self.cursor_part();
        let rows = self.text_rows.borrow().clone();
        let Some((first, last)) = select::part_rows(&rows, part) else {
            self.message = Some(if part == Part::Plan { "This task has no plan yet".into() } else { "This task has no story yet".into() });
            return vec![];
        };
        self.select = Some(TextSelect {
            anchor: Pos::new(first, 0),
            head: Pos::new(last, select::last_col(&rows, last)),
            unit: Unit::Char,
            keys: true,
            extend: true,
        });
        self.scroll_to_row(first);
        self.message = Some(format!("The {} is selected: y copies it, Y its Markdown", if part == Part::Plan { "plan" } else { "story" }));
        vec![]
    }

    /// `Y`: the story's or the plan's Markdown source.
    fn copy_markdown(&mut self) -> Vec<Effect> {
        let part = self.cursor_part();
        self.select = None;
        let source = self.card.as_ref().and_then(|v| if part == Part::Plan { v.plan.clone() } else { v.story.clone() }).unwrap_or_default();
        self.copy_text(source.trim_end().to_string())
    }

    /// Keys while something is selected or `s` showed the cursor. `None`: not for us.
    pub(super) fn on_key_select(&mut self, key: Key) -> Option<Vec<Effect>> {
        let ctrl = key.mods.ctrl;
        let Some(sel) = self.select else {
            return match key.code {
                KeyCode::Char('s') if !ctrl && !key.mods.alt => {
                    let top = self.text_scroll();
                    let rows = self.text_rows.borrow();
                    let col = rows.get(top).map(|r| r.text.chars().take_while(|c| *c == ' ').count()).unwrap_or(0);
                    drop(rows);
                    let at = self.clamp_pos(top, col);
                    self.select = Some(TextSelect { keys: true, ..TextSelect::at(at, Unit::Char) });
                    self.message = Some("Selecting: arrows move · Shift+arrows or v select · y copies · Y the Markdown · Esc stops".into());
                    Some(vec![])
                }
                KeyCode::Char('a') if ctrl => Some(self.select_part()),
                _ => None,
            };
        };
        match key.code {
            KeyCode::Char('c') if ctrl => return Some(self.copy_selection()),
            KeyCode::Char('a') if ctrl => return Some(self.select_part()),
            KeyCode::Char('y') | KeyCode::Enter if !ctrl => {
                if !sel.is_range() {
                    self.message = Some("Nothing is selected yet: v or Shift+arrows select from the cursor".into());
                    return Some(vec![]);
                }
                return Some(self.copy_selection());
            }
            KeyCode::Char('Y') => return Some(self.copy_markdown()),
            KeyCode::Esc => {
                self.select = None;
                return Some(vec![]);
            }
            _ => {}
        }
        let arrow = matches!(key.code, KeyCode::Up | KeyCode::Down | KeyCode::Left | KeyCode::Right);
        if !sel.keys && !(arrow && key.mods.shift) {
            // A mouse selection: any other key goes on as usual and drops it.
            self.select = None;
            return None;
        }
        let rows = self.text_rows.borrow().clone();
        let h = sel.head;
        let to = match key.code {
            KeyCode::Up | KeyCode::Char('k') => Some(self.clamp_pos(h.row.saturating_sub(1), h.col)),
            KeyCode::Down | KeyCode::Char('j') => Some(self.clamp_pos(h.row + 1, h.col)),
            KeyCode::Left | KeyCode::Char('h') => Some(if h.col == 0 && h.row > 0 { Pos::new(h.row - 1, select::last_col(&rows, h.row - 1)) } else { Pos::new(h.row, select::prev_col(&rows, h)) }),
            KeyCode::Right | KeyCode::Char('l') => Some(if h.col >= select::last_col(&rows, h.row) && h.row + 1 < rows.len() { Pos::new(h.row + 1, 0) } else { self.clamp_pos(h.row, select::next_col(&rows, h)) }),
            KeyCode::Char('w') => Some(select::next_word(&rows, h)),
            KeyCode::Char('b') => Some(select::prev_word(&rows, h)),
            KeyCode::Char('0') => Some(Pos::new(select::line_start(&rows, h.row), 0)),
            KeyCode::Char('$') => {
                let end = select::line_end(&rows, h.row);
                Some(Pos::new(end, select::last_col(&rows, end)))
            }
            KeyCode::Home => Some(Pos::new(0, 0)),
            KeyCode::End => {
                let last = rows.len().saturating_sub(1);
                Some(Pos::new(last, select::last_col(&rows, last)))
            }
            KeyCode::PageUp => Some(self.clamp_pos(h.row.saturating_sub(self.text_height_rows()), h.col)),
            KeyCode::PageDown => Some(self.clamp_pos(h.row + self.text_height_rows(), h.col)),
            KeyCode::Char('v') => {
                if let Some(s) = &mut self.select {
                    s.extend = !s.extend;
                    if !s.extend {
                        s.anchor = s.head;
                    }
                }
                None
            }
            _ => None,
        };
        if let Some(to) = to {
            if let Some(s) = &mut self.select {
                s.move_to(to, key.mods.shift);
                if key.mods.shift {
                    s.extend = true;
                }
            }
            self.scroll_to_row(to.row);
        }
        // Every other key waits while selecting, so nothing acts on the task by surprise.
        Some(vec![])
    }

    /// The mouse over the task view's text. `None`: not for us.
    pub(super) fn on_text_mouse(&mut self, m: &Mouse) -> Option<Vec<Effect>> {
        if self.screen != Screen::Card || self.dialog.is_some() || self.card.is_none() {
            self.text_drag = false;
            return None;
        }
        let height = self.text_height_rows() as i64;
        match (m.kind, m.target) {
            (MouseKind::Down, Target::Text { row, col }) => {
                let at = self.pos_at_cell(self.text_scroll() + row.max(0) as usize, col as usize);
                let unit = if m.triple {
                    Unit::Line
                } else if m.double {
                    Unit::Word
                } else {
                    Unit::Char
                };
                self.select = Some(TextSelect::at(at, unit));
                self.text_drag = true;
                Some(vec![])
            }
            (MouseKind::Drag, Target::Text { row, col }) if self.text_drag => {
                // Past the top or the bottom edge: scroll a row and keep selecting.
                let row = i64::from(row);
                if row < 0 {
                    if let Some(v) = &mut self.card {
                        v.scroll = v.scroll.saturating_sub(1);
                    }
                } else if row >= height {
                    let max = self.text_rows.borrow().len().saturating_sub(height as usize);
                    if let Some(v) = &mut self.card {
                        v.scroll = (v.scroll + 1).min(max as u16);
                    }
                }
                let shown = row.clamp(0, height - 1) as usize;
                let at = self.pos_at_cell(self.text_scroll() + shown, col as usize);
                if let Some(s) = &mut self.select {
                    s.head = at;
                    s.extend = true;
                }
                Some(vec![])
            }
            (MouseKind::Up, _) if self.text_drag => {
                self.text_drag = false;
                let on = self.config.as_ref().is_some_and(|c| c.settings.copy_on_select);
                match self.select {
                    Some(sel) if on && sel.is_range() => {
                        let text = sel.text(&self.text_rows.borrow());
                        Some(self.copy_text(text))
                    }
                    Some(sel) if !sel.is_range() => {
                        // A plain click: nothing selected.
                        self.select = None;
                        Some(vec![])
                    }
                    _ => Some(vec![]),
                }
            }
            (MouseKind::RightDown, _) => match self.select {
                Some(sel) if sel.is_range() => Some(self.copy_selection()),
                _ => Some(vec![]),
            },
            (MouseKind::Down, _) => {
                // A click elsewhere drops the selection, then does what it does.
                self.select = None;
                None
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::open_app;
    use super::*;
    use crate::select::TextRow;

    fn card_view(rows: &[&str]) -> App {
        let (mut app, _) = open_app(&["a"]);
        app.on_key(Key::plain(KeyCode::Enter));
        assert_eq!(app.screen, Screen::Card);
        *app.text_rows.borrow_mut() = rows.iter().map(|t| TextRow { text: t.to_string(), ..Default::default() }).collect();
        app.text_height.set(3);
        app
    }

    fn copied(fx: &[Effect]) -> Option<String> {
        fx.iter().find_map(|e| if let Effect::Copy(t) = e { Some(t.clone()) } else { None })
    }

    #[test]
    fn s_shows_a_cursor_and_y_copies_what_it_selected() {
        let mut app = card_view(&[" TT-1 Export orders", " on Planning", "", " Story"]);
        app.on_key(Key::plain(KeyCode::Char('s')));
        assert_eq!(app.select.map(|s| s.head), Some(Pos::new(0, 1)), "at the top line's text");
        assert!(app.on_key(Key::plain(KeyCode::Char('y'))).is_empty(), "nothing selected yet");
        app.on_key(Key::plain(KeyCode::Char('v')));
        app.on_key(Key::plain(KeyCode::Char('w')));
        app.on_key(Key::plain(KeyCode::Char('h')));
        app.on_key(Key::plain(KeyCode::Char('h')));
        let fx = app.on_key(Key::plain(KeyCode::Char('y')));
        assert_eq!(copied(&fx).as_deref(), Some("TT-1"), "{fx:?}");
        assert!(app.select.is_none() && app.message.as_deref() == Some("Copied 4 characters"));
        // Other keys wait while selecting: d doesn't ask to delete the task.
        app.on_key(Key::plain(KeyCode::Char('s')));
        app.on_key(Key::plain(KeyCode::Char('d')));
        assert!(app.dialog.is_none());
        // Down past the bottom scrolls.
        for _ in 0..3 {
            app.on_key(Key::plain(KeyCode::Down));
        }
        assert_eq!(app.card.as_ref().unwrap().scroll, 1);
        app.on_key(Key::plain(KeyCode::Esc));
        assert!(app.select.is_none() && app.screen == Screen::Card, "Esc leaves selecting, not the task");
    }

    #[test]
    fn the_mouse_selects_and_a_right_click_copies() {
        let mut app = card_view(&[" one two three", " four five", " six", " seven"]);
        let text = |row, col| Target::Text { row, col };
        // Drag from "two" to "four".
        app.on_mouse(Mouse::click(text(0, 5)));
        app.on_mouse(Mouse::new(MouseKind::Drag, text(1, 4)));
        app.on_mouse(Mouse::new(MouseKind::Up, text(1, 4)));
        assert!(app.select.is_some_and(|s| s.is_range()), "copy on select is off: it stays selected");
        let fx = app.on_mouse(Mouse::new(MouseKind::RightDown, text(0, 0)));
        assert_eq!(copied(&fx).as_deref(), Some("two three\nfour"));
        assert!(app.select.is_none());
        assert!(app.on_mouse(Mouse::new(MouseKind::RightDown, text(0, 0))).is_empty(), "nothing selected: nothing happens");
        // A double click takes a word, a triple click the line.
        app.on_mouse(Mouse::double_click(text(1, 7)));
        app.on_mouse(Mouse::new(MouseKind::Up, text(1, 7)));
        assert_eq!(copied(&app.on_key(Key::plain(KeyCode::Enter))).as_deref(), Some("five"));
        app.on_mouse(Mouse::triple_click(text(0, 3)));
        app.on_mouse(Mouse::new(MouseKind::Up, text(0, 3)));
        assert_eq!(copied(&app.on_key(Key::ctrl('c'))).as_deref(), Some("one two three"));
        // Dragging below the text area scrolls and keeps selecting.
        app.on_mouse(Mouse::click(text(0, 1)));
        app.on_mouse(Mouse::new(MouseKind::Drag, text(3, 3)));
        assert_eq!(app.card.as_ref().unwrap().scroll, 1);
        assert_eq!(app.select.map(|s| s.head), Some(Pos::new(3, 3)));
        // A plain click selects nothing, and another key acts as usual.
        app.on_mouse(Mouse::new(MouseKind::Up, text(3, 3)));
        app.on_mouse(Mouse::click(text(0, 1)));
        app.on_mouse(Mouse::new(MouseKind::Up, text(0, 1)));
        assert!(app.select.is_none());
    }

    #[test]
    fn copy_on_select_copies_when_the_drag_ends() {
        let mut app = card_view(&[" one two", " three"]);
        let mut cfg = app.config.clone().unwrap_or_default();
        cfg.settings.copy_on_select = true;
        app.config = Some(cfg);
        app.on_mouse(Mouse::click(Target::Text { row: 0, col: 1 }));
        app.on_mouse(Mouse::new(MouseKind::Drag, Target::Text { row: 0, col: 3 }));
        let fx = app.on_mouse(Mouse::new(MouseKind::Up, Target::Text { row: 0, col: 3 }));
        assert_eq!(copied(&fx).as_deref(), Some("one"));
    }
}

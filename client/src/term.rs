//! A front end's copy of one session's screen, kept up to date from `TermGrid` and
//! `TermRows` messages.

use tasktrail_proto::{Cursor, Line, RowUpdate};

#[derive(Debug, Clone, Default)]
pub struct TermView {
    pub cols: u16,
    pub rows: u16,
    pub lines: Vec<Line>,
    pub cursor: Cursor,
}

impl TermView {
    pub fn set_full(&mut self, cols: u16, rows: u16, lines: Vec<Line>, cursor: Cursor) {
        self.cols = cols;
        self.rows = rows;
        self.lines = lines;
        self.cursor = cursor;
    }

    pub fn apply_rows(&mut self, rows: Vec<RowUpdate>, cursor: Cursor) {
        for RowUpdate { row, line } in rows {
            let i = row as usize;
            if i >= self.lines.len() {
                self.lines.resize_with(i + 1, Vec::new);
            }
            self.lines[i] = line;
        }
        self.cursor = cursor;
    }

    /// Plain text of the screen, for tests and measurements.
    pub fn text(&self) -> String {
        self.lines
            .iter()
            .map(|l| l.iter().map(|s| s.text.as_str()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

//! Selecting and copying the card view's text (PLAN-29, 29.4), with no UI library.
//!
//! The front end wraps the card's lines itself and hands over one [`TextRow`] per row it
//! drew, in order, so a row here is a screen row plus the scroll. Positions are (row,
//! column) in characters of a row's text, kept at the start of a letter (grapheme
//! cluster), so a selection never takes half of a Bangla letter like `কি`. The selection keeps an anchor (where it started)
//! and a head (where it is now); [`TextSelect::range`] grows that to whole words or lines.

use crate::width;

/// One drawn row of the card view.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextRow {
    /// The row's text as drawn, without trailing padding.
    pub text: String,
    /// The row goes on from the one above (a soft wrap): copied without a line end.
    pub soft: bool,
    /// Which part of the card the row is in, for Ctrl+A and `Y`.
    pub part: Part,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Part {
    #[default]
    Other,
    Story,
    Plan,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Unit {
    #[default]
    Char,
    Word,
    Line,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pos {
    pub row: usize,
    pub col: usize,
}

impl Pos {
    pub fn new(row: usize, col: usize) -> Self {
        Pos { row, col }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TextSelect {
    pub anchor: Pos,
    pub head: Pos,
    pub unit: Unit,
    /// Started with `s`: a cursor shows, and the keys move it.
    pub keys: bool,
    /// The keys grow the selection (Shift+arrows, or `v`), rather than move the cursor.
    pub extend: bool,
}

impl TextSelect {
    /// A selection that starts and ends at `at`.
    pub fn at(at: Pos, unit: Unit) -> Self {
        TextSelect { anchor: at, head: at, unit, keys: false, extend: unit != Unit::Char }
    }

    /// Something is selected (not only a cursor).
    pub fn is_range(&self) -> bool {
        self.extend || self.anchor != self.head || self.unit != Unit::Char
    }

    /// The selected span, start included and end excluded, grown to the unit.
    pub fn range(&self, rows: &[TextRow]) -> (Pos, Pos) {
        let (a, b) = if self.anchor <= self.head { (self.anchor, self.head) } else { (self.head, self.anchor) };
        match self.unit {
            // Whole letters: the end goes past every character of the head's letter.
            Unit::Char => (snap(rows, a), Pos::new(b.row, next_col(rows, b))),
            Unit::Word => (word_start(rows, a), word_end(rows, b)),
            Unit::Line => (Pos::new(line_start(rows, a.row), 0), Pos::new(line_end(rows, b.row), usize::MAX)),
        }
    }

    /// The cell at (row, col) is drawn as selected.
    pub fn covers(&self, rows: &[TextRow], row: usize, col: usize) -> bool {
        if !self.is_range() {
            return false;
        }
        let (a, b) = self.range(rows);
        let at = Pos::new(row, col);
        at >= a && at < b
    }

    /// The text to copy.
    pub fn text(&self, rows: &[TextRow]) -> String {
        let (a, b) = self.range(rows);
        copied(rows, a, b)
    }

    /// The text to copy from a terminal: as it was printed, only wrapped rows joined.
    pub fn plain_text(&self, rows: &[TextRow]) -> String {
        let (a, b) = self.range(rows);
        joined(rows, a, b, false).iter().map(|l| l.trim_end()).collect::<Vec<_>>().join("\n")
    }

    /// Moves the cursor (or grows the selection with `extend`).
    pub fn move_to(&mut self, to: Pos, extend: bool) {
        self.head = to;
        if !(extend || self.extend) {
            self.anchor = to;
        }
    }
}

fn row_len(rows: &[TextRow], row: usize) -> usize {
    rows.get(row).map(|r| r.text.chars().count()).unwrap_or(0)
}

fn char_at(rows: &[TextRow], p: Pos) -> Option<char> {
    rows.get(p.row).and_then(|r| r.text.chars().nth(p.col))
}

/// Characters that end a word, as in Windows Terminal: spaces and brackets, quotes and a
/// few separators, so a code, a path or a link is one word.
pub fn is_word_char(c: char) -> bool {
    !c.is_whitespace() && !"()[]{}<>\"'`,;|│•◦".contains(c)
}

fn word_start(rows: &[TextRow], p: Pos) -> Pos {
    if !char_at(rows, p).is_some_and(is_word_char) {
        return p;
    }
    let chars: Vec<char> = rows[p.row].text.chars().collect();
    let mut col = p.col;
    while col > 0 && is_word_char(chars[col - 1]) {
        col -= 1;
    }
    Pos::new(p.row, col)
}

fn word_end(rows: &[TextRow], p: Pos) -> Pos {
    if !char_at(rows, p).is_some_and(is_word_char) {
        return Pos::new(p.row, p.col + 1);
    }
    let chars: Vec<char> = rows[p.row].text.chars().collect();
    let mut col = p.col;
    while col < chars.len() && is_word_char(chars[col]) {
        col += 1;
    }
    Pos::new(p.row, col)
}

/// The first row of the line `row` is part of (soft wraps go back).
pub fn line_start(rows: &[TextRow], mut row: usize) -> usize {
    while row > 0 && rows.get(row).is_some_and(|r| r.soft) {
        row -= 1;
    }
    row
}

/// The last row of the line `row` is part of.
pub fn line_end(rows: &[TextRow], mut row: usize) -> usize {
    while rows.get(row + 1).is_some_and(|r| r.soft) {
        row += 1;
    }
    row
}

/// The start of the next word after `p`, or of the next row.
pub fn next_word(rows: &[TextRow], p: Pos) -> Pos {
    let chars: Vec<char> = rows.get(p.row).map(|r| r.text.chars().collect()).unwrap_or_default();
    let mut col = p.col;
    while col < chars.len() && is_word_char(chars[col]) {
        col += 1;
    }
    while col < chars.len() && !is_word_char(chars[col]) {
        col += 1;
    }
    if col >= chars.len() && p.row + 1 < rows.len() {
        let next = Pos::new(p.row + 1, 0);
        return if char_at(rows, next).is_some_and(is_word_char) { next } else { next_word(rows, next) };
    }
    Pos::new(p.row, col.min(chars.len().saturating_sub(1)))
}

/// The start of the word before `p`.
pub fn prev_word(rows: &[TextRow], p: Pos) -> Pos {
    let chars: Vec<char> = rows.get(p.row).map(|r| r.text.chars().collect()).unwrap_or_default();
    let mut col = p.col.min(chars.len());
    while col > 0 && !is_word_char(chars[col - 1]) {
        col -= 1;
    }
    if col == 0 {
        if p.row == 0 {
            return Pos::new(0, 0);
        }
        let len = row_len(rows, p.row - 1);
        return prev_word(rows, Pos::new(p.row - 1, len));
    }
    while col > 0 && is_word_char(chars[col - 1]) {
        col -= 1;
    }
    Pos::new(p.row, col)
}

/// The last column of a row, for `$` and the arrows: where its last letter starts.
pub fn last_col(rows: &[TextRow], row: usize) -> usize {
    let chars = row_chars(rows, row);
    width::prev_boundary(&chars, chars.len())
}

fn row_chars(rows: &[TextRow], row: usize) -> Vec<char> {
    rows.get(row).map(|r| r.text.chars().collect()).unwrap_or_default()
}

/// The column (character) of the letter drawn on `cell` of `row`. A letter like Bangla
/// `কি` is two characters on two cells; either cell gives its first character.
pub fn col_at_cell(rows: &[TextRow], row: usize, cell: usize) -> usize {
    rows.get(row).map_or(0, |r| width::char_at_cell(&r.text, cell))
}

/// `p` moved back to the start of its letter.
pub fn snap(rows: &[TextRow], p: Pos) -> Pos {
    Pos::new(p.row, width::snap(&row_chars(rows, p.row), p.col))
}

/// The column of the letter after the one at `p` (the row's length after the last).
pub fn next_col(rows: &[TextRow], p: Pos) -> usize {
    width::next_boundary(&row_chars(rows, p.row), p.col)
}

/// The column of the letter before the one at `p`.
pub fn prev_col(rows: &[TextRow], p: Pos) -> usize {
    width::prev_boundary(&row_chars(rows, p.row), p.col)
}

/// The rows of one part (the story or the plan), first and last.
pub fn part_rows(rows: &[TextRow], part: Part) -> Option<(usize, usize)> {
    let first = rows.iter().position(|r| r.part == part)?;
    let last = rows.iter().rposition(|r| r.part == part)?;
    Some((first, last))
}

/// The text between `a` and `b`: TaskTrail's one-space left indent and the padding go,
/// soft wraps join without a line end, a table becomes its cells with two spaces between.
pub fn copied(rows: &[TextRow], a: Pos, b: Pos) -> String {
    let lines = joined(rows, a, b, true);
    let out: Vec<String> = lines.iter().filter(|l| !is_table_rule(l)).map(|l| table_cells(l).unwrap_or_else(|| l.trim_end().to_string())).collect();
    out.join("\n")
}

/// The lines between `a` and `b`, soft wraps joined. `indent`: the rows have the view's
/// one-space left indent, which goes.
fn joined(rows: &[TextRow], a: Pos, b: Pos, indent: bool) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for row in a.row..=b.row.min(rows.len().saturating_sub(1)) {
        let r = &rows[row];
        let chars: Vec<char> = r.text.chars().collect();
        let from = if row == a.row { a.col.min(chars.len()) } else { 0 };
        let to = if row == b.row { b.col.min(chars.len()) } else { chars.len() };
        let mut piece: String = chars[from..to.max(from)].iter().collect();
        // The view's left indent is on a line's first row only.
        if indent && !r.soft && from == 0 && piece.starts_with(' ') {
            piece.remove(0);
        }
        if r.soft && row != a.row && !lines.is_empty() {
            lines.last_mut().expect("checked").push_str(&piece);
        } else {
            lines.push(piece);
        }
    }
    lines
}

/// The line under a table's header: only rule characters.
fn is_table_rule(line: &str) -> bool {
    let t = line.trim();
    !t.is_empty() && t.chars().all(|c| "─┼-+ ".contains(c)) && t.contains('┼')
}

/// A table row ("A │ B") as its cells with two spaces between; None for any other line.
/// A quote's bar is at the line's start, so it isn't a table.
fn table_cells(line: &str) -> Option<String> {
    let t = line.trim();
    if !t.contains('│') || t.starts_with('│') {
        return None;
    }
    Some(t.split('│').map(str::trim).collect::<Vec<_>>().join("  "))
}

/// "Copied 3 lines" / "Copied 12 characters".
pub fn copied_note(text: &str) -> String {
    let lines = text.lines().count().max(1);
    if lines > 1 {
        format!("Copied {lines} lines")
    } else {
        format!("Copied {} characters", text.chars().count())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(lines: &[(&str, bool)]) -> Vec<TextRow> {
        lines.iter().map(|(t, soft)| TextRow { text: t.to_string(), soft: *soft, part: Part::Other }).collect()
    }

    #[test]
    fn bangla_is_selected_by_whole_letters() {
        // আকিছু: আ, কি (two characters, cells 1-2), ছু (two characters, cell 3).
        let r = rows(&[("আকিছু", false)]);
        assert_eq!(col_at_cell(&r, 0, 2), 1, "the second cell of কি is still কি");
        assert_eq!(col_at_cell(&r, 0, 3), 3);
        // A selection from the vowel sign of কি still takes the whole letter.
        let s = TextSelect { anchor: Pos::new(0, 2), head: Pos::new(0, 2), extend: true, ..Default::default() };
        assert_eq!(s.text(&r), "কি");
        assert_eq!(last_col(&r, 0), 3, "where ছু starts");
        assert_eq!(next_col(&r, Pos::new(0, 1)), 3);
        assert_eq!(prev_col(&r, Pos::new(0, 3)), 1);
    }

    #[test]
    fn positions_grow_to_words_and_lines() {
        let r = rows(&[(" Export the orders as CSV ", false), ("for the shop.", true), (" Next line", false)]);
        // A char selection: anchor and head both count.
        let s = TextSelect { anchor: Pos::new(0, 8), head: Pos::new(0, 1), ..Default::default() };
        assert_eq!(s.text(&r), "Export t");
        // A double click on "orders" takes the word.
        let s = TextSelect::at(Pos::new(0, 13), Unit::Word);
        assert_eq!(s.text(&r), "orders");
        // A triple click on the wrapped part takes the whole line, joined.
        let s = TextSelect::at(Pos::new(1, 2), Unit::Line);
        assert_eq!(s.text(&r), "Export the orders as CSV for the shop.");
        assert!(s.covers(&r, 0, 3) && s.covers(&r, 1, 5) && !s.covers(&r, 2, 1));
    }

    #[test]
    fn soft_wraps_join_and_hard_ends_stay() {
        // The wrap keeps the space at the row's end, so the join reads as one sentence.
        let r = rows(&[(" one two ", false), ("three", true), (" four", false)]);
        let s = TextSelect { anchor: Pos::new(0, 0), head: Pos::new(2, 4), ..Default::default() };
        assert_eq!(s.text(&r), "one two three\nfour");
    }

    #[test]
    fn a_table_copies_as_cells_and_a_quote_stays() {
        let r = rows(&[("  A │ B  ", false), ("  ──┼──", false), ("  1 │ 22 ", false), (" │ quoted", false)]);
        let s = TextSelect { anchor: Pos::new(0, 0), head: Pos::new(3, 20), ..Default::default() };
        assert_eq!(s.text(&r), "A  B\n1  22\n│ quoted");
    }

    #[test]
    fn word_moves_and_parts() {
        let mut r = rows(&[(" Story", false), (" first line", false), (" second", false), (" Plan", false), (" step one", false)]);
        r[1].part = Part::Story;
        r[2].part = Part::Story;
        r[4].part = Part::Plan;
        assert_eq!(next_word(&r, Pos::new(1, 1)), Pos::new(1, 7));
        assert_eq!(next_word(&r, Pos::new(1, 7)), Pos::new(2, 1));
        assert_eq!(prev_word(&r, Pos::new(2, 1)), Pos::new(1, 7));
        assert_eq!(part_rows(&r, Part::Story), Some((1, 2)));
        assert_eq!(part_rows(&r, Part::Plan), Some((4, 4)));
        assert_eq!(copied_note("a\nb\nc"), "Copied 3 lines");
        assert_eq!(copied_note("TT-12"), "Copied 5 characters");
        // A bare cursor selects nothing; `extend` makes it a range.
        let mut s = TextSelect::at(Pos::new(1, 1), Unit::Char);
        assert!(!s.covers(&r, 1, 1));
        s.extend = true;
        s.move_to(Pos::new(1, 5), false);
        assert_eq!(s.text(&r), "first");
    }
}

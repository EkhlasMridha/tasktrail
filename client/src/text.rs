//! Text fields for dialogs, independent of the UI library: a single line and a multi-line
//! area. Cursor positions count characters, not bytes, and sit between grapheme clusters
//! (see [`crate::width`]): ←→ and Delete step over a whole letter, so the cursor never
//! lands inside a Bangla letter like `কি`. The cells a cursor is drawn at come from
//! [`TextInput::view`] and [`TextArea::layout`], never from the character count.

use std::cell::Cell;

use crate::keys::{Key, KeyCode};
use crate::width;

/// What an editing key did in a field that can select text ([`Selectable::edit`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Edit {
    /// Not an editing key.
    Ignored,
    Done,
    /// The selected text goes on the clipboard (a cut has removed it already).
    Copy(String),
    /// Copy or cut with nothing selected.
    NothingSelected,
}

/// Selecting, copying and cutting, the same in a single line and in an area.
pub trait Selectable {
    /// The selected text; `None` when nothing is.
    fn selected(&self) -> Option<String>;
    /// Removes the selected text, leaving the cursor there. False when nothing is selected.
    fn delete_selection(&mut self) -> bool;
    fn select_all(&mut self);
    /// Selects from the cursor on, unless a selection has started already.
    fn start_selecting(&mut self);
    fn clear_selection(&mut self);
    /// Drops the selection with the cursor at its start or end. False when nothing is selected.
    fn collapse(&mut self, to_start: bool) -> bool;
    /// An editing key that knows nothing of selections.
    fn plain_key(&mut self, key: &Key) -> bool;

    /// An editing key, as in other text fields: Shift with a cursor key selects, Ctrl+A
    /// selects all, Ctrl+C / Ctrl+Insert copy, Ctrl+X / Shift+Delete cut, and typing
    /// replaces what is selected.
    fn edit(&mut self, key: &Key) -> Edit {
        let ctrl = key.mods.ctrl && !key.mods.alt;
        let shift = key.mods.shift;
        let cut = (ctrl && matches!(key.code, KeyCode::Char('x' | 'X'))) || (shift && !ctrl && key.code == KeyCode::Delete);
        let copy = ctrl && matches!(key.code, KeyCode::Char('c' | 'C') | KeyCode::Insert);
        if cut || copy {
            let Some(text) = self.selected() else { return Edit::NothingSelected };
            if cut {
                self.delete_selection();
            }
            return Edit::Copy(text);
        }
        let used = match key.code {
            KeyCode::Char('a' | 'A') if ctrl => {
                self.select_all();
                true
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Up | KeyCode::Down | KeyCode::Home | KeyCode::End => {
                if shift {
                    self.start_selecting();
                    self.plain_key(key)
                } else if !ctrl && matches!(key.code, KeyCode::Left | KeyCode::Right) && self.collapse(key.code == KeyCode::Left) {
                    true
                } else {
                    self.clear_selection();
                    self.plain_key(key)
                }
            }
            KeyCode::Backspace | KeyCode::Delete if self.delete_selection() => true,
            _ => {
                let used = self.plain_key(key);
                self.clear_selection();
                used
            }
        };
        if used { Edit::Done } else { Edit::Ignored }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextInput {
    chars: Vec<char>,
    cursor: usize,
    /// Where the selection started; it goes on to the cursor.
    anchor: Option<usize>,
    /// The first character shown, as last drawn.
    scroll: Cell<usize>,
}

impl TextInput {
    pub fn new(text: &str) -> Self {
        let chars: Vec<char> = text.chars().collect();
        TextInput { cursor: chars.len(), chars, ..TextInput::default() }
    }

    pub fn text(&self) -> String {
        self.chars.iter().collect()
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn is_empty(&self) -> bool {
        self.chars.is_empty()
    }

    /// The cell the cursor is drawn at, counted from the text's start.
    pub fn cursor_cells(&self) -> usize {
        width::chars_width(&self.chars[..self.cursor])
    }

    /// What a one-row box `cells` wide shows, scrolled only as far as it takes to keep the
    /// cursor in view: the text from the first shown letter, and the cell the cursor is at
    /// in it.
    pub fn view(&self, cells: usize) -> (String, usize) {
        let bounds = width::boundaries(&self.chars);
        // The first letter to show so that what is before `end` fits.
        let first = |end: usize| {
            let total = width::chars_width(&self.chars[..end]);
            let (mut skip, mut skipped) = (0, 0);
            for pair in bounds.windows(2) {
                if total - skipped <= cells || pair[0] >= end {
                    break;
                }
                skipped += width::chars_width(&self.chars[pair[0]..pair[1]]);
                skip = pair[1];
            }
            skip
        };
        // From the letter that puts the cursor last to the one that leaves no empty cells.
        let (least, most) = (first(self.cursor), first(self.chars.len()));
        let skip = width::snap(&self.chars, self.scroll.get().min(self.cursor).min(most).max(least));
        self.scroll.set(skip);
        (self.chars[skip..].iter().collect(), width::chars_width(&self.chars[skip..self.cursor]))
    }

    /// The selection as (start, end) in characters; `None` when it is empty.
    fn range(&self) -> Option<(usize, usize)> {
        let a = self.anchor?;
        (a != self.cursor).then(|| (a.min(self.cursor), a.max(self.cursor)))
    }

    /// The selection as (start, end) in cells, counted from the text's start.
    pub fn selection_cells(&self) -> Option<(usize, usize)> {
        self.range().map(|(a, b)| (width::chars_width(&self.chars[..a]), width::chars_width(&self.chars[..b])))
    }

    /// Puts the cursor at the letter drawn on `cell` of the text; `extend` selects up to it.
    pub fn click(&mut self, cell: usize, extend: bool) {
        self.anchor = if extend { self.anchor.or(Some(self.cursor)) } else { None };
        self.cursor = char_at(&self.chars, cell);
    }

    /// Selects the word the cursor is in.
    pub fn select_word(&mut self) {
        let (start, end) = word_at(&self.chars, self.cursor);
        (self.anchor, self.cursor) = (Some(start), end);
    }

    /// Backspace: the letter before the cursor. In a script whose letters are built from
    /// a consonant and signs (Bangla `কি`), only the last sign goes, as editors do there,
    /// so a wrong vowel sign can be fixed without typing the consonant again.
    fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let start = width::prev_boundary(&self.chars, self.cursor);
        let from = if width::shaped(self.chars[start]) { self.cursor - 1 } else { start };
        self.chars.drain(from..self.cursor);
        self.cursor = from;
    }

    /// Types `s` at the cursor, in place of what is selected.
    pub fn insert_str(&mut self, s: &str) {
        self.delete_selection();
        let new: Vec<char> = s.chars().filter(|c| !c.is_control()).collect();
        let end = self.cursor + new.len();
        self.chars.splice(self.cursor..self.cursor, new);
        self.cursor = end;
    }

    /// Handles an editing key. Returns false for keys it doesn't use.
    pub fn on_key(&mut self, key: &Key) -> bool {
        if key.mods.ctrl && !matches!(key.code, KeyCode::Left | KeyCode::Right | KeyCode::Backspace | KeyCode::Char('u')) {
            return false;
        }
        match key.code {
            // As in a shell: everything before the cursor goes (all of it from the end).
            KeyCode::Char('u') if key.mods.ctrl => {
                self.chars.drain(..self.cursor);
                self.cursor = 0;
            }
            KeyCode::Char(c) => self.insert_str(&c.to_string()),
            KeyCode::Backspace if key.mods.ctrl => {
                let start = word_start(&self.chars, self.cursor);
                self.chars.drain(start..self.cursor);
                self.cursor = start;
            }
            KeyCode::Backspace => self.backspace(),
            KeyCode::Delete => {
                let end = width::next_boundary(&self.chars, self.cursor);
                self.chars.drain(self.cursor..end);
            }
            KeyCode::Left if key.mods.ctrl => self.cursor = word_start(&self.chars, self.cursor),
            KeyCode::Right if key.mods.ctrl => self.cursor = word_end(&self.chars, self.cursor),
            KeyCode::Left => self.cursor = width::prev_boundary(&self.chars, self.cursor),
            KeyCode::Right => self.cursor = width::next_boundary(&self.chars, self.cursor),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.chars.len(),
            _ => return false,
        }
        true
    }
}

impl Selectable for TextInput {
    fn selected(&self) -> Option<String> {
        self.range().map(|(a, b)| self.chars[a..b].iter().collect())
    }

    fn delete_selection(&mut self) -> bool {
        let range = self.range();
        self.anchor = None;
        let Some((a, b)) = range else { return false };
        self.chars.drain(a..b);
        self.cursor = a;
        true
    }

    fn select_all(&mut self) {
        (self.anchor, self.cursor) = (Some(0), self.chars.len());
    }

    fn start_selecting(&mut self) {
        self.anchor = self.anchor.or(Some(self.cursor));
    }

    fn clear_selection(&mut self) {
        self.anchor = None;
    }

    fn collapse(&mut self, to_start: bool) -> bool {
        let range = self.range();
        self.anchor = None;
        let Some((a, b)) = range else { return false };
        self.cursor = if to_start { a } else { b };
        true
    }

    fn plain_key(&mut self, key: &Key) -> bool {
        self.on_key(key)
    }
}

/// The last boundary between letters at or before `cell`.
fn char_at(chars: &[char], cell: usize) -> usize {
    width::boundaries(chars).into_iter().take_while(|b| width::chars_width(&chars[..*b]) <= cell).last().unwrap_or(0)
}

/// The word around `i` as (start, end); empty between spaces.
fn word_at(chars: &[char], i: usize) -> (usize, usize) {
    let start = chars[..i].iter().rposition(|c| c.is_whitespace()).map_or(0, |p| p + 1);
    let end = chars[i..].iter().position(|c| c.is_whitespace()).map_or(chars.len(), |p| i + p);
    (start, end)
}

fn word_start(chars: &[char], mut i: usize) -> usize {
    while i > 0 && chars[i - 1].is_whitespace() {
        i -= 1;
    }
    while i > 0 && !chars[i - 1].is_whitespace() {
        i -= 1;
    }
    i
}

fn word_end(chars: &[char], mut i: usize) -> usize {
    while i < chars.len() && chars[i].is_whitespace() {
        i += 1;
    }
    while i < chars.len() && !chars[i].is_whitespace() {
        i += 1;
    }
    i
}

/// Several lines of text, for a task's story. Long lines wrap where they are drawn, like
/// a normal editor: the box tells its width ([`TextArea::set_width`]), and ↑↓ then move
/// by the rows on screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextArea {
    lines: Vec<TextInput>,
    row: usize,
    /// The width lines wrap at, as last drawn (0: not drawn yet, no wrapping).
    width: Cell<usize>,
    /// Where the selection started, as (line, character); it goes on to the cursor.
    anchor: Option<(usize, usize)>,
    /// The first row shown, as last drawn.
    scroll: Cell<usize>,
}

impl Default for TextArea {
    fn default() -> Self {
        TextArea { lines: vec![TextInput::default()], row: 0, width: Default::default(), anchor: None, scroll: Default::default() }
    }
}

/// One row on screen: a piece of one line of the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisualRow {
    /// The line it is part of.
    pub line: usize,
    /// Where it starts in that line (in characters).
    pub start: usize,
    pub text: String,
}

/// Where a line breaks to fit `cells`: after the last space that fits, else mid-word
/// (between two letters, never inside one). Pieces as (start, end) in characters; always
/// at least one.
pub fn wrap_points(chars: &[char], cells: usize) -> Vec<(usize, usize)> {
    let cells = cells.max(1);
    let bounds = width::boundaries(chars);
    let mut out = Vec::new();
    let mut start = 0;
    let mut used = 0;
    // Just after the last space in the piece so far.
    let mut brk = None;
    for pair in bounds.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let w = width::chars_width(&chars[a..b]);
        if used + w > cells && a > start {
            let end = brk.filter(|e| *e > start).unwrap_or(a);
            out.push((start, end));
            start = end;
            used = width::chars_width(&chars[start..a]);
            brk = None;
        }
        used += w;
        if chars[a..b] == [' '] {
            brk = Some(b);
        }
    }
    out.push((start, chars.len()));
    out
}

impl TextArea {
    pub fn new(text: &str) -> Self {
        let lines: Vec<TextInput> = text.split('\n').map(|l| TextInput::new(l.trim_end_matches('\r'))).collect();
        let row = lines.len() - 1;
        TextArea { lines, row, ..TextArea::default() }
    }

    /// Puts the cursor at character `at` of line `row`.
    pub fn set_cursor(&mut self, row: usize, at: usize) {
        self.anchor = None;
        self.row = row.min(self.lines.len() - 1);
        let line = &mut self.lines[self.row];
        line.cursor = at.min(line.chars.len());
    }

    /// Puts `text` (one line) in place of the characters `start` to `end` of line `row`, the
    /// cursor after it.
    pub fn replace_in_line(&mut self, row: usize, start: usize, end: usize, text: &str) {
        self.set_cursor(row, end);
        self.anchor = Some((self.row, start.min(self.cursor().1)));
        self.insert_str(text);
    }

    /// Whether the cursor is on the first row on screen (`last`: on the last one).
    pub fn at_edge(&self, last: bool) -> bool {
        let width = if self.width.get() == 0 { usize::MAX } else { self.width.get() };
        let (rows, (row, _)) = self.layout(width);
        if last { row + 1 == rows.len() } else { row == 0 }
    }

    /// The width the box wraps at; the drawing code tells it each time it draws.
    pub fn set_width(&self, width: usize) {
        self.width.set(width);
    }

    /// The rows on screen at `width`, and the cursor's (row, cell) among them.
    pub fn layout(&self, width: usize) -> (Vec<VisualRow>, (usize, usize)) {
        let mut rows = Vec::new();
        let mut cursor = (0, 0);
        for (i, line) in self.lines.iter().enumerate() {
            let pieces = wrap_points(&line.chars, width);
            let last = pieces.len() - 1;
            for (k, (start, end)) in pieces.into_iter().enumerate() {
                // The cursor sits on the piece it is in; at a break, on the next one.
                if i == self.row && line.cursor >= start && (line.cursor < end || k == last) {
                    cursor = (rows.len(), width::chars_width(&line.chars[start..line.cursor]));
                }
                rows.push(VisualRow { line: i, start, text: line.chars[start..end].iter().collect() });
            }
        }
        (rows, cursor)
    }

    /// ↑↓ by rows on screen: the same cell on the row above or below (the letter there).
    /// False at the first or last row.
    fn move_visual(&mut self, up: bool, cells: usize) -> bool {
        let (rows, (r, col)) = self.layout(cells);
        let target = if up { r.checked_sub(1) } else { Some(r + 1).filter(|t| *t < rows.len()) };
        let Some(t) = target else { return false };
        self.place(&rows, t, col);
        true
    }

    /// Puts the cursor at the letter on cell `col` of row `t` of `rows`.
    fn place(&mut self, rows: &[VisualRow], t: usize, col: usize) {
        let row = &rows[t];
        let chars: Vec<char> = row.text.chars().collect();
        let bounds = width::boundaries(&chars);
        // Not past the piece's end, unless it is the line's last piece.
        let last_piece = rows.get(t + 1).is_none_or(|n| n.line != row.line);
        let allowed = if last_piece { &bounds[..] } else { &bounds[..bounds.len().saturating_sub(1).max(1)] };
        let at = allowed.iter().copied().take_while(|b| width::chars_width(&chars[..*b]) <= col).last().unwrap_or(0);
        self.row = row.line;
        self.lines[self.row].cursor = row.start + at;
    }

    /// The first row a box `height` rows high shows, moved only as far as it takes to keep
    /// the cursor's `row` in view.
    pub fn first_row(&self, row: usize, rows: usize, height: usize) -> usize {
        let least = (row + 1).saturating_sub(height);
        let top = self.scroll.get().min(row).min(rows.saturating_sub(height)).max(least);
        self.scroll.set(top);
        top
    }

    /// Puts the cursor at the letter drawn on (`row`, `cell`) of the text as last drawn;
    /// `extend` selects up to it.
    pub fn click(&mut self, row: usize, cell: usize, extend: bool) {
        self.anchor = if extend { self.anchor.or(Some(self.cursor())) } else { None };
        let width = if self.width.get() == 0 { usize::MAX } else { self.width.get() };
        let (rows, _) = self.layout(width);
        if row < rows.len() {
            self.place(&rows, row, cell);
        } else {
            self.row = self.lines.len() - 1;
            self.lines[self.row].cursor = self.lines[self.row].chars.len();
        }
    }

    /// Selects the word the cursor is in.
    pub fn select_word(&mut self) {
        let line = &mut self.lines[self.row];
        let (start, end) = word_at(&line.chars, line.cursor);
        line.cursor = end;
        self.anchor = Some((self.row, start));
    }

    /// The selection's ends in order, as (line, character); `None` when it is empty.
    fn range(&self) -> Option<((usize, usize), (usize, usize))> {
        let (a, b) = (self.anchor?, self.cursor());
        (a != b).then(|| (a.min(b), a.max(b)))
    }

    /// The selected cells of a row on screen, as (start, end). A selected line end counts
    /// as one cell, so an empty line shows it is selected.
    pub fn selection_cells(&self, row: &VisualRow) -> Option<(usize, usize)> {
        let ((l1, c1), (l2, c2)) = self.range()?;
        if row.line < l1 || row.line > l2 {
            return None;
        }
        let chars: Vec<char> = row.text.chars().collect();
        let in_row = |c: usize| c.saturating_sub(row.start).min(chars.len());
        let from = if row.line == l1 { in_row(c1) } else { 0 };
        let to = if row.line == l2 { in_row(c2) } else { chars.len() };
        let line_end = row.line < l2 && row.start + chars.len() == self.lines[row.line].chars.len();
        let (a, b) = (width::chars_width(&chars[..from]), width::chars_width(&chars[..to]) + usize::from(line_end));
        (a < b).then_some((a, b))
    }

    pub fn text(&self) -> String {
        self.lines.iter().map(TextInput::text).collect::<Vec<_>>().join("\n")
    }

    pub fn lines(&self) -> Vec<String> {
        self.lines.iter().map(TextInput::text).collect()
    }

    /// (row, column) of the cursor.
    pub fn cursor(&self) -> (usize, usize) {
        (self.row, self.lines[self.row].cursor())
    }

    /// Types `s` at the cursor, in place of what is selected.
    pub fn insert_str(&mut self, s: &str) {
        self.delete_selection();
        let mut first = true;
        for part in s.split('\n') {
            if !first {
                self.newline();
            }
            first = false;
            self.lines[self.row].insert_str(part.trim_end_matches('\r'));
        }
    }

    fn newline(&mut self) {
        let line = &mut self.lines[self.row];
        let at = line.cursor;
        let rest: String = line.chars[at..].iter().collect();
        line.chars.truncate(at);
        self.row += 1;
        let mut next = TextInput::new(&rest);
        next.cursor = 0;
        self.lines.insert(self.row, next);
    }

    pub fn on_key(&mut self, key: &Key) -> bool {
        match key.code {
            KeyCode::Enter if !key.mods.ctrl => {
                self.delete_selection();
                self.newline();
            }
            KeyCode::Char(_) if !key.mods.ctrl => {
                self.delete_selection();
                return self.lines[self.row].on_key(key);
            }
            KeyCode::Up | KeyCode::Down if self.width.get() > 0 => {
                self.move_visual(key.code == KeyCode::Up, self.width.get());
            }
            KeyCode::Up | KeyCode::Down => {
                let col = self.lines[self.row].cursor;
                if key.code == KeyCode::Up && self.row > 0 {
                    self.row -= 1;
                } else if key.code == KeyCode::Down && self.row + 1 < self.lines.len() {
                    self.row += 1;
                } else {
                    return true;
                }
                let line = &mut self.lines[self.row];
                line.cursor = width::snap(&line.chars, col.min(line.chars.len()));
            }
            KeyCode::Backspace if self.lines[self.row].cursor == 0 && !key.mods.ctrl => {
                if self.row > 0 {
                    let line = self.lines.remove(self.row);
                    self.row -= 1;
                    let prev = &mut self.lines[self.row];
                    prev.cursor = prev.chars.len();
                    prev.chars.extend(line.chars);
                }
            }
            KeyCode::Delete if self.lines[self.row].cursor == self.lines[self.row].chars.len() => {
                if self.row + 1 < self.lines.len() {
                    let next = self.lines.remove(self.row + 1);
                    self.lines[self.row].chars.extend(next.chars);
                }
            }
            _ => return self.lines[self.row].on_key(key),
        }
        true
    }
}

impl Selectable for TextArea {
    fn selected(&self) -> Option<String> {
        let ((l1, c1), (l2, c2)) = self.range()?;
        let part = |l: usize| {
            let chars = &self.lines[l].chars;
            let from = if l == l1 { c1 } else { 0 };
            let to = if l == l2 { c2 } else { chars.len() };
            chars[from..to].iter().collect::<String>()
        };
        Some((l1..=l2).map(part).collect::<Vec<_>>().join("\n"))
    }

    fn delete_selection(&mut self) -> bool {
        let range = self.range();
        self.anchor = None;
        let Some(((l1, c1), (l2, c2))) = range else { return false };
        let rest = self.lines[l2].chars[c2..].to_vec();
        self.lines.drain(l1 + 1..=l2);
        let line = &mut self.lines[l1];
        line.chars.truncate(c1);
        line.chars.extend(rest);
        line.cursor = c1;
        self.row = l1;
        true
    }

    fn select_all(&mut self) {
        self.anchor = Some((0, 0));
        self.row = self.lines.len() - 1;
        self.lines[self.row].cursor = self.lines[self.row].chars.len();
    }

    fn start_selecting(&mut self) {
        self.anchor = self.anchor.or(Some(self.cursor()));
    }

    fn clear_selection(&mut self) {
        self.anchor = None;
    }

    fn collapse(&mut self, to_start: bool) -> bool {
        let range = self.range();
        self.anchor = None;
        let Some((a, b)) = range else { return false };
        let (row, col) = if to_start { a } else { b };
        self.row = row;
        self.lines[row].cursor = col;
        true
    }

    fn plain_key(&mut self, key: &Key) -> bool {
        self.on_key(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::Mods;

    fn shift(code: KeyCode) -> Key {
        Key { code, mods: Mods { shift: true, ..Mods::default() } }
    }

    #[test]
    fn a_line_selects_copies_cuts_and_replaces() {
        let mut t = TextInput::new("fix the login");
        assert_eq!(t.edit(&Key::ctrl('c')), Edit::NothingSelected);
        for _ in 0..5 {
            t.edit(&shift(KeyCode::Left));
        }
        assert_eq!(t.edit(&Key::ctrl('c')), Edit::Copy("login".into()));
        assert_eq!(t.selection_cells(), Some((8, 13)));
        t.edit(&k(KeyCode::Char('X')));
        assert_eq!(t.text(), "fix the X", "typing replaces it");
        assert_eq!(t.edit(&Key::ctrl('a')), Edit::Done);
        assert_eq!(t.edit(&Key::ctrl('x')), Edit::Copy("fix the X".into()));
        assert_eq!(t.text(), "");
        t.insert_str("one two");
        t.edit(&shift(KeyCode::Home));
        t.insert_str("pasted");
        assert_eq!(t.text(), "pasted", "so does a paste");
        t.edit(&shift(KeyCode::Home));
        t.edit(&k(KeyCode::Left));
        assert_eq!((t.cursor(), t.selected()), (0, None), "an arrow only drops the selection");
        t.click(2, false);
        t.click(4, true);
        assert_eq!(t.selected().as_deref(), Some("st"));
        t.select_word();
        assert_eq!(t.selected().as_deref(), Some("pasted"));
    }

    #[test]
    fn an_area_selects_over_lines() {
        let mut a = TextArea::new("first line\n\nlast line");
        a.set_width(40);
        a.click(0, 6, false);
        a.click(2, 4, true);
        assert_eq!(a.selected().as_deref(), Some("line\n\nlast"));
        let (rows, _) = a.layout(40);
        let cells: Vec<_> = rows.iter().map(|r| a.selection_cells(r)).collect();
        assert_eq!(cells, [Some((6, 11)), Some((0, 1)), Some((0, 4))]);
        assert_eq!(a.edit(&shift(KeyCode::Delete)), Edit::Copy("line\n\nlast".into()));
        assert_eq!((a.text().as_str(), a.cursor()), ("first  line", (0, 6)));
        a.edit(&Key::ctrl('a'));
        a.edit(&k(KeyCode::Enter));
        assert_eq!(a.text(), "\n");
        a.insert_str("b");
        a.edit(&shift(KeyCode::Up));
        a.edit(&k(KeyCode::Backspace));
        assert_eq!(a.text(), "", "from after b up to the first line");
        a.insert_str("c");
        a.click(9, 9, false);
        assert_eq!(a.cursor(), (0, 1), "below the text: its end");
    }

    #[test]
    fn a_box_scrolls_only_when_the_cursor_leaves_it() {
        let mut t = TextInput::new("hello world");
        assert_eq!(t.view(5), ("world".to_string(), 5));
        t.click(8, false);
        assert_eq!(t.view(5), ("world".to_string(), 2), "a click does not move the text");
        t.on_key(&k(KeyCode::Home));
        assert_eq!(t.view(5), ("hello world".to_string(), 0));
        let a = TextArea::new("1\n2\n3\n4\n5");
        assert_eq!((a.first_row(4, 5, 2), a.first_row(3, 5, 2), a.first_row(1, 5, 2)), (3, 3, 1));
        assert_eq!(a.first_row(0, 1, 2), 0);
    }

    fn k(code: KeyCode) -> Key {
        Key::plain(code)
    }

    #[test]
    fn single_line_editing() {
        let mut t = TextInput::new("hello world");
        t.on_key(&Key { code: KeyCode::Backspace, mods: Mods { ctrl: true, ..Mods::default() } });
        let mut u = TextInput::default();
        u.insert_str("shop");
        assert!(u.on_key(&Key::ctrl('u')));
        assert_eq!(u.text(), "", "Ctrl+U clears what is before the cursor");
        assert_eq!(t.text(), "hello ");
        t.on_key(&k(KeyCode::Home));
        t.on_key(&k(KeyCode::Char('¡')));
        assert_eq!(t.text(), "¡hello ");
        assert!(!t.on_key(&Key::ctrl('s')));
    }

    #[test]
    fn long_lines_wrap_at_spaces() {
        let chars: Vec<char> = "the quick brown fox".chars().collect();
        assert_eq!(wrap_points(&chars, 10), [(0, 10), (10, 19)], "'brown fox' fits");
        assert_eq!(wrap_points(&chars, 6), [(0, 4), (4, 10), (10, 16), (16, 19)], "breaks after spaces");
        let word: Vec<char> = "abcdefghij".chars().collect();
        assert_eq!(wrap_points(&word, 4), [(0, 4), (4, 8), (8, 10)], "no space: mid-word");
        assert_eq!(wrap_points(&[], 4), [(0, 0)]);

        let mut a = TextArea::new("the quick brown fox\nend");
        let (rows, cursor) = a.layout(6);
        let texts: Vec<&str> = rows.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(texts, ["the ", "quick ", "brown ", "fox", "end"]);
        assert_eq!(cursor, (4, 3), "at the end of the last line");
        // ↑ moves by rows on screen once the box told its width.
        a.set_width(6);
        a.on_key(&k(KeyCode::Up));
        assert_eq!(a.layout(6).1, (3, 3));
        a.on_key(&k(KeyCode::Up));
        assert_eq!(a.layout(6).1, (2, 3));
        a.insert_str("X");
        assert_eq!(a.text(), "the quick broXwn fox\nend");
        a.set_width(0);
        a.on_key(&k(KeyCode::Down));
        assert_eq!(a.cursor(), (1, 3), "without a width, ↓ goes to the next line");
    }

    #[test]
    fn typing_past_the_edge_wraps_the_cursor() {
        let mut a = TextArea::default();
        a.insert_str("hello world");
        assert_eq!(a.layout(8).1, (1, 5), "'hello ' then 'world'");
    }

    #[test]
    fn bangla_moves_and_deletes_by_letter() {
        // কি (ka + vowel sign i) is one letter of two characters, two cells wide.
        let mut t = TextInput::new("কিছু");
        assert_eq!(t.cursor(), 4);
        t.on_key(&k(KeyCode::Left));
        assert_eq!(t.cursor(), 2, "over ছু, not into it");
        t.on_key(&k(KeyCode::Left));
        assert_eq!(t.cursor(), 0);
        t.on_key(&k(KeyCode::Delete));
        assert_eq!(t.text(), "ছু", "Delete takes the whole letter");
        // Backspace takes the last sign, so a wrong vowel sign can be retyped.
        let mut t = TextInput::new("কি");
        t.on_key(&k(KeyCode::Backspace));
        assert_eq!(t.text(), "ক");
        t.on_key(&k(KeyCode::Char('া')));
        assert_eq!(t.text(), "কা");
        // Outside such scripts a letter with an accent goes whole.
        let mut t = TextInput::new("ne\u{301}");
        t.on_key(&k(KeyCode::Backspace));
        assert_eq!(t.text(), "n");
    }

    #[test]
    fn the_cursor_cell_counts_cells() {
        let t = TextInput::new("আমার সোনার বাংলা");
        assert_eq!(t.view(40), ("আমার সোনার বাংলা".to_string(), 12));
        // A narrow box scrolls by whole letters and keeps the cursor in it.
        let (shown, x) = t.view(5);
        assert!(x <= 5, "{x}");
        assert_eq!(crate::width::width(&shown), x);
        assert_eq!(TextInput::new("hello world").view(5), ("world".to_string(), 5));
    }

    #[test]
    fn bangla_wraps_by_cells_between_letters() {
        let chars: Vec<char> = "কাজ শেষ করো".chars().collect();
        // Cells: কা জ ␠ শে(2) ষ ␠ ক রো(2) = 10 cells in 11 characters.
        assert_eq!(wrap_points(&chars, 10), [(0, 11)], "fits by cells");
        let pieces = wrap_points(&chars, 6);
        let texts: Vec<String> = pieces.iter().map(|(a, b)| chars[*a..*b].iter().collect()).collect();
        assert_eq!(texts, ["কাজ ", "শেষ ", "করো"]);
        let word: Vec<char> = "কিকিকি".chars().collect();
        assert_eq!(wrap_points(&word, 3), [(0, 2), (2, 4), (4, 6)], "never splits কি");
        let mut a = TextArea::new("কাজ শেষ করো");
        assert_eq!(a.layout(6).1, (2, 3), "after করো: 3 cells");
        a.set_width(6);
        a.on_key(&k(KeyCode::Up));
        let (row, col) = a.layout(6).1;
        assert_eq!(row, 1);
        assert!(col <= 3);
        let line: Vec<char> = "কাজ শেষ করো".chars().collect();
        assert!(crate::width::boundaries(&line).contains(&a.cursor().1), "on a letter boundary");
    }

    #[test]
    fn multi_line_editing() {
        let mut a = TextArea::new("first");
        a.on_key(&k(KeyCode::Enter));
        a.insert_str("second\nthird");
        assert_eq!(a.text(), "first\nsecond\nthird");
        a.on_key(&k(KeyCode::Home));
        a.on_key(&k(KeyCode::Backspace));
        assert_eq!(a.text(), "first\nsecondthird");
        a.on_key(&k(KeyCode::Up));
        assert_eq!(a.cursor().0, 0);
    }
}

//! Text fields for dialogs, independent of the UI library: a single line and a multi-line
//! area. Cursor positions count characters, not bytes.

use crate::keys::{Key, KeyCode};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextInput {
    chars: Vec<char>,
    cursor: usize,
}

impl TextInput {
    pub fn new(text: &str) -> Self {
        let chars: Vec<char> = text.chars().collect();
        TextInput { cursor: chars.len(), chars }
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

    pub fn insert_str(&mut self, s: &str) {
        for c in s.chars().filter(|c| !c.is_control()) {
            self.chars.insert(self.cursor, c);
            self.cursor += 1;
        }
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
            KeyCode::Backspace => {
                if self.cursor > 0 {
                    self.cursor -= 1;
                    self.chars.remove(self.cursor);
                }
            }
            KeyCode::Delete => {
                if self.cursor < self.chars.len() {
                    self.chars.remove(self.cursor);
                }
            }
            KeyCode::Left if key.mods.ctrl => self.cursor = word_start(&self.chars, self.cursor),
            KeyCode::Right if key.mods.ctrl => self.cursor = word_end(&self.chars, self.cursor),
            KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Right => self.cursor = (self.cursor + 1).min(self.chars.len()),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.chars.len(),
            _ => return false,
        }
        true
    }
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
    width: std::cell::Cell<usize>,
}

impl Default for TextArea {
    fn default() -> Self {
        TextArea { lines: vec![TextInput::default()], row: 0, width: Default::default() }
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

/// Where a line breaks to fit `width`: after the last space that fits, else mid-word.
/// Pieces as (start, end); always at least one.
pub fn wrap_points(chars: &[char], width: usize) -> Vec<(usize, usize)> {
    let width = width.max(1);
    let mut out = Vec::new();
    let mut start = 0;
    while chars.len() - start > width {
        let limit = start + width;
        let end = (start + 1..=limit).rev().find(|&i| chars[i - 1] == ' ').unwrap_or(limit);
        out.push((start, end));
        start = end;
    }
    out.push((start, chars.len()));
    out
}

impl TextArea {
    pub fn new(text: &str) -> Self {
        let lines: Vec<TextInput> = text.split('\n').map(|l| TextInput::new(l.trim_end_matches('\r'))).collect();
        let row = lines.len() - 1;
        TextArea { lines, row, width: Default::default() }
    }

    /// The width the box wraps at; the drawing code tells it each time it draws.
    pub fn set_width(&self, width: usize) {
        self.width.set(width);
    }

    /// The rows on screen at `width`, and the cursor's (row, column) among them.
    pub fn layout(&self, width: usize) -> (Vec<VisualRow>, (usize, usize)) {
        let mut rows = Vec::new();
        let mut cursor = (0, 0);
        for (i, line) in self.lines.iter().enumerate() {
            let pieces = wrap_points(&line.chars, width);
            let last = pieces.len() - 1;
            for (k, (start, end)) in pieces.into_iter().enumerate() {
                // The cursor sits on the piece it is in; at a break, on the next one.
                if i == self.row && line.cursor >= start && (line.cursor < end || k == last) {
                    cursor = (rows.len(), line.cursor - start);
                }
                rows.push(VisualRow { line: i, start, text: line.chars[start..end].iter().collect() });
            }
        }
        (rows, cursor)
    }

    /// ↑↓ by rows on screen: the same column on the row above or below. False at the
    /// first or last row.
    fn move_visual(&mut self, up: bool, width: usize) -> bool {
        let (rows, (r, col)) = self.layout(width);
        let target = if up { r.checked_sub(1) } else { Some(r + 1).filter(|t| *t < rows.len()) };
        let Some(t) = target else { return false };
        let row = &rows[t];
        let len = row.text.chars().count();
        // Not past the piece's end, unless it is the line's last piece.
        let last_piece = rows.get(t + 1).is_none_or(|n| n.line != row.line);
        let max = if last_piece { len } else { len.saturating_sub(1) };
        self.row = row.line;
        self.lines[self.row].cursor = row.start + col.min(max);
        true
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

    pub fn insert_str(&mut self, s: &str) {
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
            KeyCode::Enter if !key.mods.ctrl => self.newline(),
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
                line.cursor = col.min(line.chars.len());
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::Mods;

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

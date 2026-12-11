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
        if key.mods.ctrl && !matches!(key.code, KeyCode::Left | KeyCode::Right | KeyCode::Backspace) {
            return false;
        }
        match key.code {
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

/// Several lines of text, for a task's story.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextArea {
    lines: Vec<TextInput>,
    row: usize,
}

impl Default for TextArea {
    fn default() -> Self {
        TextArea { lines: vec![TextInput::default()], row: 0 }
    }
}

impl TextArea {
    pub fn new(text: &str) -> Self {
        let lines: Vec<TextInput> = text.split('\n').map(|l| TextInput::new(l.trim_end_matches('\r'))).collect();
        let row = lines.len() - 1;
        TextArea { lines, row }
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
        assert_eq!(t.text(), "hello ");
        t.on_key(&k(KeyCode::Home));
        t.on_key(&k(KeyCode::Char('¡')));
        assert_eq!(t.text(), "¡hello ");
        assert!(!t.on_key(&Key::ctrl('s')));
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

//! Keys, independent of the UI library. The TUI converts crossterm events into these; a
//! GPUI app would convert its own. Then the same code decides what they do.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyCode {
    Char(char),
    Enter,
    Tab,
    BackTab,
    Backspace,
    Esc,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    Delete,
    F(u8),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Key {
    pub code: KeyCode,
    pub mods: Mods,
}

impl Key {
    pub fn plain(code: KeyCode) -> Self {
        Key { code, mods: Mods::default() }
    }

    pub fn ctrl(c: char) -> Self {
        Key { code: KeyCode::Char(c), mods: Mods { ctrl: true, ..Mods::default() } }
    }

    /// The key that leaves the live agent window (PLAN.md, section 7: `Ctrl+]`).
    pub fn is_leave_terminal(&self) -> bool {
        self.mods.ctrl && matches!(self.code, KeyCode::Char(']') | KeyCode::Char('5'))
    }
}

/// The bytes a terminal sends for a key, as an xterm does. `None` for keys with no
/// standard encoding.
pub fn terminal_bytes(key: &Key, application_cursor: bool) -> Option<String> {
    let Mods { ctrl, alt, shift } = key.mods;
    let csi_mod = 1 + (shift as u8) + 2 * (alt as u8) + 4 * (ctrl as u8);
    let arrow = |c: char| {
        if csi_mod > 1 {
            format!("\x1b[1;{csi_mod}{c}")
        } else if application_cursor {
            format!("\x1bO{c}")
        } else {
            format!("\x1b[{c}")
        }
    };
    let tilde = |n: u8| {
        if csi_mod > 1 {
            format!("\x1b[{n};{csi_mod}~")
        } else {
            format!("\x1b[{n}~")
        }
    };
    let s = match key.code {
        KeyCode::Char(c) => {
            let mut s = String::new();
            if alt {
                s.push('\x1b');
            }
            if ctrl {
                s.push(control_char(c)?);
            } else {
                s.push(c);
            }
            s
        }
        KeyCode::Enter => if alt { "\x1b\r".into() } else { "\r".into() },
        KeyCode::Tab => "\t".into(),
        KeyCode::BackTab => "\x1b[Z".into(),
        KeyCode::Backspace => if alt { "\x1b\x7f".into() } else { "\x7f".into() },
        KeyCode::Esc => "\x1b".into(),
        KeyCode::Up => arrow('A'),
        KeyCode::Down => arrow('B'),
        KeyCode::Right => arrow('C'),
        KeyCode::Left => arrow('D'),
        KeyCode::Home => arrow('H'),
        KeyCode::End => arrow('F'),
        KeyCode::Insert => tilde(2),
        KeyCode::Delete => tilde(3),
        KeyCode::PageUp => tilde(5),
        KeyCode::PageDown => tilde(6),
        KeyCode::F(n @ 1..=4) => format!("\x1bO{}", (b'P' + n - 1) as char),
        KeyCode::F(n) => {
            let code = match n {
                5 => 15,
                6 => 17,
                7 => 18,
                8 => 19,
                9 => 20,
                10 => 21,
                11 => 23,
                12 => 24,
                _ => return None,
            };
            tilde(code)
        }
    };
    Some(s)
}

fn control_char(c: char) -> Option<char> {
    let c = c.to_ascii_lowercase();
    match c {
        'a'..='z' => Some(((c as u8) - b'a' + 1) as char),
        ' ' | '2' | '@' => Some('\0'),
        '[' | '3' => Some('\x1b'),
        '\\' | '4' => Some('\x1c'),
        ']' | '5' => Some('\x1d'),
        '^' | '6' => Some('\x1e'),
        '_' | '7' | '/' => Some('\x1f'),
        '8' | '?' => Some('\x7f'),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_like_xterm() {
        assert_eq!(terminal_bytes(&Key::plain(KeyCode::Char('a')), false).unwrap(), "a");
        assert_eq!(terminal_bytes(&Key::ctrl('c'), false).unwrap(), "\x03");
        assert_eq!(terminal_bytes(&Key::plain(KeyCode::Up), false).unwrap(), "\x1b[A");
        assert_eq!(terminal_bytes(&Key::plain(KeyCode::Up), true).unwrap(), "\x1bOA");
        let shift_tab = Key::plain(KeyCode::BackTab);
        assert_eq!(terminal_bytes(&shift_tab, false).unwrap(), "\x1b[Z");
        let ctrl_left = Key { code: KeyCode::Left, mods: Mods { ctrl: true, ..Mods::default() } };
        assert_eq!(terminal_bytes(&ctrl_left, false).unwrap(), "\x1b[1;5D");
        assert_eq!(terminal_bytes(&Key::plain(KeyCode::F(5)), false).unwrap(), "\x1b[15~");
        let alt_x = Key { code: KeyCode::Char('x'), mods: Mods { alt: true, ..Mods::default() } };
        assert_eq!(terminal_bytes(&alt_x, false).unwrap(), "\x1bx");
    }

    #[test]
    fn leave_key() {
        assert!(Key::ctrl(']').is_leave_terminal());
        assert!(!Key::plain(KeyCode::Char(']')).is_leave_terminal());
    }
}

//! The mouse, independent of the UI library. The front end knows what it drew where, so
//! it turns a click into a [`Target`] (what was under the pointer); [`crate::app::App`]
//! decides what that does, as it does for keys.

use tasktrail_proto::{MouseMode, TermModes};
use tasktrail_resolver::Pane;

use crate::keys::{Key, KeyCode, Mods};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseKind {
    /// The left button went down.
    Down,
    /// The pointer moved with the left button down.
    Drag,
    /// The left button came up.
    Up,
    ScrollUp,
    ScrollDown,
    /// The right button went down (copies a selection in the task view, 29.4).
    RightDown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mouse {
    pub kind: MouseKind,
    pub target: Target,
    /// The second press of a double click.
    pub double: bool,
    /// The third press of a triple click.
    pub triple: bool,
}

impl Mouse {
    pub fn new(kind: MouseKind, target: Target) -> Self {
        Mouse { kind, target, double: false, triple: false }
    }

    pub fn click(target: Target) -> Self {
        Mouse::new(MouseKind::Down, target)
    }

    pub fn double_click(target: Target) -> Self {
        Mouse { kind: MouseKind::Down, target, double: true, triple: false }
    }

    pub fn triple_click(target: Target) -> Self {
        Mouse { kind: MouseKind::Down, target, double: false, triple: true }
    }
}

/// The `step` of the first checkbox of a row that has several.
pub const CELL: i8 = 10;

/// What is under the pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// A key chip or a button: clicking it presses the key.
    Key(Key),
    /// The message in the bottom bar: clicking clears it.
    Message,
    /// "◆ TaskTrail" in the top bar: back to the board.
    Home,
    /// The "waiting for you" count in the top bar: the agent sessions.
    Sessions,
    /// A board column, away from its cards.
    Column(usize),
    /// A card on the board: its column and row.
    Card { col: usize, row: usize },
    /// A button on a card's tile: selects the card, then presses the key.
    CardKey { col: usize, row: usize, key: Key },
    /// A column's minimize button, or a minimized column (which it opens).
    Minimize(usize),
    /// The agent named in a column's title: what `@` does there.
    BoardAgent(usize),
    /// A row of the list the screen or the dialog shows.
    Row(usize),
    /// A tab of the screen or the dialog.
    Tab(usize),
    /// A field of a form; `step` is -1 or 1 on its ‹ › arrows. On the settings screen's
    /// Rules tab, a row's choice; `step` 0 there is its checkbox, and from [`CELL`] on the
    /// checkboxes of a file in the access list.
    Field { index: usize, step: i8 },
    /// One of the agents on the Rules tab, by its place in the row of chips.
    Agent(usize),
    /// Inside a dialog, on nothing that acts.
    Dialog,
    /// Outside the open dialog: closes it when it holds no typed text.
    Outside,
    /// The resolver's files, and its panels.
    ResolverFile(usize),
    ResolverPane(Pane),
    /// The live agent window, at this cell.
    Terminal { col: u16, row: u16 },
    /// The task view's text, at this row and column of the text area. While a drag that
    /// started in the text goes on, `row` can be above (-1) or below the area: it scrolls.
    Text { row: i16, col: u16 },
    /// The text of a form's field: the row and the cell of the whole text, scrolled-off
    /// parts included. Only where the form selects text with the mouse.
    Typed { index: usize, row: usize, col: usize },
}

/// The keys a hint chip's label stands for, with where each is in the label (char
/// offset, width): `Enter` is one key, `n/p` and `[ ]` are two, `←→↑↓` four.
/// Labels that name no key (`1–4`, `type`) give none.
pub fn chip_keys(label: &str) -> Vec<(usize, usize, Key)> {
    if let Some(key) = parse_key(label) {
        return vec![(0, label.chars().count(), key)];
    }
    let (mods, rest, skip) = match label.split_once('+') {
        Some(("Shift", rest)) => (Mods { shift: true, ..Mods::default() }, rest, "Shift+".len()),
        Some(("Ctrl", rest)) => (Mods { ctrl: true, ..Mods::default() }, rest, "Ctrl+".len()),
        _ => (Mods::default(), label, 0),
    };
    let mut out = Vec::new();
    let mut at = skip;
    for part in rest.split(['/', ' ']) {
        let len = part.chars().count();
        if let Some(key) = parse_key(part) {
            out.push((at, len, Key { mods: Mods { ctrl: mods.ctrl || key.mods.ctrl, ..mods }, ..key }));
        } else if len > 1 && part.chars().all(|c| arrow(c).is_some()) {
            for (i, c) in part.chars().enumerate() {
                out.push((at + i, 1, Key { code: arrow(c).expect("checked"), mods }));
            }
        }
        at += len + 1;
    }
    out
}

fn arrow(c: char) -> Option<KeyCode> {
    match c {
        '←' => Some(KeyCode::Left),
        '→' => Some(KeyCode::Right),
        '↑' => Some(KeyCode::Up),
        '↓' => Some(KeyCode::Down),
        _ => None,
    }
}

/// One key by the name the hints use for it.
pub fn parse_key(name: &str) -> Option<Key> {
    let code = match name {
        "Enter" | "⏎" => KeyCode::Enter,
        "Esc" => KeyCode::Esc,
        "Tab" => KeyCode::Tab,
        "Shift+Tab" => KeyCode::BackTab,
        "Space" => KeyCode::Char(' '),
        "Backspace" => KeyCode::Backspace,
        "Delete" | "Del" => KeyCode::Delete,
        "Home" => KeyCode::Home,
        "End" => KeyCode::End,
        "PgUp" | "PageUp" => KeyCode::PageUp,
        "PgDn" | "PageDown" => KeyCode::PageDown,
        _ => {
            if let Some(n) = name.strip_prefix('F').and_then(|n| n.parse::<u8>().ok()).filter(|n| (1..=12).contains(n)) {
                KeyCode::F(n)
            } else if let Some(c) = name.strip_prefix("Ctrl+").and_then(single) {
                return Some(Key::ctrl(c.to_ascii_lowercase()));
            } else {
                let c = single(name)?;
                arrow(c).unwrap_or(KeyCode::Char(c))
            }
        }
    };
    Some(Key::plain(code))
}

fn single(s: &str) -> Option<char> {
    let mut chars = s.chars();
    let c = chars.next()?;
    chars.next().is_none().then_some(c)
}

/// The bytes a terminal sends for a mouse event at cell (`col`, `row`), as xterm does, if
/// the program asked for this kind of event.
pub fn terminal_mouse(kind: MouseKind, col: u16, row: u16, modes: TermModes) -> Option<String> {
    let wanted = match kind {
        MouseKind::Down | MouseKind::ScrollUp | MouseKind::ScrollDown => modes.mouse != MouseMode::Off,
        MouseKind::Up => matches!(modes.mouse, MouseMode::PressRelease | MouseMode::Drag | MouseMode::Motion),
        MouseKind::Drag => matches!(modes.mouse, MouseMode::Drag | MouseMode::Motion),
        MouseKind::RightDown => false,
    };
    if !wanted {
        return None;
    }
    let button: u16 = match kind {
        MouseKind::Down => 0,
        MouseKind::Drag => 32,
        MouseKind::Up if modes.sgr_mouse => 0,
        MouseKind::Up => 3,
        MouseKind::ScrollUp => 64,
        MouseKind::ScrollDown => 65,
        MouseKind::RightDown => 2,
    };
    let (x, y) = (col + 1, row + 1);
    if modes.sgr_mouse {
        let end = if kind == MouseKind::Up { 'm' } else { 'M' };
        return Some(format!("\x1b[<{button};{x};{y}{end}"));
    }
    // The old encoding: one byte each, so only the first 223 cells can be reported.
    let byte = |n: u16| char::from_u32(u32::from(32 + n)).filter(|_| n <= 223);
    Some(format!("\x1b[M{}{}{}", byte(button)?, byte(x)?, byte(y)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(label: &str) -> Vec<(usize, usize, KeyCode)> {
        chip_keys(label).into_iter().map(|(at, w, k)| (at, w, k.code)).collect()
    }

    #[test]
    fn reads_the_keys_hint_chips_name() {
        assert_eq!(keys("Enter"), [(0, 5, KeyCode::Enter)]);
        assert_eq!(keys("n"), [(0, 1, KeyCode::Char('n'))]);
        assert_eq!(keys("?"), [(0, 1, KeyCode::Char('?'))]);
        assert_eq!(keys("n/p"), [(0, 1, KeyCode::Char('n')), (2, 1, KeyCode::Char('p'))]);
        assert_eq!(keys("[ ]"), [(0, 1, KeyCode::Char('[')), (2, 1, KeyCode::Char(']'))]);
        assert_eq!(keys("←→↑↓").len(), 4);
        assert_eq!(keys("↑↓"), [(0, 1, KeyCode::Up), (1, 1, KeyCode::Down)]);
        assert_eq!(keys("1–4"), []);
        assert_eq!(chip_keys("Ctrl+S")[0].2, Key::ctrl('s'));
        assert_eq!(chip_keys("Ctrl+]")[0].2, Key::ctrl(']'));
        let shift = chip_keys("Shift+←→");
        assert_eq!(shift.len(), 2);
        assert!(shift.iter().all(|(_, _, k)| k.mods.shift));
        assert_eq!(shift[0].0, 6);
        assert_eq!(keys("F5"), [(0, 2, KeyCode::F(5))]);
    }

    #[test]
    fn encodes_mouse_reports_like_xterm() {
        let off = TermModes::default();
        assert_eq!(terminal_mouse(MouseKind::Down, 0, 0, off), None);
        let sgr = TermModes { mouse: MouseMode::Drag, sgr_mouse: true, alt_screen: true };
        assert_eq!(terminal_mouse(MouseKind::Down, 4, 2, sgr).unwrap(), "\x1b[<0;5;3M");
        assert_eq!(terminal_mouse(MouseKind::Up, 4, 2, sgr).unwrap(), "\x1b[<0;5;3m");
        assert_eq!(terminal_mouse(MouseKind::ScrollDown, 0, 0, sgr).unwrap(), "\x1b[<65;1;1M");
        let press = TermModes { mouse: MouseMode::Press, ..TermModes::default() };
        assert_eq!(terminal_mouse(MouseKind::Down, 0, 0, press).unwrap(), "\x1b[M !!");
        assert_eq!(terminal_mouse(MouseKind::Up, 0, 0, press), None, "press-only mode");
        assert_eq!(terminal_mouse(MouseKind::Down, 300, 0, press), None, "too far for the old encoding");
    }
}

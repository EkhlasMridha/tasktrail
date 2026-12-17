//! crossterm key and mouse events → the UI-free input of `tasktrail-client`.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode as CtCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use tasktrail_client::keys::{Key, KeyCode, Mods};
use tasktrail_client::mouse::{Mouse, MouseKind, Target};

use ratatui::layout::Rect;

use crate::hits::Hits;

pub fn key(ev: KeyEvent) -> Option<Key> {
    if ev.kind == KeyEventKind::Release {
        return None;
    }
    let code = match ev.code {
        CtCode::Char(c) => KeyCode::Char(c),
        CtCode::Enter => KeyCode::Enter,
        CtCode::Tab => KeyCode::Tab,
        CtCode::BackTab => KeyCode::BackTab,
        CtCode::Backspace => KeyCode::Backspace,
        CtCode::Esc => KeyCode::Esc,
        CtCode::Up => KeyCode::Up,
        CtCode::Down => KeyCode::Down,
        CtCode::Left => KeyCode::Left,
        CtCode::Right => KeyCode::Right,
        CtCode::Home => KeyCode::Home,
        CtCode::End => KeyCode::End,
        CtCode::PageUp => KeyCode::PageUp,
        CtCode::PageDown => KeyCode::PageDown,
        CtCode::Insert => KeyCode::Insert,
        CtCode::Delete => KeyCode::Delete,
        CtCode::F(n) => KeyCode::F(n),
        _ => return None,
    };
    let m = ev.modifiers;
    let mods = Mods {
        ctrl: m.contains(KeyModifiers::CONTROL),
        alt: m.contains(KeyModifiers::ALT),
        // Shift is already in the character itself.
        shift: m.contains(KeyModifiers::SHIFT) && !matches!(code, KeyCode::Char(_)),
    };
    Some(Key { code, mods })
}

/// Turns crossterm mouse events into the app's, with what was under the pointer, and
/// tells double clicks apart.
#[derive(Debug, Default)]
pub struct Clicks {
    /// The last press: where, when, and how many came in a row (1 to 3).
    last: Option<(u16, u16, Instant, u8)>,
    /// The task view's text area, while a drag that started in it goes on (29.4).
    text_drag: Option<Rect>,
}

/// Two presses on the same cell this close together are a double click.
const DOUBLE_CLICK: Duration = Duration::from_millis(400);

impl Clicks {
    pub fn mouse(&mut self, ev: MouseEvent, hits: &Hits, now: Instant) -> Option<Mouse> {
        let kind = match ev.kind {
            MouseEventKind::Down(MouseButton::Left) => MouseKind::Down,
            MouseEventKind::Down(MouseButton::Right) => MouseKind::RightDown,
            MouseEventKind::Drag(MouseButton::Left) => MouseKind::Drag,
            MouseEventKind::Up(MouseButton::Left) => MouseKind::Up,
            MouseEventKind::ScrollUp => MouseKind::ScrollUp,
            MouseEventKind::ScrollDown => MouseKind::ScrollDown,
            _ => return None,
        };
        let (x, y) = (ev.column, ev.row);
        // A drag that started in the text keeps going past its edges, so it can scroll.
        if let (Some(rect), MouseKind::Drag | MouseKind::Up) = (self.text_drag, kind) {
            if kind == MouseKind::Up {
                self.text_drag = None;
            }
            let row = (i32::from(y) - i32::from(rect.y)).clamp(-1, i32::from(rect.height)) as i16;
            let col = x.saturating_sub(rect.x).min(rect.width.saturating_sub(1));
            return Some(Mouse::new(kind, Target::Text { row, col }));
        }
        let (rect, target) = hits.at(x, y)?;
        // The live window wants the cell under the pointer; so does the task view's text.
        let target = match target {
            Target::Terminal { .. } => Target::Terminal { col: x - rect.x, row: y - rect.y },
            Target::Text { .. } => Target::Text { row: (y - rect.y) as i16, col: x - rect.x },
            t => t,
        };
        let (mut double, mut triple) = (false, false);
        if kind == MouseKind::Down {
            let count = match self.last {
                Some((lx, ly, at, n)) if (lx, ly) == (x, y) && now.duration_since(at) <= DOUBLE_CLICK && n < 3 => n + 1,
                _ => 1,
            };
            double = count == 2;
            // A third press is a triple click in the task view's text; elsewhere it starts
            // over rather than making another double click.
            triple = count == 3 && matches!(target, Target::Text { .. });
            self.last = if count == 3 || (count == 2 && !matches!(target, Target::Text { .. })) { None } else { Some((x, y, now, count)) };
            self.text_drag = matches!(target, Target::Text { .. }).then_some(rect);
        }
        Some(Mouse { kind, target, double, triple })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyModifiers;
    use ratatui::layout::Rect;

    fn ev(kind: MouseEventKind, x: u16, y: u16) -> MouseEvent {
        MouseEvent { kind, column: x, row: y, modifiers: KeyModifiers::NONE }
    }

    #[test]
    fn finds_targets_and_double_clicks() {
        let mut hits = Hits::default();
        hits.add(Rect::new(0, 0, 10, 5), Target::Row(1));
        hits.add(Rect::new(10, 0, 10, 5), Target::Terminal { col: 0, row: 0 });
        let mut c = Clicks::default();
        let t0 = Instant::now();
        let down = MouseEventKind::Down(MouseButton::Left);
        let first = c.mouse(ev(down, 2, 2), &hits, t0).unwrap();
        assert_eq!((first.target, first.double), (Target::Row(1), false));
        assert!(c.mouse(ev(down, 2, 2), &hits, t0 + Duration::from_millis(200)).unwrap().double);
        assert!(!c.mouse(ev(down, 2, 2), &hits, t0 + Duration::from_millis(300)).unwrap().double, "a third press starts over");
        assert!(!c.mouse(ev(down, 2, 2), &hits, t0 + Duration::from_secs(2)).unwrap().double, "too slow");
        assert_eq!(c.mouse(ev(down, 13, 4), &hits, t0).unwrap().target, Target::Terminal { col: 3, row: 4 });
        assert!(c.mouse(ev(down, 50, 50), &hits, t0).is_none(), "nothing there");
        assert!(c.mouse(ev(MouseEventKind::Moved, 2, 2), &hits, t0).is_none());
    }
}

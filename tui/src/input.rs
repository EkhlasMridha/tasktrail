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
    /// The same for a form's field, with the text position its first cell showed at the
    /// press: the field may scroll while the drag goes on.
    typed_drag: Option<(Rect, Target)>,
}

/// The place in a field's text under the cell (`x`, `y`), the nearest one when outside.
fn typed_at(rect: Rect, first: Target, x: u16, y: u16) -> Target {
    let Target::Typed { index, row, col } = first else { return first };
    let along = |first: usize, at: u16, start: u16, len: u16| (first as i64 + (i64::from(at) - i64::from(start)).clamp(-1, i64::from(len))).max(0) as usize;
    Target::Typed { index, row: along(row, y, rect.y, rect.height), col: along(col, x, rect.x, rect.width) }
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
        if let (Some((rect, first)), MouseKind::Drag | MouseKind::Up) = (self.typed_drag, kind) {
            if kind == MouseKind::Up {
                self.typed_drag = None;
            }
            return Some(Mouse::new(kind, typed_at(rect, first, x, y)));
        }
        let (rect, target) = hits.at(x, y)?;
        let typed = matches!(target, Target::Typed { .. });
        if typed && matches!(kind, MouseKind::Drag | MouseKind::Up) {
            // The drag started somewhere else.
            return None;
        }
        if kind == MouseKind::Down {
            self.typed_drag = typed.then_some((rect, target));
        }
        // The live window wants the cell under the pointer; so does the task view's text.
        let target = match target {
            Target::Terminal { .. } => Target::Terminal { col: x - rect.x, row: y - rect.y },
            Target::Text { .. } => Target::Text { row: (y - rect.y) as i16, col: x - rect.x },
            t => typed_at(rect, t, x, y),
        };
        let text = typed || matches!(target, Target::Text { .. });
        let (mut double, mut triple) = (false, false);
        if kind == MouseKind::Down {
            let count = match self.last {
                Some((lx, ly, at, n)) if (lx, ly) == (x, y) && now.duration_since(at) <= DOUBLE_CLICK && n < 3 => n + 1,
                _ => 1,
            };
            double = count == 2;
            // A third press is a triple click in the task view's text and in fields; elsewhere it starts
            // over rather than making another double click.
            triple = count == 3 && text;
            self.last = if count == 3 || (count == 2 && !text) { None } else { Some((x, y, now, count)) };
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
    fn a_drag_in_a_field_stays_with_it() {
        let mut hits = Hits::default();
        // A field scrolled by 20 cells.
        hits.add(Rect::new(5, 3, 10, 1), Target::Typed { index: 0, row: 0, col: 20 });
        let mut c = Clicks::default();
        let t0 = Instant::now();
        let at = |c: &mut Clicks, kind, x, y| c.mouse(ev(kind, x, y), &hits, t0).map(|m| m.target);
        let left = MouseButton::Left;
        let typed = |row, col| Some(Target::Typed { index: 0, row, col });
        assert_eq!(at(&mut c, MouseEventKind::Drag(left), 7, 3), None, "started elsewhere");
        assert_eq!(at(&mut c, MouseEventKind::Down(left), 7, 3), typed(0, 22));
        assert_eq!(at(&mut c, MouseEventKind::Drag(left), 0, 9), typed(1, 19), "one past the edge");
        assert_eq!(at(&mut c, MouseEventKind::Up(left), 9, 3), typed(0, 24));
        assert_eq!(at(&mut c, MouseEventKind::Drag(left), 9, 3), None);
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

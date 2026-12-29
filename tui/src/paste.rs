//! Pasting on Windows. crossterm reads the console's key records there and never reports a
//! paste: the text arrives as one key after another, line breaks as Enter. The
//! console drops the terminal's paste marks (`ESC [200~` … `ESC [201~`), or passes them on
//! as keys too. Taken as typed, a line break would save a form and a mark's Esc close it. So keys that
//! arrive together are read as one batch, and [`events`] finds the pastes in it.

use std::time::Duration;

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

const START: &str = "[200~";
const END: &str = "[201~";
/// How long the rest of a paste may take to come, once a second key came right behind the
/// first; and inside the paste marks, where more is sure to come.
const NEXT: Duration = Duration::from_millis(20);
const NEXT_MARKED: Duration = Duration::from_millis(250);

fn pressed(ev: &Event) -> Option<&KeyEvent> {
    match ev {
        Event::Key(k) if k.kind != KeyEventKind::Release => Some(k),
        _ => None,
    }
}

/// Waits for an event, and takes the keys that came together with it.
pub fn read() -> std::io::Result<Vec<Event>> {
    let mut batch = vec![event::read()?];
    if !cfg!(windows) || !matches!(batch[0], Event::Key(_)) {
        return Ok(batch);
    }
    let mut presses = usize::from(pressed(&batch[0]).is_some());
    let mut marked = false;
    // The last characters pressed, to see the marks go by.
    let mut tail = String::new();
    loop {
        let wait = match (marked, presses) {
            (true, _) => NEXT_MARKED,
            (_, 0 | 1) => Duration::ZERO,
            _ => NEXT,
        };
        if !event::poll(wait)? {
            return Ok(batch);
        }
        let ev = event::read()?;
        if let Some(k) = pressed(&ev) {
            presses += 1;
            if let KeyCode::Char(c) = k.code {
                tail.push(c);
                if tail.chars().count() > START.len() {
                    tail.remove(0);
                }
                marked = (marked || tail == START) && tail != END;
            } else {
                tail.clear();
            }
        }
        let other = !matches!(ev, Event::Key(_));
        batch.push(ev);
        if other && !marked {
            return Ok(batch);
        }
    }
}

/// The character a pasted key stands for; `None` for keys that are no text.
fn typed(k: &KeyEvent) -> Option<char> {
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    let alt = k.modifiers.contains(KeyModifiers::ALT);
    match k.code {
        KeyCode::Enter if ctrl => Some('\n'),
        KeyCode::Enter => Some('\r'),
        KeyCode::Tab => Some('\t'),
        KeyCode::Char('j' | 'J') if ctrl && !alt => Some('\n'),
        // Ctrl and Alt together are AltGr, which types characters.
        KeyCode::Char(c) if ctrl == alt => Some(c),
        _ => None,
    }
}

/// Whether the presses at the start of `keys` spell Esc and `mark`.
fn is_mark(keys: &[(usize, KeyEvent)], mark: &str) -> bool {
    keys.len() > mark.len()
        && keys[0].1.code == KeyCode::Esc
        && mark.chars().zip(&keys[1..]).all(|(c, (_, k))| k.code == KeyCode::Char(c))
}

/// The batch with its pastes as [`Event::Paste`]. `field`: a text field is open, so keys
/// that came at once and hold a line break or a tab are a paste even without the marks.
pub fn events(batch: Vec<Event>, field: bool) -> Vec<Event> {
    if batch.len() < 2 {
        return batch;
    }
    let keys: Vec<(usize, KeyEvent)> = batch.iter().enumerate().filter_map(|(i, e)| pressed(e).map(|k| (i, *k))).collect();
    // The pastes: the first and last event of each, and its text.
    let mut pastes: Vec<(usize, usize, String)> = Vec::new();
    let mark = START.len() + 1;
    let mut i = 0;
    while i < keys.len() {
        if is_mark(&keys[i..], START) {
            let from = i + mark;
            let end = (from..keys.len()).find(|e| is_mark(&keys[*e..], END));
            let text = keys[from..end.unwrap_or(keys.len())].iter().filter_map(|(_, k)| typed(k)).collect();
            let next = end.map_or(keys.len(), |e| e + mark);
            pastes.push((keys[i].0, keys[next - 1].0, text));
            i = next;
            continue;
        }
        let text: String = keys[i..].iter().map_while(|(_, k)| typed(k)).collect();
        let len = text.chars().count();
        let breaks = text.chars().filter(|c| c.is_control()).count();
        if field && breaks > 0 && len - breaks >= 2 {
            pastes.push((keys[i].0, keys[i + len - 1].0, text));
        }
        i += len.max(1);
    }
    let mut pastes = pastes.into_iter().peekable();
    let mut out = Vec::new();
    for (i, ev) in batch.into_iter().enumerate() {
        match pastes.peek() {
            Some((from, to, _)) if (*from..=*to).contains(&i) => {
                if i == *to {
                    out.extend(pastes.next().map(|(_, _, text)| Event::Paste(text)));
                } else if !matches!(ev, Event::Key(_)) {
                    out.push(ev);
                }
            }
            _ => out.push(ev),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The press and release records a console makes of `text`.
    fn keys(text: &str) -> Vec<Event> {
        text.chars()
            .flat_map(|c| {
                let code = match c {
                    '\r' => KeyCode::Enter,
                    '\t' => KeyCode::Tab,
                    '\x1b' => KeyCode::Esc,
                    c => KeyCode::Char(c),
                };
                [KeyEventKind::Press, KeyEventKind::Release].map(|kind| Event::Key(KeyEvent::new_with_kind(code, KeyModifiers::NONE, kind)))
            })
            .collect()
    }

    fn pastes(events: &[Event]) -> Vec<&str> {
        events.iter().filter_map(|e| if let Event::Paste(t) = e { Some(t.as_str()) } else { None }).collect()
    }

    #[test]
    fn a_marked_paste_is_one_event() {
        let out = events(keys("a\x1b[200~one\r\ttwo\x1b[201~b"), false);
        assert_eq!(pastes(&out), ["one\r\ttwo"]);
        assert_eq!(out.iter().filter(|e| pressed(e).is_some()).count(), 2, "the keys around it stay keys: {out:?}");
        assert_eq!(pastes(&events(keys("\x1b[200~cut off"), false)), ["cut off"]);
    }

    #[test]
    fn lines_that_come_at_once_are_a_paste_in_a_field() {
        assert_eq!(pastes(&events(keys("one\rtwo"), true)), ["one\rtwo"]);
        assert!(pastes(&events(keys("one\rtwo"), false)).is_empty(), "no field: keys");
        assert!(pastes(&events(keys("one two"), true)).is_empty(), "typing it does the same");
        assert!(pastes(&events(keys("x\r"), true)).is_empty(), "a letter and Enter");
        assert!(pastes(&events(keys("\x1b"), true)).is_empty());
    }
}

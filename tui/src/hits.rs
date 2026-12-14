//! Where the last frame drew what can be clicked: drawing fills a [`Hits`], and a mouse
//! event looks up the [`Target`] under the pointer in it.

use ratatui::layout::{Alignment, Rect};
use ratatui::style::Color;
use ratatui::text::Line;
use tasktrail_client::mouse::{chip_keys, Target};

#[derive(Debug, Default, Clone)]
pub struct Hits {
    /// Drawn later means on top: lookups go from the end.
    regions: Vec<(Rect, Target)>,
}

impl Hits {
    pub fn add(&mut self, rect: Rect, target: Target) {
        if rect.width > 0 && rect.height > 0 {
            self.regions.push((rect, target));
        }
    }

    /// The topmost target at a cell, with the rectangle it was drawn in.
    pub fn at(&self, x: u16, y: u16) -> Option<(Rect, Target)> {
        self.regions.iter().rev().find(|(r, _)| x >= r.x && x < r.right() && y >= r.y && y < r.bottom()).copied()
    }

    /// One row per item of a list drawn in `inner` that starts at item `offset`.
    pub fn rows(&mut self, inner: Rect, offset: usize, len: usize, target: impl Fn(usize) -> Target) {
        for (y, i) in (offset..len).take(inner.height as usize).enumerate() {
            self.add(Rect { y: inner.y + y as u16, height: 1, ..inner }, target(i));
        }
    }

    /// Row `line` of `inner`, if it is shown.
    pub fn line(&mut self, inner: Rect, line: usize, target: Target) {
        if line < inner.height as usize {
            self.add(Rect { y: inner.y + line as u16, height: 1, ..inner }, target);
        }
    }

    /// The key chips (spans with `chip_bg` behind them) of a line drawn on the first row
    /// of `area`: each key in a chip presses that key.
    pub fn chips(&mut self, area: Rect, line: &Line, align: Alignment, chip_bg: Color) {
        let width = line.width() as u16;
        let mut x = area.x
            + match align {
                Alignment::Left => 0,
                Alignment::Center => area.width.saturating_sub(width) / 2,
                Alignment::Right => area.width.saturating_sub(width),
            };
        for span in &line.spans {
            let w = span.width() as u16;
            if span.style.bg == Some(chip_bg) {
                // Chips are drawn as " key ": the label starts one cell in.
                let label = span.content.trim();
                let lead = span.content.chars().take_while(|c| *c == ' ').count() as u16;
                for (at, len, key) in chip_keys(label) {
                    let rect = Rect { x: x + lead + at as u16, y: area.y, width: len as u16, height: 1 };
                    // A chip of one key takes the padding around it too.
                    let rect = if at == 0 && len == label.chars().count() { Rect { x, width: w, ..rect } } else { rect };
                    self.add(rect.intersection(area), Target::Key(key));
                }
            }
            x += w;
        }
    }

    /// Spans of a line drawn on the first row of `area`, each with what clicking it does.
    pub fn spans(&mut self, area: Rect, widths: impl IntoIterator<Item = (u16, Option<Target>)>) {
        let mut x = area.x;
        for (w, target) in widths {
            if let Some(t) = target {
                self.add(Rect { x, y: area.y, width: w, height: 1 }.intersection(area), t);
            }
            x += w;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Style;
    use ratatui::text::Span;
    use tasktrail_client::keys::{Key, KeyCode};

    #[test]
    fn finds_the_topmost_target_and_the_chips() {
        let mut h = Hits::default();
        h.add(Rect::new(0, 0, 10, 10), Target::Outside);
        h.add(Rect::new(2, 2, 4, 4), Target::Dialog);
        assert_eq!(h.at(3, 3).map(|(_, t)| t), Some(Target::Dialog));
        assert_eq!(h.at(8, 8).map(|(_, t)| t), Some(Target::Outside));
        assert_eq!(h.at(20, 0), None);

        let bg = Color::Indexed(239);
        let chip = |k: &str| Span::styled(format!(" {k} "), Style::default().bg(bg));
        let line = Line::from(vec![Span::raw(" "), chip("n"), Span::raw(" new  "), chip("n/p")]);
        let mut h = Hits::default();
        h.chips(Rect::new(0, 5, 40, 1), &line, Alignment::Left, bg);
        let key = |x| h.at(x, 5).map(|(_, t)| t);
        assert_eq!(key(1), Some(Target::Key(Key::plain(KeyCode::Char('n')))));
        assert_eq!(key(3), Some(Target::Key(Key::plain(KeyCode::Char('n')))), "the padding of a one-key chip");
        assert_eq!(key(5), None);
        assert_eq!(key(11), Some(Target::Key(Key::plain(KeyCode::Char('n')))));
        assert_eq!(key(12), None, "the slash");
        assert_eq!(key(13), Some(Target::Key(Key::plain(KeyCode::Char('p')))));
    }
}

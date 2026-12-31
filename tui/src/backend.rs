//! A backend that keeps the screen lined up after text the terminal shapes (Bangla and
//! the other Indic scripts, Thai, Arabic…).
//!
//! Ratatui gives each grapheme cluster the cells `unicode-width` says and writes a row's
//! cells one after another, trusting the terminal to move its cursor by the same amount.
//! For shaped scripts terminals don't agree: Windows Terminal, conhost, WezTerm and others
//! each count a Bangla letter like `কি` or `ক্ষ` their own way. Where they count fewer
//! cells, everything after it on the row (the rest of the title, the tile's padding, the
//! column's border) shifts left; where they count more, it shifts right.
//!
//! So after such a cluster this backend moves the cursor to the next cell's own column
//! before writing it, whatever the terminal did, and a cluster that takes more than one
//! cell has those cells cleared first, so nothing old shows beside it. The shaped text
//! itself still looks however the terminal and font draw it.

use std::cell::RefCell;
use std::io::{self, Write};
use std::rc::Rc;

use ratatui::backend::{Backend, ClearType, WindowSize};
use ratatui::buffer::Cell;
use ratatui::layout::{Position, Size};
use tasktrail_client::width;

/// Collects a frame, so that it reaches the terminal in one write. Ratatui writes the
/// cells, the cursor and its place one by one, each flushed: on a slow terminal the cursor
/// is then seen running over the screen. Clones share the frame.
#[derive(Clone, Default)]
pub struct FrameOut(Rc<RefCell<Vec<u8>>>);

impl FrameOut {
    /// Writes the frame, if there is one, as one the terminal shows all at once (terminals
    /// that don't know synchronized output skip its marks), the cursor hidden meanwhile.
    pub fn send(&self, out: &mut impl Write) -> io::Result<()> {
        let mut frame = self.0.borrow_mut();
        if frame.is_empty() {
            return Ok(());
        }
        let bytes = [b"\x1b[?2026h\x1b[?25l", frame.as_slice(), b"\x1b[?2026l"].concat();
        frame.clear();
        out.write_all(&bytes)?;
        out.flush()
    }
}

impl Write for FrameOut {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    /// The frame goes out with [`FrameOut::send`].
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub struct Pinned<B: Backend> {
    inner: B,
}

impl<B: Backend> Pinned<B> {
    pub fn new(inner: B) -> Self {
        Pinned { inner }
    }
}

/// A cell whose text the terminal may draw wider or narrower than Ratatui counted.
pub fn unsure(symbol: &str) -> bool {
    let mut chars = symbol.chars();
    let first = chars.next();
    chars.next().is_some() || first.is_some_and(width::shaped)
}

impl<B: Backend> Backend for Pinned<B> {
    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        // Each call of the inner draw starts with a move to its first cell.
        let mut run: Vec<(u16, u16, &Cell)> = Vec::new();
        for (x, y, cell) in content {
            if !unsure(cell.symbol()) {
                run.push((x, y, cell));
                continue;
            }
            self.inner.draw(run.drain(..))?;
            let cells = width::cluster_width(cell.symbol());
            if cells > 1 {
                let mut blank = cell.clone();
                blank.set_symbol(" ");
                self.inner.draw((0..cells as u16).map(|i| (x + i, y, &blank)))?;
            }
            self.inner.draw(std::iter::once((x, y, cell)))?;
        }
        self.inner.draw(run.into_iter())
    }

    fn append_lines(&mut self, n: u16) -> io::Result<()> {
        self.inner.append_lines(n)
    }

    fn hide_cursor(&mut self) -> io::Result<()> {
        self.inner.hide_cursor()
    }

    fn show_cursor(&mut self) -> io::Result<()> {
        self.inner.show_cursor()
    }

    fn get_cursor_position(&mut self) -> io::Result<Position> {
        self.inner.get_cursor_position()
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> io::Result<()> {
        self.inner.set_cursor_position(position)
    }

    fn clear(&mut self) -> io::Result<()> {
        self.inner.clear()
    }

    fn clear_region(&mut self, clear_type: ClearType) -> io::Result<()> {
        self.inner.clear_region(clear_type)
    }

    fn size(&self) -> io::Result<Size> {
        self.inner.size()
    }

    fn window_size(&mut self) -> io::Result<WindowSize> {
        self.inner.window_size()
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::CrosstermBackend;
    use ratatui::layout::Rect;
    use ratatui::text::Line;
    use ratatui::widgets::{Block, Borders, Paragraph};
    use ratatui::Terminal;

    /// What the terminal is sent for one frame, as text with the escape codes kept.
    fn sent(lines: &[&str], width: u16) -> String {
        let mut out = Vec::new();
        {
            let backend = Pinned::new(CrosstermBackend::new(&mut out));
            let area = Rect::new(0, 0, width, lines.len() as u16 + 2);
            let mut t = Terminal::with_options(backend, ratatui::TerminalOptions { viewport: ratatui::Viewport::Fixed(area) }).unwrap();
            t.draw(|f| {
                let text: Vec<Line> = lines.iter().map(|l| Line::raw(*l)).collect();
                f.render_widget(Paragraph::new(text).block(Block::default().borders(Borders::ALL)), area);
            })
            .unwrap();
        }
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn moves_to_each_cell_after_shaped_text() {
        // Row 1: │কাজ শেষ│. The right border is at column 8 (1 + 7 cells); after the last
        // Bangla letter the cursor is moved there, not left where the terminal put it.
        let s = sent(&["কাজ শেষ"], 9);
        assert!(s.contains("\u{1b}[2;9H│"), "{s:?}");
        // শে takes two cells: both are blanked before it is written.
        assert!(s.contains("\u{1b}[2;5H  \u{1b}"), "{s:?}");
        // Plain text still goes out in one run, with no move between letters.
        let s = sent(&["plain"], 9);
        assert!(s.contains("plain"), "{s:?}");
    }

    #[test]
    fn a_frame_goes_out_in_one_write() {
        #[derive(Default)]
        struct Writes(Vec<String>);
        impl Write for Writes {
            fn write(&mut self, b: &[u8]) -> io::Result<usize> {
                self.0.push(String::from_utf8(b.to_vec()).unwrap());
                Ok(b.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let frame = FrameOut::default();
        let area = Rect::new(0, 0, 20, 2);
        let options = ratatui::TerminalOptions { viewport: ratatui::Viewport::Fixed(area) };
        let mut t = Terminal::with_options(Pinned::new(CrosstermBackend::new(frame.clone())), options).unwrap();
        t.draw(|f| {
            f.render_widget(Paragraph::new("one"), area);
            f.set_cursor_position((3, 0));
        })
        .unwrap();
        let mut out = Writes::default();
        frame.send(&mut out).unwrap();
        frame.send(&mut out).unwrap();
        let [one] = &out.0[..] else { panic!("{:?}", out.0) };
        assert!(one.starts_with("\x1b[?2026h\x1b[?25l") && one.ends_with("\x1b[?2026l"), "{one:?}");
        assert!(one.contains("one") && one.contains("\x1b[?25h") && one.contains("\x1b[1;4H"), "{one:?}");
    }

    #[test]
    fn knows_which_cells_to_distrust() {
        assert!(unsure("কি") && unsure("ক") && unsure("e\u{301}"));
        assert!(!unsure("a") && !unsure("│") && !unsure("…") && !unsure("表"));
    }
}

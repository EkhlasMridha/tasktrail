//! Turns the daemon's `vt100` screen copy into the UI-free cell grid sent through `proto`
//! (PLAN.md, section 3: "the agent window's screen comes from the daemon as a cell grid").

use tasktrail_proto::{CellStyle, Color, Cursor, Line, MouseMode, Span, TermModes};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub fn lines(screen: &vt100::Screen) -> Vec<Line> {
    let (rows, cols) = screen.size();
    (0..rows).map(|row| line(screen, row, cols)).collect()
}

pub fn cursor(screen: &vt100::Screen) -> Cursor {
    let (row, col) = screen.cursor_position();
    Cursor { row, col, visible: !screen.hide_cursor(), modes: modes(screen) }
}

fn modes(screen: &vt100::Screen) -> TermModes {
    use vt100::{MouseProtocolEncoding as Enc, MouseProtocolMode as Mode};
    TermModes {
        mouse: match screen.mouse_protocol_mode() {
            Mode::None => MouseMode::Off,
            Mode::Press => MouseMode::Press,
            Mode::PressRelease => MouseMode::PressRelease,
            Mode::ButtonMotion => MouseMode::Drag,
            Mode::AnyMotion => MouseMode::Motion,
        },
        sgr_mouse: screen.mouse_protocol_encoding() == Enc::Sgr,
        alt_screen: screen.alternate_screen(),
    }
}

/// One letter on the agent's screen: its text, style and the cells `vt100` gave it.
struct Letter {
    text: String,
    style: CellStyle,
    cells: u16,
}

fn line(screen: &vt100::Screen, row: u16, cols: u16) -> Line {
    // `vt100` puts each character with a width of its own in a cell. In scripts whose
    // letters are built from a consonant and signs (Bangla কি: ক and the vowel sign ি),
    // one letter then spans two or more cells, but a front end measuring the joined
    // text counts letters, not cells, and the rest of the row would shift. So cells
    // that continue the letter before are put back together into one letter first.
    let mut letters: Vec<Letter> = Vec::new();
    for col in 0..cols {
        let Some(cell) = screen.cell(row, col) else { break };
        if cell.is_wide_continuation() {
            continue;
        }
        let contents = cell.contents();
        let text = if contents.is_empty() { " " } else { contents.as_str() };
        let cells = if cell.is_wide() { 2 } else { 1 };
        match letters.last_mut() {
            Some(last) if continues(&last.text, text) => {
                last.text.push_str(text);
                last.cells += cells;
            }
            _ => letters.push(Letter { text: text.to_string(), style: style(cell), cells }),
        }
    }
    let mut spans: Line = Vec::new();
    for l in letters {
        // A letter that doesn't measure what it takes on the agent's screen is a span of
        // its own that says how many cells it takes.
        if l.text.width() != usize::from(l.cells) {
            spans.push(Span { text: l.text, style: l.style, cells: l.cells });
            continue;
        }
        match spans.last_mut() {
            Some(last) if last.style == l.style && last.cells == 0 => last.text.push_str(&l.text),
            _ => spans.push(Span { text: l.text, style: l.style, cells: 0 }),
        }
    }
    trim_trailing_blanks(&mut spans);
    spans
}

/// `next` (a cell's text) goes on the last letter of `text` rather than start a new one.
fn continues(text: &str, next: &str) -> bool {
    let Some(last) = text.graphemes(true).next_back() else { return false };
    !next.starts_with(' ') && format!("{last}{next}").graphemes(true).nth(1).is_none()
}

/// Blank cells at the end of a row carry no information unless they are styled.
fn trim_trailing_blanks(spans: &mut Line) {
    while let Some(last) = spans.last_mut() {
        if !is_invisible(&last.style) || last.cells > 0 {
            break;
        }
        let trimmed = last.text.trim_end_matches(' ').len();
        if trimmed == 0 {
            spans.pop();
        } else {
            last.text.truncate(trimmed);
            break;
        }
    }
}

fn is_invisible(style: &CellStyle) -> bool {
    style.bg == Color::Default && !style.has(CellStyle::INVERSE) && !style.has(CellStyle::UNDERLINE)
}

fn style(cell: &vt100::Cell) -> CellStyle {
    let mut flags = 0;
    if cell.bold() {
        flags |= CellStyle::BOLD;
    }
    if cell.italic() {
        flags |= CellStyle::ITALIC;
    }
    if cell.underline() {
        flags |= CellStyle::UNDERLINE;
    }
    if cell.inverse() {
        flags |= CellStyle::INVERSE;
    }
    CellStyle { fg: color(cell.fgcolor()), bg: color(cell.bgcolor()), flags }
}

fn color(c: vt100::Color) -> Color {
    match c {
        vt100::Color::Default => Color::Default,
        vt100::Color::Idx(i) => Color::Idx(i),
        vt100::Color::Rgb(r, g, b) => Color::Rgb(r, g, b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn styled_runs_and_trimming() {
        let mut p = vt100::Parser::new(3, 20, 0);
        p.process(b"ab\x1b[31mcd\x1b[0m   \r\n\x1b[44m  \x1b[0m");
        let l = lines(p.screen());
        assert_eq!(l.len(), 3);
        assert_eq!(l[0].len(), 2);
        assert_eq!(l[0][0].text, "ab");
        assert_eq!(l[0][1].text, "cd");
        assert_eq!(l[0][1].style.fg, Color::Idx(1));
        // A blue background is visible, so it is kept.
        assert_eq!(l[1][0].text, "  ");
        assert_eq!(l[1][0].style.bg, Color::Idx(4));
        assert!(l[2].is_empty());
    }

    #[test]
    fn bangla_letters_keep_the_cells_vt100_gave_them() {
        let mut p = vt100::Parser::new(1, 20, 0);
        p.process("কি ok|".as_bytes());
        let screen = p.screen();
        // Where vt100 put things: the bar is at the column after its count of cells.
        let bar = (0..20).find(|c| screen.cell(0, *c).is_some_and(|x| x.contents() == "|")).unwrap();
        let l = lines(screen);
        let text: String = l[0].iter().map(|s| s.text.as_str()).collect();
        assert_eq!(text, "কি ok|");
        // Every span ends where vt100 has it: a span with `cells` takes that many, any
        // other takes its text's width.
        let taken: usize = l[0].iter().map(|s| if s.cells > 0 { usize::from(s.cells) } else { s.text.width() }).sum();
        assert_eq!(taken, usize::from(bar) + 1);
        // The letter is never split from its vowel sign.
        assert!(l[0].iter().all(|s| !s.text.starts_with('\u{9bf}')));
    }

    #[test]
    fn wide_characters_take_one_span_entry() {
        let mut p = vt100::Parser::new(1, 10, 0);
        p.process("日本".as_bytes());
        let l = lines(p.screen());
        assert_eq!(l[0][0].text, "日本");
    }
}

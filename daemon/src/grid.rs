//! Turns the daemon's `vt100` screen copy into the UI-free cell grid sent through `proto`
//! (PLAN.md, section 3: "the agent window's screen comes from the daemon as a cell grid").

use tasktrail_proto::{CellStyle, Color, Cursor, Line, MouseMode, Span, TermModes};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub fn lines(screen: &vt100::Screen) -> Vec<Line> {
    let (rows, cols) = screen.size();
    (0..rows).map(|row| line(screen, row, cols)).collect()
}

/// Rows of history sent at most, whatever `TASKTRAIL_SCROLLBACK` keeps.
const HISTORY_ROWS: usize = 5000;

/// Every row the terminal keeps, oldest first and the screen's last, and which of them go on
/// from the row above.
pub fn history(parser: &mut vt100::Parser) -> (Vec<Line>, Vec<u32>) {
    let (rows, cols) = parser.screen().size();
    let screen = lines(parser.screen());
    let screen_wraps: Vec<bool> = (0..rows).map(|r| wraps(parser.screen(), r, cols)).collect();
    parser.set_scrollback(HISTORY_ROWS);
    let back = parser.screen().scrollback() as u16;
    parser.set_scrollback(0);
    let (mut out, mut wrapped) = (Vec::new(), Vec::new());
    if back > 0 {
        // `vt100` can't look further back than the screen is high, so it is made higher for
        // a moment. That adds blank rows at its end, and the way back takes them off again.
        parser.set_size(rows.max(back), cols);
        parser.set_scrollback(back.into());
        for row in 0..back {
            out.push(line(parser.screen(), row, cols));
            wrapped.push(wraps(parser.screen(), row, cols));
        }
        parser.set_scrollback(0);
        parser.set_size(rows, cols);
    }
    out.extend(screen);
    wrapped.extend(screen_wraps);
    let soft = (1..out.len()).filter(|i| wrapped[i - 1]).map(|i| i as u32).collect();
    (out, soft)
}

/// The row's text goes on in the next one. `vt100` forgets it when the size is set, so a row
/// written to its very end counts too, unless a box or a rule ends there.
fn wraps(screen: &vt100::Screen, row: u16, cols: u16) -> bool {
    let last = || {
        let cell = screen.cell(row, cols.checked_sub(1)?)?;
        if cell.is_wide_continuation() {
            return Some(true);
        }
        let c = cell.contents().chars().next()?;
        Some(!c.is_whitespace() && !('\u{2500}'..='\u{259f}').contains(&c) && !"-=_*|".contains(c))
    };
    screen.row_wrapped(row) || last().unwrap_or(false)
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

/// One letter on the agent's screen, or a run of plain ones: its text, style and the cells
/// `vt100` gave it.
struct Letter {
    text: String,
    style: CellStyle,
    cells: u16,
    /// Only printable ASCII.
    plain: bool,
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
        let contents = if cell.has_contents() { cell.contents() } else { String::new() };
        let text = if contents.is_empty() { " " } else { contents.as_str() };
        let cells = if cell.is_wide() { 2 } else { 1 };
        let style = style(cell);
        // Nearly every cell: plain ASCII after plain ASCII is a letter of its own, one cell
        // wide, and goes straight on the run (this is done for the whole screen at every
        // update, and the general way below costs many times more).
        if let ([b' '..=b'~'], Some(last)) = (text.as_bytes(), letters.last_mut()) {
            if last.plain && last.style == style {
                last.text.push_str(text);
                last.cells += 1;
                continue;
            }
        }
        let plain = matches!(text.as_bytes(), [b' '..=b'~']);
        match letters.last_mut().filter(|l| !(plain && l.plain)) {
            Some(last) if continues(&last.text, text) => {
                // Of a plain run, only the last letter goes on.
                if last.plain && last.cells > 1 {
                    let letter = last.text.split_off(last.text.len() - 1);
                    last.cells -= 1;
                    letters.push(Letter { text: letter + text, style: letters[letters.len() - 1].style, cells: 1 + cells, plain: false });
                    continue;
                }
                last.text.push_str(text);
                last.cells += cells;
                last.plain = false;
            }
            _ => letters.push(Letter { text: text.to_string(), style, cells, plain }),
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
    fn history_is_every_kept_row_and_leaves_the_terminal_as_it_was() {
        let mut p = vt100::Parser::new(3, 10, 50);
        for i in 0..20 {
            p.process(format!("\x1b[32mline {i}\x1b[0m\r\n").as_bytes());
        }
        p.process(b"abcdefghijkl\r\n> ");
        let (screen, at) = (lines(p.screen()), p.screen().cursor_position());
        for _ in 0..2 {
            let (all, soft) = history(&mut p);
            let text: Vec<String> = all.iter().map(|l| l.iter().map(|s| s.text.as_str()).collect()).collect();
            assert_eq!((text.len(), text[0].as_str(), text[19].as_str()), (23, "line 0", "line 19"));
            assert_eq!(text[20..], ["abcdefghij", "kl", ">"]);
            assert_eq!(soft, [21], "only the long line goes on");
            assert_eq!(all[0][0].style.fg, Color::Idx(2), "with its colours");
            assert_eq!((lines(p.screen()), p.screen().cursor_position(), p.screen().size()), (screen.clone(), at, (3, 10)));
        }
        // It goes on scrolling as before.
        p.process(b"x\r\ny");
        assert_eq!(history(&mut p).0.len(), 24);
        // Full: the oldest rows went.
        let mut p = vt100::Parser::new(3, 10, 5);
        p.process("a\r\n".repeat(40).as_bytes());
        assert_eq!(history(&mut p).0.len(), 8);
    }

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
    fn a_sign_after_plain_text_leaves_the_rest_of_the_row_in_place() {
        // A vowel sign, Thai am, a half-width voicing mark and a skin tone: some share the
        // letter's cell, some take cells of their own and join the letter before.
        for sign in ['\u{9bf}', '\u{e33}', '\u{ff9e}', '\u{1f3fb}'] {
            let mut p = vt100::Parser::new(1, 20, 0);
            p.process(format!("ab ok{sign}|").as_bytes());
            let screen = p.screen();
            let bar = (0..20).find(|c| screen.cell(0, *c).is_some_and(|x| x.contents() == "|")).unwrap();
            let l = lines(screen);
            let text: String = l[0].iter().map(|s| s.text.as_str()).collect();
            assert_eq!(text, format!("ab ok{sign}|"));
            let taken: usize = l[0].iter().map(|s| if s.cells > 0 { usize::from(s.cells) } else { s.text.width() }).sum();
            assert_eq!(taken, usize::from(bar) + 1, "{sign:?}: {:?}", l[0]);
            assert!(l[0][0].cells == 0 && l[0][0].text.starts_with("ab o"), "the plain letters stay one run: {:?}", l[0]);
        }
    }

    #[test]
    fn wide_characters_take_one_span_entry() {
        let mut p = vt100::Parser::new(1, 10, 0);
        p.process("日本".as_bytes());
        let l = lines(p.screen());
        assert_eq!(l[0][0].text, "日本");
    }
}

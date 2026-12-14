//! Turns the daemon's `vt100` screen copy into the UI-free cell grid sent through `proto`
//! (PLAN.md, section 3: "the agent window's screen comes from the daemon as a cell grid").

use tasktrail_proto::{CellStyle, Color, Cursor, Line, MouseMode, Span, TermModes};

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

fn line(screen: &vt100::Screen, row: u16, cols: u16) -> Line {
    let mut spans: Line = Vec::new();
    for col in 0..cols {
        let Some(cell) = screen.cell(row, col) else { break };
        if cell.is_wide_continuation() {
            continue;
        }
        let style = style(cell);
        let contents = cell.contents();
        let text = if contents.is_empty() { " " } else { contents.as_str() };
        match spans.last_mut() {
            Some(last) if last.style == style => last.text.push_str(text),
            _ => spans.push(Span { text: text.to_string(), style }),
        }
    }
    trim_trailing_blanks(&mut spans);
    spans
}

/// Blank cells at the end of a row carry no information unless they are styled.
fn trim_trailing_blanks(spans: &mut Line) {
    while let Some(last) = spans.last_mut() {
        if !is_invisible(&last.style) {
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
    fn wide_characters_take_one_span_entry() {
        let mut p = vt100::Parser::new(1, 10, 0);
        p.process("日本".as_bytes());
        let l = lines(p.screen());
        assert_eq!(l[0][0].text, "日本");
    }
}

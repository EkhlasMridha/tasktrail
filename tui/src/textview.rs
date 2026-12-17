//! The task view's text, wrapped by TaskTrail itself (PLAN-29, 29.4): each screen row is
//! one text row, so the client's selection can copy exactly what was drawn.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use tasktrail_client::select::{Part, Pos, TextRow, TextSelect};
use unicode_width::UnicodeWidthChar;

/// Wraps `lines` at `width` cells on spaces (a word longer than the row is cut), keeping
/// each character's style. A wrapped row keeps the space it broke at, at its end, and is
/// marked `soft` on the row after it. `part` says which part each line is in.
pub fn wrap(lines: Vec<Line<'_>>, width: u16, part: impl Fn(usize) -> Part) -> Vec<(Line<'static>, TextRow)> {
    let width = (width as usize).max(1);
    let mut out = Vec::new();
    for (i, line) in lines.into_iter().enumerate() {
        let part = part(i);
        let base = line.style;
        let chars: Vec<(char, Style)> = line.spans.iter().flat_map(|s| {
            let style = base.patch(s.style);
            s.content.chars().filter(|c| *c != '\n').map(move |c| (c, style))
        }).collect();
        let mut row: Vec<(char, Style)> = Vec::new();
        let mut used = 0;
        let mut soft = false;
        // Where the row may break: just after its last space.
        let mut brk: Option<usize> = None;
        for (c, style) in chars {
            let w = c.width().unwrap_or(0);
            if used + w > width && !row.is_empty() {
                let rest = match brk {
                    Some(b) if b < row.len() => row.split_off(b),
                    Some(_) => Vec::new(),
                    None => Vec::new(),
                };
                out.push(finish(&row, soft, part));
                soft = true;
                row = rest;
                used = row.iter().map(|(c, _)| c.width().unwrap_or(0)).sum();
                brk = None;
            }
            row.push((c, style));
            used += w;
            // Not after the indent alone: a long word there is cut instead.
            if c == ' ' && row.iter().any(|(c, _)| *c != ' ') {
                brk = Some(row.len());
            }
        }
        out.push(finish(&row, soft, part));
    }
    // A hard-ended row drops its trailing spaces from the copy (a wrapped one keeps them).
    for i in 0..out.len() {
        let next_soft = out.get(i + 1).is_some_and(|(_, r): &(Line, TextRow)| r.soft);
        if !next_soft {
            let t = out[i].1.text.trim_end().to_string();
            out[i].1.text = t;
        }
    }
    out
}

fn finish(row: &[(char, Style)], soft: bool, part: Part) -> (Line<'static>, TextRow) {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut run = String::new();
    let mut style = None;
    for (c, s) in row {
        if style.is_some_and(|st| st != *s) {
            spans.push(Span::styled(std::mem::take(&mut run), style.expect("checked")));
        }
        style = Some(*s);
        run.push(*c);
    }
    if let Some(st) = style {
        spans.push(Span::styled(run, st));
    }
    let text: String = row.iter().map(|(c, _)| *c).collect();
    (Line::from(spans), TextRow { text, soft, part })
}

/// The cell column each character of `text` starts at.
fn cell_of(text: &str, col: usize) -> Option<u16> {
    let mut x = 0usize;
    for (i, c) in text.chars().enumerate() {
        if i == col {
            return Some(x as u16);
        }
        x += c.width().unwrap_or(0);
    }
    None
}

/// Draws the selection reversed over the text's own colours, and the `s` cursor.
pub fn paint_selection(buf: &mut Buffer, area: Rect, rows: &[TextRow], scroll: usize, sel: &TextSelect) {
    for y in 0..area.height as usize {
        let row = scroll + y;
        let Some(r) = rows.get(row) else { break };
        let len = r.text.chars().count();
        for col in 0..len.max(1) {
            let on = sel.covers(rows, row, col);
            let cursor = sel.keys && sel.head == Pos::new(row, col);
            if !on && !cursor {
                continue;
            }
            let x = if len == 0 { 0 } else { cell_of(&r.text, col).unwrap_or(0) };
            if x >= area.width {
                continue;
            }
            let cell = &mut buf[(area.x + x, area.y + y as u16)];
            let mut style = cell.style().add_modifier(Modifier::REVERSED);
            if cursor {
                style = style.add_modifier(Modifier::UNDERLINED);
            }
            cell.set_style(style);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Color;

    fn texts(rows: &[(Line, TextRow)]) -> Vec<(String, bool)> {
        rows.iter().map(|(_, r)| (r.text.clone(), r.soft)).collect()
    }

    #[test]
    fn wraps_on_spaces_and_marks_soft_rows() {
        let lines = vec![Line::raw(" Export the orders as CSV"), Line::raw(""), Line::raw(" abcdefghijklmnop")];
        let rows = wrap(lines, 12, |_| Part::Other);
        assert_eq!(
            texts(&rows),
            [
                (" Export the ".into(), false),
                ("orders as ".into(), true),
                ("CSV".into(), true),
                ("".into(), false),
                (" abcdefghijk".into(), false),
                ("lmnop".into(), true),
            ]
        );
    }

    #[test]
    fn keeps_the_styles_of_the_spans() {
        let lines = vec![Line::from(vec![Span::styled(" TT-1 ", Style::default().fg(Color::Gray)), Span::raw("Export")])];
        let rows = wrap(lines, 40, |_| Part::Story);
        assert_eq!(rows[0].0.spans.len(), 2);
        assert_eq!(rows[0].1.part, Part::Story);
    }
}

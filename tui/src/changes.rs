//! Drawing the changes an agent proposes for cards (PLAN.md, 45.6).

use ratatui::layout::{Constraint, Layout, Margin, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};
use ratatui::Frame;
use tasktrail_client::app::changes::{words, ChangeEdit, ChangesForm};
use tasktrail_client::app::App;
use tasktrail_client::mouse::Target;
use tasktrail_client::width as tw;
use tasktrail_proto::{Change, ClientMsg};

use crate::hits::Hits;
use crate::ui::{centered, clip, dialog_block, set_cursor, wrap_width, ACCENT, DIM, SELECTED_BG};

pub fn draw(frame: &mut Frame, app: &App, f: &ChangesForm, area: Rect, hits: &mut Hits) {
    let dim = Style::default().fg(DIM);
    let code = app.model().and_then(|m| m.cards.get(&f.card)).map_or(f.card.as_str(), |c| c.code());
    let rect = centered(area, area.width.saturating_sub(4).min(100), area.height.saturating_sub(2).min(34));
    hits.add(rect, Target::Dialog);
    frame.render_widget(Clear, rect);
    let from = f.selected().map(|c| format!(" · by the {}", c.from)).unwrap_or_default();
    frame.render_widget(dialog_block(&format!("Changes to look at · {code}{from}")), rect);
    let inner = rect.inner(Margin { horizontal: 2, vertical: 1 });
    let Some(list) = &f.list else {
        frame.render_widget(Paragraph::new("reading the list…").style(dim), inner);
        return;
    };
    let rows = (list.len() as u16).min(inner.height / 2).max(1);
    let [list_area, line, detail, bottom] = Layout::vertical([Constraint::Length(rows), Constraint::Length(1), Constraint::Min(1), Constraint::Length(1)]).areas(inner);

    let room = list_area.width as usize;
    let first = f.index.saturating_sub(rows as usize - 1);
    for (y, (i, c)) in list.iter().enumerate().skip(first).take(rows as usize).enumerate() {
        let here = i == f.index;
        let tick = if f.off.contains(&c.id) { Span::styled("[ ] ", dim) } else { Span::styled("[x] ", Style::default().fg(Color::Green)) };
        let name = c.name.as_ref().map(|n| format!("{n}  ")).unwrap_or_default();
        let warn = if c.problem.is_some() { "⚠ " } else { "" };
        let style = if here { Style::default().bg(SELECTED_BG).add_modifier(Modifier::BOLD) } else { Style::default() };
        let text = clip(&format!("{warn}{}", c.text), room.saturating_sub(5 + tw::width(&name)));
        let row = Line::from(vec![Span::raw(if here { "▌" } else { " " }), tick, Span::styled(name, dim), Span::raw(text)]).style(style);
        let at = Rect { y: list_area.y + y as u16, height: 1, ..list_area };
        hits.add(at, Target::Row(i));
        frame.render_widget(Paragraph::new(row).style(style), at);
    }
    let rule = if list.len() > rows as usize { format!("── {} of {} ", f.index + 1, list.len()) } else { String::new() };
    frame.render_widget(Paragraph::new(format!("{rule}{}", "─".repeat(room.saturating_sub(tw::width(&rule))))).style(dim), line);

    if let Some(e) = &f.edit {
        draw_edit(frame, e, detail);
    } else if let Some(c) = f.selected() {
        let lines = detail_lines(app, c, detail.width as usize);
        let most = lines.len().saturating_sub(detail.height as usize);
        frame.render_widget(Paragraph::new(lines).scroll((f.scroll.min(most) as u16, 0)), detail);
    }
    if let Some(comment) = &f.comment {
        let label = " What should be different? ";
        let (text, x) = comment.view(room.saturating_sub(tw::width(label) + 1));
        frame.render_widget(Paragraph::new(Line::from(vec![Span::styled(label, Style::default().fg(ACCENT)), Span::raw(text)])).style(Style::default().bg(SELECTED_BG)), bottom);
        set_cursor(frame, bottom, (tw::width(label) + x) as u16, 0);
        return;
    }
    let says = if f.applying {
        "applying…".to_string()
    } else if f.dropping.len() == list.len() && list.len() > 1 {
        format!("Drop all {}? y drops them.", list.len())
    } else if !f.dropping.is_empty() {
        "Drop this one, with what needs it? y drops it.".to_string()
    } else {
        let n = f.ticked().len();
        format!("Enter applies {n} of {}. New cards become parts of {code}; nothing starts by itself.", list.len())
    };
    frame.render_widget(Paragraph::new(clip(&says, room)).style(Style::default().fg(ACCENT)), bottom);
}

fn draw_edit(frame: &mut Frame, e: &ChangeEdit, area: Rect) {
    let [title_area, story_area] = Layout::vertical([Constraint::Length(if e.title.is_some() { 2 } else { 0 }), Constraint::Min(1)]).areas(area);
    if let Some(t) = &e.title {
        let (text, x) = t.view(title_area.width.saturating_sub(8) as usize);
        let style = if e.on_story { Style::default() } else { Style::default().bg(SELECTED_BG) };
        frame.render_widget(Paragraph::new(Line::from(vec![Span::styled("Title  ", Style::default().fg(DIM)), Span::styled(text, style)])), title_area);
        if !e.on_story {
            set_cursor(frame, title_area, 7 + x as u16, 0);
        }
    }
    if let Some(s) = &e.story {
        let width = wrap_width(story_area);
        s.set_width(width);
        let (rows, (row, col)) = s.layout(width);
        let skip = row.saturating_sub(story_area.height.saturating_sub(1) as usize);
        let lines: Vec<Line> = rows.iter().skip(skip).map(|r| Line::raw(r.text.clone())).collect();
        frame.render_widget(Paragraph::new(lines).style(Style::default().bg(Color::Indexed(235))), story_area);
        if e.on_story {
            set_cursor(frame, story_area, col as u16, (row - skip) as u16);
        }
    }
}

/// The selected change in full: why it didn't fit, the card, and what changes in a story.
fn detail_lines(app: &App, c: &Change, width: usize) -> Vec<Line<'static>> {
    let dim = Style::default().fg(DIM);
    let mut out = vec![];
    let put = |out: &mut Vec<Line<'static>>, text: &str, style: Style| {
        if text.is_empty() {
            out.push(Line::raw(""));
        }
        out.extend(crate::tiles::wrap(text, width, usize::MAX).into_iter().map(|l| Line::styled(l, style)));
    };
    if let Some(p) = &c.problem {
        put(&mut out, &format!("⚠ It didn't fit: {p}"), Style::default().fg(Color::Yellow));
        out.push(Line::raw(""));
    }
    put(&mut out, &c.text, Style::default().add_modifier(Modifier::BOLD));
    let (title, story) = words(c);
    if let (ClientMsg::UpdateCard { card, .. }, Some(_)) = (&c.msg, title) {
        if let Some(old) = app.model().and_then(|m| m.cards.get(card)) {
            put(&mut out, &format!("now: {}", old.title), dim);
        }
    }
    let Some(story) = story else { return out };
    out.push(Line::raw(""));
    match &c.base {
        Some(old) => {
            for (mark, line) in diff(old, story) {
                let style = match mark {
                    '+' => Style::default().fg(Color::Green),
                    '-' => Style::default().fg(Color::Red),
                    _ => dim,
                };
                put(&mut out, &format!("{mark} {line}"), style);
            }
        }
        None if story.trim().is_empty() => put(&mut out, "(no story)", dim),
        None => out.extend(crate::markdown::render(story, "")),
    }
    out
}

/// The lines of `new` against `old`: `+` new, `-` gone, ` ` the same.
fn diff<'a>(old: &'a str, new: &'a str) -> Vec<(char, &'a str)> {
    let (a, b): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    if a.len() * b.len() > 1_000_000 {
        return a.into_iter().map(|l| ('-', l)).chain(b.into_iter().map(|l| ('+', l))).collect();
    }
    // The longest run of common lines from each place on.
    let mut common = vec![vec![0u32; b.len() + 1]; a.len() + 1];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            common[i][j] = if a[i] == b[j] { common[i + 1][j + 1] + 1 } else { common[i + 1][j].max(common[i][j + 1]) };
        }
    }
    let (mut i, mut j, mut out) = (0, 0, vec![]);
    while i < a.len() || j < b.len() {
        if i < a.len() && j < b.len() && a[i] == b[j] {
            out.push((' ', a[i]));
            (i, j) = (i + 1, j + 1);
        } else if j == b.len() || i < a.len() && common[i + 1][j] >= common[i][j + 1] {
            out.push(('-', a[i]));
            i += 1;
        } else {
            out.push(('+', b[j]));
            j += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_story_is_shown_against_the_old_one() {
        assert_eq!(diff("a\nb\nc", "a\nx\nc\nd"), [(' ', "a"), ('-', "b"), ('+', "x"), (' ', "c"), ('+', "d")]);
        assert_eq!(diff("", "a"), [('+', "a")]);
    }
}

//! Drawing the window that gives a card, or a board's cards, to an agent (`@`).

use ratatui::layout::{Margin, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};
use ratatui::Frame;
use tasktrail_client::app::give::{GiveField, GiveFor, GiveForm, NEW_AGENT};
use tasktrail_client::app::App;
use tasktrail_client::mouse::Target;
use tasktrail_client::width as tw;

use crate::hits::Hits;
use crate::ui::{centered, clip, dialog_block, set_cursor, ACCENT, DIM, SELECTED_BG};

/// Rows of the list shown at once.
const LIST: usize = 8;

pub fn draw(frame: &mut Frame, app: &App, f: &GiveForm, area: Rect, hits: &mut Hits) {
    let dim = Style::default().fg(DIM);
    let width = area.width.saturating_sub(4).min(78);
    let room = width.saturating_sub(4) as usize;
    let list = app.give_choices(&f.board);
    let chosen = app.give_index(f);
    let mut rows: Vec<(String, String)> = list.iter().map(|c| (c.name.clone(), if c.ready_made { format!("{} · ready-made", c.hint) } else { c.hint.clone() })).collect();
    rows.push((NEW_AGENT.into(), String::new()));
    let name_w = rows.iter().map(|(n, _)| tw::width(n)).max().unwrap_or(0).clamp(10, 24);
    let from = chosen.saturating_sub(LIST - 1).min(rows.len().saturating_sub(LIST));

    let mut lines = vec![];
    if app.rules.is_none() {
        lines.push(Line::styled("  reading your agents…", dim));
    }
    let first = lines.len();
    let shown: Vec<usize> = if app.rules.is_none() { vec![] } else { (from..rows.len().min(from + LIST)).collect() };
    for &i in &shown {
        let (name, hint) = &rows[i];
        let on = i == chosen && f.what != GiveFor::Nobody;
        let style = if on && f.field == GiveField::Agent { Style::default().bg(SELECTED_BG).add_modifier(Modifier::BOLD) } else if on { Style::default().add_modifier(Modifier::BOLD) } else { Style::default() };
        let mark = if on { " ▸ " } else { "   " };
        lines.push(Line::from(vec![
            Span::styled(format!("{mark}{} ", tw::pad(&clip(name, name_w), name_w)), style),
            Span::styled(clip(hint, room.saturating_sub(name_w + 4)), if on { style.fg(DIM) } else { dim }),
        ]));
    }
    if rows.len() > LIST && !shown.is_empty() {
        lines.push(Line::styled(format!("   {} of {}", chosen + 1, rows.len()), dim));
    }
    lines.push(Line::raw(""));
    let mut cursor = None;
    if f.what == GiveFor::Card {
        let on = f.field == GiveField::Note;
        let w = room.saturating_sub(12);
        let (text, x) = f.note.view(w);
        let empty = f.note.is_empty() && !on;
        let text = if empty { "optional, for this run only".to_string() } else { text };
        let style = if on { Style::default().bg(SELECTED_BG) } else if empty { dim } else { Style::default() };
        if on {
            cursor = Some((lines.len() as u16, 11 + x as u16));
        }
        lines.push(Line::from(vec![Span::styled(" Note      ", dim), Span::styled(tw::pad(&clip(&text, w), w), style)]));
    }
    let on = f.field == GiveField::For;
    let style = if on { Style::default().bg(SELECTED_BG).add_modifier(Modifier::BOLD) } else { Style::default() };
    lines.push(Line::from(vec![Span::styled(" For       ", dim), Span::styled(format!("‹ {} ›", app.give_what_label(f)), style)]));
    lines.push(Line::raw(""));
    for says in app.give_says(f) {
        lines.extend(crate::tiles::wrap(&says, room, 3).into_iter().map(|l| Line::styled(format!(" {l}"), Style::default().fg(ACCENT))));
    }

    let title = match &f.card {
        Some(c) => format!("Give {} an agent · on {}", app.model().and_then(|m| m.cards.get(c)).map_or(c.as_str(), |c| c.code()), f.board_name),
        None => format!("An agent for {}", f.board_name),
    };
    let rect = centered(area, width, lines.len() as u16 + 2);
    hits.add(rect, Target::Dialog);
    let inner = rect.inner(Margin { horizontal: 1, vertical: 1 });
    for (n, &i) in shown.iter().enumerate() {
        hits.line(inner, first + n, Target::Row(i));
    }
    frame.render_widget(Clear, rect);
    frame.render_widget(Paragraph::new(lines).block(dialog_block(&title)), rect);
    if let Some((y, x)) = cursor {
        set_cursor(frame, inner, x, y);
    }
}

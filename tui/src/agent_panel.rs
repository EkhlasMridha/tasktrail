//! The Run agent panel: who runs on a card, on which model, and the brief its first
//! prompt starts with, with the actions as buttons that act as their keys.

use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Clear, Paragraph};
use ratatui::Frame;
use tasktrail_client::app::agents::{AgentForm, PANEL_BRIEF, PANEL_MODEL, PANEL_TEMPLATE};
use tasktrail_client::app::App;
use tasktrail_client::keys::Key;
use tasktrail_client::mouse::Target;
use tasktrail_proto::AgentRole;

use crate::hits::Hits;
use crate::ui::{centered, choice_hits, clip, dialog_block, set_cursor, ACCENT, DIM, FAINT, KEY_BG, SELECTED_BG};

/// Width of the field labels.
const LABEL: usize = 11;

pub fn draw(frame: &mut Frame, app: &App, f: &AgentForm, area: Rect, hits: &mut Hits) {
    let width = area.width.saturating_sub(8).clamp(50, 96);
    let height = area.height.saturating_sub(4).clamp(18, 24);
    let rect = centered(area, width, height);
    hits.add(rect, Target::Dialog);
    frame.render_widget(Clear, rect);
    let block = dialog_block(match f.role {
        AgentRole::Planner => "Run the Planner",
        AgentRole::Worker => "Run the Worker",
    });
    let inner = block.inner(rect);
    frame.render_widget(block, rect);

    let title = app.model().and_then(|m| m.cards.get(&f.card)).map(|c| (c.code().to_string(), c.title.clone())).unwrap_or_default();
    let default_model = app.default_model(f.role).unwrap_or_else(|| "…".into());
    let model = match f.model_name() {
        Some(m) => m.to_string(),
        None => format!("default ({default_model})"),
    };
    let templates = app.brief_templates();
    let template = match &f.template {
        Some(name) => name.clone(),
        None if templates.is_empty() => "(none saved yet: Ctrl+T saves this one)".into(),
        None => "(the card's own)".into(),
    };
    let is_default = f.template.is_some() && f.template.as_deref() == app.default_brief();

    let [head, _, role, model_row, template_row, _, label, text, _, note, buttons] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(inner);

    let w = inner.width as usize;
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(format!(" {} ", title.0), Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)),
            Span::raw(clip(&title.1, w.saturating_sub(title.0.chars().count() + 3))),
        ])),
        head,
    );
    let what = match f.role {
        AgentRole::Planner => "turns the story into a plan; changes no code",
        AgentRole::Worker => "does the work in the card's worktree and commits it",
    };
    frame.render_widget(
        Paragraph::new(Line::from(vec![label_span(" Agent", false), Span::styled(f.role.name(), Style::default().add_modifier(Modifier::BOLD)), Span::styled(format!("  {what}"), Style::default().fg(DIM))])),
        role,
    );

    // The two choices, as ‹ value › like the other forms.
    let choice = |i: usize, value: &str| {
        let style = if f.field == i && f.naming.is_none() { Style::default().bg(SELECTED_BG).add_modifier(Modifier::BOLD) } else { Style::default() };
        Span::styled(format!("‹ {value} ›"), style)
    };
    frame.render_widget(Paragraph::new(Line::from(vec![label_span(" Model", f.field == PANEL_MODEL), choice(PANEL_MODEL, &model)])), model_row);
    let mut t = vec![label_span(" Template", f.field == PANEL_TEMPLATE), choice(PANEL_TEMPLATE, &template)];
    if is_default {
        t.push(Span::styled("  ★ default for every card", Style::default().fg(Color::Yellow)));
    } else if f.template.is_some() {
        t.push(Span::styled("  Ctrl+D make it the default", Style::default().fg(FAINT)));
    }
    frame.render_widget(Paragraph::new(Line::from(t)), template_row);
    // Lines of `inner`, for the hit map.
    let line_of = |r: Rect| (r.y - inner.y) as usize;
    choice_hits(
        hits,
        rect,
        &[
            (line_of(model_row), LABEL as u16, format!("‹ {model} ›").chars().count() as u16),
            (line_of(template_row), LABEL as u16, format!("‹ {template} ›").chars().count() as u16),
        ],
    );

    // The brief.
    let focused = f.field == PANEL_BRIEF && f.naming.is_none();
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            label_span(" Brief", focused),
            Span::styled("guidance the agent reads first, before the story", Style::default().fg(DIM)),
        ])),
        label,
    );
    hits.add(label.union(text), Target::Field { index: PANEL_BRIEF, step: 0 });
    let (row, col) = f.brief.cursor();
    let skip = row.saturating_sub(text.height.saturating_sub(1) as usize);
    let body: Vec<Line> = if f.brief.text().is_empty() && !focused {
        vec![Line::styled(" e.g. \"Read the existing tests first. Keep the public API. Ask before adding a dependency.\"", Style::default().fg(FAINT))]
    } else {
        f.brief.lines().into_iter().skip(skip).map(|l| Line::raw(format!(" {l}"))).collect()
    };
    frame.render_widget(Paragraph::new(Text::from(body)).bg(Color::Indexed(235)), text);
    if focused {
        set_cursor(frame, text, 1 + col as u16, (row - skip) as u16);
    }

    // A note: naming the template, why it can't run, or where the brief applies.
    match &f.naming {
        Some(name) => {
            let lead = " Save as template named: ";
            let [l, input] = Layout::horizontal([Constraint::Length(lead.chars().count() as u16), Constraint::Min(1)]).areas(note);
            frame.render_widget(Paragraph::new(lead).fg(ACCENT).add_modifier(Modifier::BOLD), l);
            frame.render_widget(Paragraph::new(format!(" {}", name.text())).bg(SELECTED_BG), input);
            set_cursor(frame, input, 1 + name.cursor() as u16, 0);
        }
        None => {
            let line = match &f.blocked {
                Some(why) => Line::styled(format!(" ⚠ The {} can't start: {why}", f.role.name()), Style::default().fg(Color::Yellow)),
                None => Line::styled(" The brief is used when the agent starts fresh; a resumed agent keeps its conversation.", Style::default().fg(FAINT)),
            };
            frame.render_widget(Paragraph::new(line), note);
        }
    }

    // Buttons that act as their keys.
    let mut x = buttons.x + 1;
    let mut spans = vec![Span::raw(" ")];
    let run_style = if f.blocked.is_some() { Style::default().fg(DIM).bg(KEY_BG) } else { Style::default().fg(Color::Black).bg(ACCENT).add_modifier(Modifier::BOLD) };
    for (text, key, style) in [
        (format!(" ▶ Run the {}  Ctrl+R ", f.role.name()), AgentForm::RUN, run_style),
        (" Save  Ctrl+S ".to_string(), AgentForm::SAVE, Style::default().fg(Color::Indexed(252)).bg(KEY_BG)),
        (" Save as template  Ctrl+T ".to_string(), AgentForm::SAVE_TEMPLATE, Style::default().fg(Color::Indexed(252)).bg(KEY_BG)),
    ] {
        let n = text.chars().count() as u16;
        if x + n > buttons.right() {
            break;
        }
        button_hit(hits, Rect { x, width: n, ..buttons }, key);
        spans.push(Span::styled(text, style));
        spans.push(Span::raw("  "));
        x += n + 2;
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), buttons);
}

fn label_span(text: &str, focused: bool) -> Span<'static> {
    let style = if focused { Style::default().fg(ACCENT).add_modifier(Modifier::BOLD) } else { Style::default().fg(DIM) };
    Span::styled(format!("{text:<LABEL$}"), style)
}

fn button_hit(hits: &mut Hits, rect: Rect, key: Key) {
    hits.add(rect, Target::Key(key));
}

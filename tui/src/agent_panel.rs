//! The Run agent panel: who runs on a card, with which CLI (Claude, opencode, Codex) and
//! model, and the card's prompt, laid out in the prompt's own order: [instruction]
//! [template][story] (PLAN.md, section 20). The actions are buttons that act as their
//! keys; a template is written in an editor drawn over the panel.

use ratatui::layout::{Constraint, Layout, Margin, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Clear, Paragraph};
use ratatui::Frame;
use tasktrail_client::app::agents::{
    AgentForm, RunKind, TemplateEditor, EDIT_KIND, EDIT_NAME, EDIT_TEXT, PANEL_EFFORT, PANEL_INSTRUCTION, PANEL_MODEL, PANEL_PROVIDER, PANEL_TEMPLATE,
};
use tasktrail_client::app::App;
use tasktrail_client::keys::Key;
use tasktrail_client::mouse::Target;
use tasktrail_client::text::TextArea;
use tasktrail_client::width as tw;
use tasktrail_proto::{AgentRole, Provider, TaskKind};

use crate::hits::Hits;
use crate::ui::{centered, choice_hits, clip, dialog_block, set_cursor, ACCENT, DIM, FAINT, KEY_BG, SELECTED_BG};

/// Width of the field labels.
const LABEL: usize = 15;
const READY: Color = Color::Green;

pub fn draw(frame: &mut Frame, app: &App, f: &AgentForm, area: Rect, hits: &mut Hits) {
    let width = area.width.saturating_sub(8).clamp(50, 100);
    let height = area.height.saturating_sub(4).clamp(24, 32);
    let rect = centered(area, width, height);
    hits.add(rect, Target::Dialog);
    frame.render_widget(Clear, rect);
    let title = format!("Run the {}", f.role.name());
    let block = dialog_block(&title);
    let inner = block.inner(rect);
    frame.render_widget(block, rect);

    let card = app.model().and_then(|m| m.cards.get(&f.card));
    let title = card.map(|c| (c.code().to_string(), c.title.clone())).unwrap_or_default();
    let default_model = app.default_model(f.provider, f.role).unwrap_or_else(|| "its own".into());
    let model_text = f.model.text();
    let model = if model_text.trim().is_empty() { format!("default ({default_model})") } else { model_text.clone() };
    let kind_word = match f.kind {
        TaskKind::Task => "story",
        TaskKind::Issue => "issue",
    };
    let chosen = f.template.as_deref().and_then(|n| app.templates().iter().find(|t| t.name == n));
    let template = match (&f.template, app.templates_for(f.kind).is_empty()) {
        (Some(name), _) => name.clone(),
        (None, true) => format!("(no {kind_word} templates yet: Ctrl+T writes one)"),
        (None, false) => "(none)".into(),
    };
    let is_default = f.template.is_some() && f.template.as_deref() == app.default_template(f.kind);

    let [head, _, role, provider_row, model_row, effort_row, run_row, _, prompt_head, label, text, template_row, preview, story_row, _, note, buttons] =
        Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(1),
            Constraint::Length(2),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(inner);

    let w = inner.width as usize;
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(format!(" {} ", title.0), Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)),
            Span::raw(clip(&title.1, w.saturating_sub(tw::width(&title.0) + 3))),
        ])),
        head,
    );
    let what = match f.role {
        AgentRole::Planner => "turns the story into a plan; changes no code",
        AgentRole::Worker => "does the work in the card's worktree and commits it",
        AgentRole::Reviewer => "reviews the work against the plan, runs the tests, approves it or sends it back",
        AgentRole::Custom(_) => "your agent: does the job you wrote for it on this board, then moves the card on or sends it back",
    };
    frame.render_widget(
        Paragraph::new(Line::from(vec![label_span(" Agent", false), Span::styled(f.role.name(), Style::default().add_modifier(Modifier::BOLD)), Span::styled(format!("  {what}"), Style::default().fg(DIM))])),
        role,
    );

    // The choices, as ‹ value › like the other forms.
    let editing = f.editor.is_some();
    let choice = |i: usize, value: &str| {
        let style = if f.field == i && !editing { Style::default().bg(SELECTED_BG).add_modifier(Modifier::BOLD) } else { Style::default() };
        Span::styled(format!("‹ {value} ›"), style)
    };

    // Provider: the choice, then every CLI with whether it is installed.
    let provider = f.provider.name();
    let mut p = vec![label_span(" Provider", f.field == PANEL_PROVIDER), choice(PANEL_PROVIDER, provider), Span::raw("  ")];
    for each in Provider::ALL {
        let (mark, color) = match app.provider_info(each) {
            None => ("…", FAINT),
            Some(i) if i.installed() => ("✓", Color::Green),
            Some(_) => ("✗", Color::Red),
        };
        let name = if each == f.provider { Style::default().add_modifier(Modifier::BOLD) } else { Style::default().fg(DIM) };
        p.push(Span::styled(each.name(), name));
        p.push(Span::styled(format!(" {mark}  "), Style::default().fg(color)));
    }
    frame.render_widget(Paragraph::new(Line::from(p)), provider_row);

    // Model: a choice that is also typed into (to search, or to name any model).
    let focused_model = f.field == PANEL_MODEL && !editing;
    let choices = app.model_choices(f.provider);
    let hint = if !f.query.is_empty() {
        let q = f.query.to_lowercase();
        let n = choices.iter().filter(|m| m.to_lowercase().contains(&q)).count();
        format!("  {n} match \"{}\" · ← → to choose", f.query)
    } else if choices.is_empty() {
        "  type a model name, or leave it for the default".into()
    } else if focused_model {
        format!("  ← → {} models · type to search", choices.len())
    } else {
        String::new()
    };
    frame.render_widget(
        Paragraph::new(Line::from(vec![label_span(" Model", focused_model), choice(PANEL_MODEL, &model), Span::styled(hint, Style::default().fg(FAINT))])),
        model_row,
    );
    if focused_model && !model_text.is_empty() {
        set_cursor(frame, model_row, (LABEL + 2 + f.model.cursor_cells()) as u16, 0);
    }

    // Effort: this card's only.
    let runs_on = f.model_name().or_else(|| app.default_model(f.provider, f.role)).unwrap_or_default();
    let efforts = app.effort_choices(f.provider, &runs_on);
    let effort = match f.effort.as_str() {
        "" if efforts.is_empty() => "none".to_string(),
        "" => format!("default ({})", app.default_effort(f.role).unwrap_or_else(|| "its own".into())),
        level => level.to_string(),
    };
    let hint = if efforts.is_empty() {
        format!("  {} takes no effort", if f.provider == Provider::Opencode || runs_on.is_empty() { f.provider.name() } else { &runs_on })
    } else if !f.effort.is_empty() && !efforts.contains(&f.effort) {
        format!("  ⚠ {runs_on} takes {}", efforts.join(", "))
    } else {
        format!("  {} · this card only", efforts.join(" "))
    };
    frame.render_widget(
        Paragraph::new(Line::from(vec![label_span(" Effort", f.field == PANEL_EFFORT && !editing), choice(PANEL_EFFORT, &effort), Span::styled(hint, Style::default().fg(FAINT))])),
        effort_row,
    );

    // What Run will do: can't (not installed), resume, or a new session.
    let run_line = match app.provider_problem(f.provider) {
        Some(problem) => Line::styled(format!("{:LABEL$}⚠ {} is {problem}", "", f.provider.name()), Style::default().fg(Color::Yellow)),
        None => {
            let mut t = match app.run_kind(f) {
                RunKind::New => String::new(),
                RunKind::Resume => "↻ resumes its earlier session (the prompt is used when it starts fresh)".into(),
                RunKind::Fresh(p) if p != f.provider => format!("a new {} session starts; the {} one stays in the timeline", f.provider.name(), p.name()),
                RunKind::Fresh(_) => "a new session starts (the model changed)".into(),
            };
            if let Some(board) = app.moves_for(&f.card, f.role) {
                let first = format!("the card moves to {board} first (the {} works only there)", f.role.name());
                t = if t.is_empty() { first } else { format!("{first} · {t}") };
            }
            if f.provider == Provider::Codex {
                let tip = "first time: type /hooks in Codex and trust TaskTrail's, so the card can follow it";
                t = if t.is_empty() { tip.to_string() } else { format!("{t} · {tip}") };
            }
            if let Some(old) = app.old_cli(f.provider) {
                t = format!("⚠ {old}{}{t}", if t.is_empty() { "" } else { " · " });
            }
            let unmet = app.unmet_capabilities(f.provider, f.role);
            if !unmet.is_empty() {
                t = format!("⚠ {} {}{}{t}", f.provider.name(), unmet.join(", "), if t.is_empty() { "" } else { " · " });
            }
            Line::styled(format!("{:LABEL$}{}", "", clip(&t, w.saturating_sub(LABEL + 1))), Style::default().fg(DIM))
        }
    };
    frame.render_widget(Paragraph::new(run_line), run_row);

    // --- the prompt, in its own order ---
    let rule = "─".repeat(w.saturating_sub(40));
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" Prompt ", Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)),
            Span::styled("[instruction] [template] [story] ", Style::default().fg(DIM)),
            Span::styled(rule, Style::default().fg(FAINT)),
        ])),
        prompt_head,
    );

    // 1. The instruction.
    let focused = f.field == PANEL_INSTRUCTION && !editing;
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            label_span(" 1 Instruction", focused),
            Span::styled("optional · your own words, read first", Style::default().fg(DIM)),
        ])),
        label,
    );
    hits.add(label.union(text), Target::Field { index: PANEL_INSTRUCTION, step: 0 });
    draw_text_area(frame, &f.instruction, text, focused, " e.g. \"Keep the public API. Ask before adding a dependency.\"");

    // 2. The template, with the start of its text.
    let mut t = vec![label_span(" 2 Template", f.field == PANEL_TEMPLATE && !editing), choice(PANEL_TEMPLATE, &template)];
    if is_default {
        t.push(Span::styled(format!("  ★ default for {}", if kind_word == "story" { "stories" } else { "issues" }), Style::default().fg(Color::Yellow)));
    } else if f.template.is_some() {
        t.push(Span::styled("  Ctrl+D make it the default", Style::default().fg(FAINT)));
    }
    frame.render_widget(Paragraph::new(Line::from(t)), template_row);
    let template_w = tw::width(&format!("‹ {template} ›")) as u16;
    let row = Rect { height: 1, ..template_row };
    hits.add(row, Target::Field { index: PANEL_TEMPLATE, step: 0 });
    hits.add(Rect { x: row.x + LABEL as u16, width: 2, ..row }.intersection(row), Target::Field { index: PANEL_TEMPLATE, step: -1 });
    hits.add(Rect { x: row.x + LABEL as u16 + template_w.saturating_sub(2), width: 2, ..row }.intersection(row), Target::Field { index: PANEL_TEMPLATE, step: 1 });
    let preview_lines: Vec<Line> = match chosen {
        Some(t) => t.text.lines().filter(|l| !l.trim().is_empty()).take(2).map(|l| Line::styled(format!("{:LABEL$}{}", "", clip(l, w.saturating_sub(LABEL + 1))), Style::default().fg(DIM))).collect(),
        None => vec![Line::styled(format!("{:LABEL$}Ctrl+T writes a template · Ctrl+E edits the chosen one", ""), Style::default().fg(FAINT))],
    };
    frame.render_widget(Paragraph::new(preview_lines), preview);

    // 3. The story.
    let source = match card.and_then(|c| c.tracker.as_ref()) {
        Some(t) => format!("from {} {}", t.adapter.to_uppercase().replace("VIVAOS", "VivaOS"), t.code),
        None => "the card's own story".into(),
    };
    let story = app.card.as_ref().filter(|v| v.id == f.card).and_then(|v| v.story.as_deref());
    let (detail, warn) = match story.map(|s| s.split_whitespace().count()) {
        Some(0) => (" · ⚠ no story yet: the card can't be ready".to_string(), true),
        Some(n) => (format!(" · {n} words"), false),
        None => (String::new(), false),
    };
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            label_span(" 3 Story", false),
            Span::raw(source),
            Span::styled(detail, Style::default().fg(if warn { Color::Yellow } else { DIM })),
        ])),
        story_row,
    );

    // Ready, or what is missing; or why it can't run.
    let unchanged = f.template.as_deref() == card.and_then(|c| c.template.as_deref())
        && f.instruction.text().trim() == card.and_then(|c| c.instruction.as_deref()).unwrap_or("").trim();
    let ready_now = card.is_some_and(|c| app.prompt_ready(c)) && unchanged;
    let line = match (&f.blocked, &f.template) {
        (Some(why), _) => Line::styled(format!(" ⚠ The {} can't start: {why}", f.role.name()), Style::default().fg(Color::Yellow)),
        (None, _) if ready_now => Line::styled(" ● Ready: the prompt is saved", Style::default().fg(READY).add_modifier(Modifier::BOLD)),
        (None, Some(_)) => Line::styled(" ○ Ctrl+S saves the prompt and marks the card ready", Style::default().fg(ACCENT)),
        (None, None) => Line::styled(" ○ A template is optional: Ctrl+R runs with the story as it is", Style::default().fg(DIM)),
    };
    frame.render_widget(Paragraph::new(line), note);

    // Buttons that act as their keys.
    let mut x = buttons.x + 1;
    let mut spans = vec![Span::raw(" ")];
    let cant_run = f.blocked.is_some() || app.provider_problem(f.provider).is_some();
    let run_style = if cant_run { Style::default().fg(DIM).bg(KEY_BG) } else { Style::default().fg(Color::Black).bg(ACCENT).add_modifier(Modifier::BOLD) };
    let key_style = Style::default().fg(Color::Indexed(252)).bg(KEY_BG);
    for (text, key, style) in [
        (format!(" ▶ Run the {}  Ctrl+R ", f.role.name()), AgentForm::RUN, run_style),
        (" Save prompt  Ctrl+S ".to_string(), AgentForm::SAVE, key_style),
        (" New template  Ctrl+T ".to_string(), AgentForm::NEW_TEMPLATE, key_style),
        (" Edit template  Ctrl+E ".to_string(), AgentForm::EDIT_TEMPLATE, key_style),
    ] {
        let n = text.chars().count() as u16;
        if x + n > buttons.right() {
            break;
        }
        if !editing {
            button_hit(hits, Rect { x, width: n, ..buttons }, key);
        }
        spans.push(Span::styled(text, style));
        spans.push(Span::raw("  "));
        x += n + 2;
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), buttons);

    // Choices the mouse can step (provider, model, effort: fields 0 to 2).
    let line_of = |r: Rect| (r.y - inner.y) as usize;
    if !editing {
        choice_hits(
            hits,
            rect,
            &[
                (line_of(provider_row), LABEL as u16, tw::width(&format!("‹ {provider} ›")) as u16),
                (line_of(model_row), LABEL as u16, tw::width(&format!("‹ {model} ›")) as u16),
                (line_of(effort_row), LABEL as u16, tw::width(&format!("‹ {effort} ›")) as u16),
            ],
        );
    }

    if let Some(e) = &f.editor {
        draw_editor(frame, e, rect.inner(Margin { horizontal: 3, vertical: 3 }), hits);
    }
}

/// A template being written, over the panel.
fn draw_editor(frame: &mut Frame, e: &TemplateEditor, area: Rect, hits: &mut Hits) {
    hits.add(area, Target::Dialog);
    frame.render_widget(Clear, area);
    let title = match &e.original {
        Some(name) => format!("Edit template \"{name}\""),
        None => "New prompt template".to_string(),
    };
    let block = dialog_block(&title);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let [name_row, kind_row, _, label, text, _, note] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(inner);
    let name_focus = e.field == EDIT_NAME;
    frame.render_widget(
        Paragraph::new(Line::from(vec![label_span(" Name", name_focus), Span::styled(format!(" {} ", e.name.text()), Style::default().bg(SELECTED_BG))])),
        name_row,
    );
    if name_focus {
        set_cursor(frame, name_row, (LABEL + 1 + e.name.cursor_cells()) as u16, 0);
    }
    let kind_focus = e.field == EDIT_KIND;
    let kind_style = if kind_focus { Style::default().bg(SELECTED_BG).add_modifier(Modifier::BOLD) } else { Style::default() };
    frame.render_widget(
        Paragraph::new(Line::from(vec![label_span(" For", kind_focus), Span::styled(format!("‹ {} ›", e.kind.label()), kind_style)])),
        kind_row,
    );
    let text_focus = e.field == EDIT_TEXT;
    frame.render_widget(
        Paragraph::new(Line::from(vec![label_span(" Text", text_focus), Span::styled("goes between your instruction and the story", Style::default().fg(DIM))])),
        label,
    );
    for (i, r) in [name_row, kind_row].into_iter().enumerate() {
        hits.add(r, Target::Field { index: i, step: 0 });
    }
    hits.add(label.union(text), Target::Field { index: EDIT_TEXT, step: 0 });
    draw_text_area(frame, &e.text, text, text_focus, " e.g. \"Plan this story in small steps; list the files you will touch and the tests to add.\"");
    frame.render_widget(Paragraph::new(" Ctrl+S save the template · Tab next field · Esc back").fg(DIM), note);
}

/// A multi-line text box with its cursor, or a dim example while empty.
/// Long lines wrap at the box's edge.
fn draw_text_area(frame: &mut Frame, area: &TextArea, rect: Rect, focused: bool, example: &str) {
    let width = crate::ui::wrap_width(rect);
    area.set_width(width);
    let (rows, (row, col)) = area.layout(width);
    let skip = row.saturating_sub(rect.height.saturating_sub(1) as usize);
    let body: Vec<Line> = if area.text().is_empty() && !focused {
        vec![Line::styled(example.to_string(), Style::default().fg(FAINT))]
    } else {
        rows.into_iter().skip(skip).map(|r| Line::raw(format!(" {}", r.text))).collect()
    };
    frame.render_widget(Paragraph::new(Text::from(body)).bg(Color::Indexed(235)), rect);
    if focused {
        set_cursor(frame, rect, 1 + col as u16, (row - skip) as u16);
    }
}

fn label_span(text: &str, focused: bool) -> Span<'static> {
    let style = if focused { Style::default().fg(ACCENT).add_modifier(Modifier::BOLD) } else { Style::default().fg(DIM) };
    Span::styled(format!("{text:<LABEL$}"), style)
}

fn button_hit(hits: &mut Hits, rect: Rect, key: Key) {
    hits.add(rect, Target::Key(key));
}

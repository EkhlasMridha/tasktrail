//! The Run agent panel: who runs on a card, with which CLI (Claude, opencode, Codex) and
//! model, and the card's prompt: one box, with `{{card.…}}` where the story, the template
//! and the rest go (PLAN.md, section 58). The actions are buttons that act as their keys; a
//! template is written in an editor drawn over the panel, as is the preview.

use ratatui::layout::{Constraint, Layout, Margin, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Clear, Paragraph};
use ratatui::Frame;
use tasktrail_client::app::agents::{
    AgentForm, Preview, RunKind, TemplateEditor, EDIT_KIND, EDIT_NAME, EDIT_TEXT, PANEL_EFFORT, PANEL_MODEL, PANEL_PROMPT, PANEL_PROVIDER, PANEL_TEMPLATE,
};
use tasktrail_client::app::App;
use tasktrail_client::keys::Key;
use tasktrail_client::mouse::Target;
use tasktrail_client::prompt_box::PromptBox;
use tasktrail_client::width as tw;
use tasktrail_core::prompt::{self, TokenKind};
use tasktrail_proto::{AgentRole, Provider, TaskKind};

use crate::hits::Hits;
use crate::ui::{centered, choice_hits, clip, dialog_block, paint_typed, set_cursor, ACCENT, DIM, FAINT, KEY_BG, SELECTED_BG};

/// Width of the field labels.
const LABEL: usize = 15;
const READY: Color = Color::Green;
/// The box's text starts after its `> `.
const MARK: u16 = 2;
/// The rows of the panel that aren't the prompt's box.
const OTHER_ROWS: u16 = 15;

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

    // The box grows with its text, down to the buttons.
    let rows = f.prompt.area.layout(box_width(inner)).0.len() as u16;
    let box_rows = rows.max(4).min(inner.height.saturating_sub(OTHER_ROWS)).max(3);
    let [head, _, role, provider_row, model_row, effort_row, run_row, _, prompt_head, text, _, template_row, preview, note, _, buttons] =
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
            Constraint::Length(box_rows),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(2),
            Constraint::Length(1),
            Constraint::Min(0),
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

    // --- the prompt ---
    let prompt_focus = f.field == PANEL_PROMPT && !editing;
    let head_style = if prompt_focus { Style::default().fg(ACCENT).add_modifier(Modifier::BOLD) } else { Style::default().add_modifier(Modifier::BOLD) };
    let hint = "what the agent is told · {{ inserts the story, the template… ";
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" Prompt ", head_style),
            Span::styled(hint, Style::default().fg(DIM)),
            Span::styled("─".repeat(w.saturating_sub(tw::width(hint) + 9)), Style::default().fg(FAINT)),
        ])),
        prompt_head,
    );
    hits.add(prompt_head, Target::Field { index: PANEL_PROMPT, step: 0 });

    // The template, with the start of its text.
    let mut t = vec![label_span(" Template", f.field == PANEL_TEMPLATE && !editing), choice(PANEL_TEMPLATE, &template)];
    if !prompt::uses(&f.prompt.text(), prompt::TEMPLATE) {
        t.push(Span::styled("  not used: {{card.template}} isn't in the prompt", Style::default().fg(FAINT)));
    } else if is_default {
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

    // What is wrong or missing, else whether it is saved.
    let ready_now = card.is_some_and(|c| app.prompt_ready(c)) && f.prompt_unchanged();
    let template_text = chosen.map(|t| t.text.as_str()).unwrap_or("");
    let has_story = prompt::uses(&f.prompt.text(), prompt::STORY) || (prompt::uses(&f.prompt.text(), prompt::TEMPLATE) && prompt::uses(template_text, prompt::STORY));
    let warn = |t: String| Line::styled(clip(&format!(" ⚠ {t}"), w), Style::default().fg(Color::Yellow));
    let line = if let Some(why) = &f.blocked {
        warn(format!("The {} can't start: {why}", f.role.name()))
    } else if let Some(why) = f.prompt.problem().filter(|_| !(prompt_focus && f.suggesting())) {
        Line::styled(clip(&format!(" ✗ {why}"), w), Style::default().fg(Color::Red))
    } else if let Some((it, ours)) = prompt::near(&f.prompt.text()) {
        warn(format!("{it} is sent as it is: did you mean {{{{{ours}}}}}?"))
    } else if card.is_some_and(|c| !c.has_story) {
        warn("no story yet: the card can't be ready".into())
    } else if let Some(name) = app.empty_vars(f).first() {
        warn(format!("{{{{{name}}}}} is empty for now: nothing is sent for it"))
    } else if !has_story {
        Line::styled(clip(" ○ The story isn't in your text: TaskTrail gives it after it", w), Style::default().fg(DIM))
    } else if ready_now {
        Line::styled(" ● Ready: the prompt is saved", Style::default().fg(READY).add_modifier(Modifier::BOLD))
    } else {
        Line::styled(" ○ Ctrl+S saves the prompt and marks the card ready", Style::default().fg(ACCENT))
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
        (" Preview  Ctrl+P ".to_string(), AgentForm::PREVIEW, key_style),
        (" New template  Ctrl+T ".to_string(), AgentForm::NEW_TEMPLATE, key_style),
        (" Edit  Ctrl+E ".to_string(), AgentForm::EDIT_TEMPLATE, key_style),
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

    // Last, as the list of variables goes over what is below the box.
    let facts = |name: &str| fact(app, f, name);
    let example = " e.g. Keep the public API. {{ inserts the story";
    draw_box(frame, &f.prompt, text, inner, prompt_focus && f.preview.is_none(), example, PANEL_PROMPT, &facts, hits);
    if let Some(p) = &f.preview {
        draw_preview(frame, p, rect.inner(Margin { horizontal: 2, vertical: 2 }), hits);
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
        Paragraph::new(Line::from(vec![label_span(" Text", text_focus), Span::styled("goes where the prompt has {{card.template}} · {{ inserts the title, story…", Style::default().fg(DIM))])),
        label,
    );
    for (i, r) in [name_row, kind_row].into_iter().enumerate() {
        hits.add(r, Target::Field { index: i, step: 0 });
    }
    hits.add(label, Target::Field { index: EDIT_TEXT, step: 0 });
    let line = match e.text.problem().filter(|_| e.text.suggestions().is_empty()) {
        Some(why) => Line::styled(clip(&format!(" ✗ {why}"), inner.width as usize), Style::default().fg(Color::Red)),
        None => Line::styled(" Ctrl+S save the template · Tab next field · Esc back", Style::default().fg(DIM)),
    };
    frame.render_widget(Paragraph::new(line), note);
    let example = " e.g. Plan this story in small steps; list the files you will touch and the tests to add.";
    draw_box(frame, &e.text, text, inner, text_focus, example, EDIT_TEXT, &|_| None, hits);
}

/// The prompt as the agent gets it, over the panel.
fn draw_preview(frame: &mut Frame, p: &Preview, area: Rect, hits: &mut Hits) {
    hits.add(area, Target::Dialog);
    frame.render_widget(Clear, area);
    let block = dialog_block("What the agent gets");
    let inner = block.inner(area).inner(Margin { horizontal: 1, vertical: 0 });
    frame.render_widget(block, area);
    let [body, note] = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(inner);
    let Some(text) = &p.text else {
        frame.render_widget(Paragraph::new("…").fg(DIM), body);
        return;
    };
    let rows = text.layout(body.width.max(1) as usize).0;
    let top = p.scroll.get().min(rows.len().saturating_sub(body.height as usize));
    p.scroll.set(top);
    let below = rows.len().saturating_sub(top + body.height as usize);
    let lines: Vec<Line> = rows.into_iter().skip(top).take(body.height as usize).map(|r| Line::raw(r.text)).collect();
    frame.render_widget(Paragraph::new(Text::from(lines)), body);
    let more = if below > 0 { format!("↓ {below} more rows · ") } else { String::new() };
    frame.render_widget(Paragraph::new(format!("{more}then its job and rules, from TaskTrail · Esc back")).fg(DIM), note);
}

/// What a variable stands for on this card, for the list.
fn fact(app: &App, f: &AgentForm, name: &str) -> Option<String> {
    let card = app.model()?.cards.get(&f.card)?;
    match name {
        prompt::STORY => {
            let from = match &card.tracker {
                Some(t) => format!("from {} {}", t.adapter.to_uppercase().replace("VIVAOS", "VivaOS"), t.code),
                None => "the card's own".into(),
            };
            let words = app.card.as_ref().filter(|v| v.id == f.card).and_then(|v| v.story.as_deref()).map(|s| s.split_whitespace().count());
            Some(match words {
                _ if !card.has_story => "no story yet".into(),
                Some(n) => format!("{n} words, {from}"),
                None => from,
            })
        }
        prompt::TEMPLATE => Some(f.template.clone().or_else(|| app.default_template(f.kind).map(str::to_string)).unwrap_or_else(|| "none chosen".into())),
        prompt::TITLE => Some(card.title.clone()),
        prompt::CODE => Some(card.code().to_string()),
        prompt::BRANCH => Some(card.workspace.as_ref().map(|w| w.branch.clone()).unwrap_or_else(|| "no branch yet".into())),
        _ => None,
    }
}

/// The columns the box's text wraps at: its mark, and a cell for the cursor at the end.
fn box_width(rect: Rect) -> usize {
    rect.width.saturating_sub(MARK + 1).max(1) as usize
}

/// A box to write a prompt in, like a CLI's: `> `, the variables coloured, and the list of
/// them while one is typed. `within`: where the list may go.
#[allow(clippy::too_many_arguments)]
fn draw_box(frame: &mut Frame, b: &PromptBox, rect: Rect, within: Rect, focused: bool, example: &str, index: usize, facts: &dyn Fn(&str) -> Option<String>, hits: &mut Hits) {
    let width = box_width(rect);
    b.area.set_width(width);
    let (rows, (row, col)) = b.area.layout(width);
    let skip = b.area.first_row(row, rows.len(), rect.height.max(1) as usize);
    let mark = Style::default().fg(if focused { ACCENT } else { DIM }).add_modifier(Modifier::BOLD);
    let empty = b.text().is_empty();
    let source = b.area.lines();
    let tokens: Vec<Vec<prompt::Token>> = source.iter().map(|l| prompt::tokens(l)).collect();
    let mut body: Vec<Line> = Vec::new();
    for (i, r) in rows.iter().enumerate().skip(skip).take(rect.height as usize) {
        let mut spans = vec![Span::styled(if i == 0 { "> " } else { "  " }, mark)];
        // Runs of letters of one style; a variable may go on from the row above.
        let style_at = |c: usize| {
            tokens[r.line].iter().find(|t| (t.start..t.end).contains(&c)).map_or(Style::default(), |t| match t.kind {
                TokenKind::Known(_) => Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
                TokenKind::Near { .. } => Style::default().fg(Color::Yellow),
                TokenKind::Open if focused && !b.suggestions().is_empty() => Style::default().fg(ACCENT),
                TokenKind::Wrong { .. } | TokenKind::Open => Style::default().fg(Color::Red).add_modifier(Modifier::UNDERLINED),
            })
        };
        let mut run = String::new();
        let mut style = Style::default();
        for (k, ch) in r.text.chars().enumerate() {
            let s = style_at(r.start + k);
            if s != style && !run.is_empty() {
                spans.push(Span::styled(std::mem::take(&mut run), style));
            }
            style = s;
            run.push(ch);
        }
        spans.push(Span::styled(run, style));
        if empty {
            spans.push(Span::styled(example.trim_start().to_string(), Style::default().fg(FAINT)));
        }
        body.push(Line::from(spans));
    }
    frame.render_widget(Paragraph::new(Text::from(body)).bg(Color::Indexed(235)), rect);
    for (y, r) in rows.iter().skip(skip).take(rect.height as usize).enumerate() {
        if let Some(cells) = b.area.selection_cells(r) {
            paint_typed(frame, Rect { x: rect.x + MARK - 1, y: rect.y + y as u16, width: rect.width - (MARK - 1), height: 1 }, cells);
        }
    }
    hits.add(Rect { x: rect.x + MARK, width: rect.width.saturating_sub(MARK), ..rect }, Target::Typed { index, row: skip, col: 0 });
    if !focused {
        return;
    }
    set_cursor(frame, rect, MARK + col as u16, (row - skip) as u16);
    draw_suggestions(frame, b, rect.y + (row - skip) as u16, rect.x + MARK + col as u16, within, facts);
}

/// The variables that fit, under the cursor's row (over it when there is no room).
fn draw_suggestions(frame: &mut Frame, b: &PromptBox, y: u16, x: u16, within: Rect, facts: &dyn Fn(&str) -> Option<String>) {
    let list = b.suggestions();
    if list.is_empty() {
        return;
    }
    let name_w = list.iter().map(|v| v.name.len() + 4).max().unwrap_or(0);
    let lines: Vec<(String, String)> = list.iter().map(|v| (format!(" {:<name_w$}", format!("{{{{{}}}}}", v.name)), facts(v.name).map_or(v.what.to_string(), |f| format!("{} · {f}", v.what)))).collect();
    let width = lines.iter().map(|(n, w)| tw::width(n) + tw::width(w) + 3).max().unwrap_or(0).min(within.width as usize) as u16;
    let height = (lines.len() as u16).min(within.height);
    let x = x.min(within.right().saturating_sub(width)).max(within.x);
    let y = if y + 1 + height <= within.bottom() { y + 1 } else { y.saturating_sub(height).max(within.y) };
    let rect = Rect { x, y, width, height };
    frame.render_widget(Clear, rect);
    let picked = b.picked();
    let shown: Vec<Line> = lines
        .into_iter()
        .enumerate()
        .map(|(i, (name, what))| {
            let what = clip(&what, (width as usize).saturating_sub(tw::width(&name) + 3));
            let line = Line::from(vec![Span::styled(name, Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)), Span::styled(format!("  {what}"), Style::default().fg(DIM))]);
            if i == picked { line.style(Style::default().bg(SELECTED_BG)) } else { line }
        })
        .collect();
    frame.render_widget(Paragraph::new(Text::from(shown)).bg(KEY_BG), rect);
}

fn label_span(text: &str, focused: bool) -> Span<'static> {
    let style = if focused { Style::default().fg(ACCENT).add_modifier(Modifier::BOLD) } else { Style::default().fg(DIM) };
    Span::styled(format!("{text:<LABEL$}"), style)
}

fn button_hit(hits: &mut Hits, rect: Rect, key: Key) {
    hits.add(rect, Target::Key(key));
}

//! Drawing only: turns `tasktrail-client` state into Ratatui widgets.

use ratatui::layout::{Alignment, Constraint, Flex, Layout, Margin, Position, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{
    Block, BorderType, Borders, Clear, List, ListItem, ListState, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState, Wrap,
};
use ratatui::Frame;
use tasktrail_client::select;
use tasktrail_client::width as tw;
use tasktrail_client::app::{App, Dialog, Field, ProjectStatus, Screen, HELP};
use tasktrail_client::board::{Column, ColumnKind};
use tasktrail_client::columns::{AddColumnForm, BoardField, BoardForm, ColumnType, LIMITS};
use tasktrail_client::mouse::Target;
use tasktrail_client::app::settings_edit::{option_label, Editor, SaveState, SettingEdit};
use tasktrail_client::settings::{self as cfg, GroupRow, Tab};
use tasktrail_client::work::{NewField, WorkForm, WorkTab};
use tasktrail_proto::{AgentRole, BranchNeed, Placement, PlacementState};
use tasktrail_proto::{self as proto, AgentStatus, CellStyle};

use crate::hits::Hits;
use crate::textview;

/// Narrowest a board column gets; past that the board scrolls sideways.
const MIN_COLUMN: u16 = 24;
/// Width of the "add a column" slot after the last column, when there is room for it.
const GHOST_COLUMN: u16 = 20;
/// A minimized column: its borders and one letter per row.
const MINIMIZED_COLUMN: u16 = 3;

pub(crate) const DIM: Color = Color::Indexed(245);
pub(crate) const ACCENT: Color = Color::Indexed(75);
pub(crate) const SELECTED_BG: Color = Color::Indexed(238);
const BAR_BG: Color = Color::Indexed(236);
const BAR_FG: Color = Color::Indexed(252);
pub(crate) const FAINT: Color = Color::Indexed(240);
/// Key chips in the footer and the help.
pub(crate) const KEY_BG: Color = Color::Indexed(239);
const KEY_FG: Color = Color::Indexed(117);

/// Hint phrases that start with a plain word, not a key.
const PLAIN_WORDS: [&str; 5] = ["type", "any", "fix", "every", "drag"];

pub fn main_area(size: Rect) -> Rect {
    let [_, main, _] = layout(size);
    main
}

fn layout(area: Rect) -> [Rect; 3] {
    Layout::vertical([Constraint::Length(1), Constraint::Min(0), Constraint::Length(1)]).areas(area)
}

/// Draws a frame; returns where it put what can be clicked.
pub fn draw(frame: &mut Frame, app: &App) -> Hits {
    let mut hits = Hits::default();
    let [top, main, bottom] = layout(frame.area());
    let bar = Style::default().bg(BAR_BG).fg(BAR_FG);

    frame.render_widget(Paragraph::new(header(app, top, &mut hits)).style(bar), top);

    if app.attached.is_some() {
        draw_terminal(frame, app, main, &mut hits);
    } else {
        match app.screen {
            Screen::Sessions => draw_sessions(frame, app, main, &mut hits),
            Screen::Settings => draw_settings(frame, app, main, &mut hits),
            Screen::Card => draw_card(frame, app, main, &mut hits),
            Screen::Resolver => crate::resolve_ui::draw_resolver(frame, app, main, &mut hits),
            Screen::Jobs => draw_jobs(frame, app, main, &mut hits),
            Screen::Archive => draw_archive(frame, app, main, &mut hits),
            Screen::Board => match &app.project {
                ProjectStatus::Open(_) => draw_board(frame, app, main, &mut hits),
                ProjectStatus::Loading => {
                    frame.render_widget(Paragraph::new("\n  Opening the project…").fg(DIM), main)
                }
                ProjectStatus::Missing { reason, repo_root } => draw_missing(frame, reason, repo_root.as_deref(), main),
            },
        }
        if let Some(dialog) = &app.dialog {
            hits.add(main, Target::Outside);
            draw_dialog(frame, app, dialog, main, &mut hits);
        }
    }

    let foot = footer(app, bottom.width);
    if app.message.is_some() {
        hits.add(bottom, Target::Message);
    } else {
        hits.chips(bottom, &foot, Alignment::Left, KEY_BG);
    }
    frame.render_widget(Paragraph::new(foot).style(bar), bottom);
    hits
}

/// The top bar: where you are on the left, what needs you on the right (as k9s does).
fn header(app: &App, area: Rect, hits: &mut Hits) -> Line<'static> {
    let width = area.width;
    let mut left = vec![
        Span::styled(" ◆ TaskTrail ", Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)),
        Span::styled(format!("v{} ", tasktrail_core::version_number()), Style::default().fg(DIM)),
    ];
    hits.add(Rect { width: (left[0].width() + left[1].width()) as u16, ..area }, Target::Home);
    let crumbs = title(app);
    if !crumbs.is_empty() {
        left.push(Span::styled("│ ", Style::default().fg(FAINT)));
        left.push(Span::styled(crumbs, Style::default().add_modifier(Modifier::BOLD)));
    }

    let mut right: Vec<Span<'static>> = Vec::new();
    // A card's agents show on its tile; the header counts only sessions of no card.
    let loose = || app.project_sessions().into_iter().filter(|s| s.card.is_none());
    let working = loose().filter(|s| s.status == AgentStatus::Working).count();
    let waiting = loose().filter(|s| s.status == AgentStatus::WaitingForInput).count();
    if waiting > 0 {
        right.push(Span::styled(format!(" ? {waiting} waiting for you "), Style::default().fg(Color::Black).bg(Color::Yellow).add_modifier(Modifier::BOLD)));
        right.push(Span::raw(" "));
    }
    if working > 0 {
        right.push(Span::styled(format!("● {working} working  "), Style::default().fg(Color::Green)));
    }
    // Columns that don't fit are off the edge of the board: say how many, and where.
    if app.screen == Screen::Board && app.dialog.is_none() {
        let columns = app.columns();
        if !columns.is_empty() {
            let widths: Vec<u16> = columns.iter().map(|c| if c.minimized { MINIMIZED_COLUMN } else { MIN_COLUMN }).collect();
            let focus = app.moving.as_ref().map(|m| m.target).unwrap_or(app.col).min(columns.len() - 1);
            let shown = visible_columns(&widths, focus, width);
            let (before, after) = (shown.start, columns.len() - shown.end);
            if before > 0 || after > 0 {
                let text = match (before, after) {
                    (b, 0) => format!("‹ {b} more column{} ", if b == 1 { "" } else { "s" }),
                    (0, a) => format!("{a} more column{} › ", if a == 1 { "" } else { "s" }),
                    (b, a) => format!("‹ {b} · {a} › more columns "),
                };
                right.push(Span::styled(text, Style::default().fg(Color::Yellow)));
                right.push(Span::raw(" "));
            }
        }
    }
    // Background jobs (PLAN-32 32.3.9): running, or failed until retried or dismissed.
    let jobs_at = right.len();
    let jobs = app.jobs_status().filter(|_| app.screen != Screen::Jobs);
    if let Some((text, failed)) = &jobs {
        let style = if *failed { Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD) } else { Style::default().fg(ACCENT) };
        right.push(Span::styled(format!("{text}  "), style));
    }
    if let Some(m) = app.model() {
        let n = m.cards.len();
        right.push(Span::styled(format!("{n} task{}  ", if n == 1 { "" } else { "s" }), Style::default().fg(DIM)));
    }
    let used = |spans: &[Span]| spans.iter().map(|s| s.width()).sum::<usize>();
    let gap = (width as usize).saturating_sub(used(&left) + used(&right));
    if gap == 0 {
        return Line::from(left);
    }
    left.push(Span::raw(" ".repeat(gap)));
    if waiting > 0 {
        let x = area.x + used(&left) as u16;
        hits.add(Rect { x, width: right[0].width() as u16, ..area }, Target::Sessions);
    }
    if jobs.is_some() {
        // A click on the job text opens the Background jobs screen.
        let x = area.x + (used(&left) + used(&right[..jobs_at])) as u16;
        hits.add(Rect { x, width: right[jobs_at].width() as u16, ..area }, Target::Key(tasktrail_client::keys::Key::plain(tasktrail_client::keys::KeyCode::Char('y'))));
    }
    left.extend(right);
    Line::from(left)
}

/// The bottom bar: the latest message, else the keys for where you are, as chips.
fn footer(app: &App, width: u16) -> Line<'static> {
    if let Some(msg) = &app.message {
        return Line::from(vec![
            Span::styled(" ● ", Style::default().fg(Color::Yellow)),
            Span::styled(msg.clone(), Style::default().fg(Color::Indexed(230))),
        ]);
    }
    let mut spans = vec![Span::raw(" ")];
    // The Background jobs screen: only the keys that work on the selected job.
    if app.screen == Screen::Jobs && !app.jobs_screen.filtering && app.dialog.is_none() {
        for k in app.job_keys() {
            let (key, label) = k.chip();
            spans.push(key_chip(key));
            spans.push(Span::styled(format!(" {label}  "), Style::default().fg(Color::Indexed(250))));
        }
        spans.extend(hint_spans(app.hints().split(" · ").last().unwrap_or("Esc back")));
        return Line::from(spans);
    }
    if app.filtering {
        spans.push(Span::styled("Filter: ", Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)));
        spans.push(Span::raw(format!("{}▏  ", app.filter.text())));
    }
    let budget = (width as usize).saturating_sub(2);
    let mut used: usize = spans.iter().map(|s| s.width()).sum();
    // On a narrow terminal the other hints give way: "? all keys" and "q quit" stay, so
    // someone who is lost can always find the help and the way out.
    let hints = app.hints();
    let parts: Vec<&str> = hints.split(" · ").collect();
    let essential = |p: &str| p.starts_with("? ") || p.starts_with("q ");
    let reserve: usize = parts.iter().filter(|p| essential(p)).map(|p| hint_spans(p).iter().map(|s| s.width()).sum::<usize>()).sum();
    let mut cut = false;
    for part in parts {
        let chip = hint_spans(part);
        let w: usize = chip.iter().map(|s| s.width()).sum();
        if !essential(part) && used + w + reserve > budget {
            cut = true;
            continue;
        }
        if cut && essential(part) && !spans.last().is_some_and(|s| s.content.as_ref() == "… ") {
            spans.push(Span::styled("… ", Style::default().fg(DIM)));
        }
        used += w;
        spans.extend(chip);
    }
    Line::from(spans)
}

/// `"n new task"` → a key chip ` n ` and its label.
fn hint_spans(part: &str) -> Vec<Span<'static>> {
    let (key, label) = part.split_once(' ').unwrap_or((part, ""));
    if PLAIN_WORDS.contains(&key) || key.is_empty() {
        return vec![Span::styled(format!("{part}  "), Style::default().fg(DIM))];
    }
    vec![key_chip(key), Span::styled(format!(" {label}  "), Style::default().fg(Color::Indexed(250)))]
}

fn key_chip(key: &str) -> Span<'static> {
    Span::styled(format!(" {key} "), Style::default().fg(KEY_FG).bg(KEY_BG).add_modifier(Modifier::BOLD))
}

fn title(app: &App) -> String {
    if let Some(s) = app.attached_info() {
        // A dev server isn't an agent: it runs, it doesn't work.
        let dev = tasktrail_proto::is_dev_session(s);
        let status = if dev && s.status.is_running() { "running".to_string() } else { s.status.label().to_string() };
        return format!("{} · {status}", s.title);
    }
    let project = app.model().map(|m| m.meta.name.clone());
    let project = project.as_deref().unwrap_or("");
    let with = |rest: String| if project.is_empty() { rest } else { format!("{project} ▸ {rest}") };
    match app.screen {
        Screen::Sessions => with("agent sessions".into()),
        Screen::Jobs => "Background jobs".into(),
        Screen::Archive => with(format!("{} ▸ archive", app.archive.branch)),
        Screen::Settings => with("settings".into()),
        Screen::Resolver => match app.resolver.as_deref() {
            Some(v) => with(format!("{} ▸ resolving the merge into {}", v.card, v.branch)),
            None => project.to_string(),
        },
        Screen::Card => {
            let card = app.card.as_ref().and_then(|v| app.model()?.cards.get(&v.id));
            match card {
                Some(c) => with(format!("{} {}", c.code(), c.title)),
                None => project.to_string(),
            }
        }
        Screen::Board => {
            let filter = app.filter.text();
            if filter.is_empty() {
                project.to_string()
            } else {
                format!("{project} · filter \"{filter}\"")
            }
        }
    }
}

// --- board -----------------------------------------------------------------------------

/// Each kind of column has its own color, and each destination stage too.
fn column_color(col: &Column) -> Color {
    match (col.kind, col.stage) {
        (ColumnKind::Todo, _) => Color::Indexed(110),
        (ColumnKind::Planning, _) => Color::Indexed(75),
        (ColumnKind::WorkInProgress, _) => Color::Indexed(214),
        (ColumnKind::Review, _) => Color::Indexed(80),
        (ColumnKind::ReadyToMerge, _) => Color::Indexed(156),
        (ColumnKind::Agent, _) => Color::Indexed(147),
        (ColumnKind::Regular, _) => Color::Indexed(176),
        (_, Some("dev")) => Color::Indexed(114),
        (_, Some("staging")) => Color::Indexed(221),
        (_, Some("production")) => Color::Indexed(203),
        _ => Color::Indexed(141),
    }
}

fn draw_board(frame: &mut Frame, app: &App, area: Rect, hits: &mut Hits) {
    let columns = app.columns();
    if columns.is_empty() || area.width < 4 {
        return;
    }
    // A CLI at its usage limit: one line above the columns (PLAN-30.md, 30.17b).
    let area = match app.limit_banner() {
        Some(text) if area.height > 4 => {
            let [banner, rest] = Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(area);
            let style = Style::default().fg(Color::Black).bg(Color::Yellow).add_modifier(Modifier::BOLD);
            frame.render_widget(Paragraph::new(format!(" ⏳ {}", clip(&text, banner.width.saturating_sub(4) as usize))).style(style), banner);
            rest
        }
        _ => area,
    };
    let widths: Vec<u16> = columns.iter().map(|c| if c.minimized { MINIMIZED_COLUMN } else { MIN_COLUMN }).collect();
    let focus = app.moving.as_ref().map(|m| m.target).unwrap_or(app.col).min(columns.len() - 1);
    let shown = visible_columns(&widths, focus, area.width);
    // When every column fits with room to spare, an "add a column" slot follows the last one.
    let ghost = shown.len() == columns.len() && widths.iter().sum::<u16>() + GHOST_COLUMN <= area.width;
    let mut constraints: Vec<Constraint> = shown
        .clone()
        .map(|c| if columns[c].minimized { Constraint::Length(MINIMIZED_COLUMN) } else { Constraint::Fill(1) })
        .collect();
    if ghost {
        constraints.push(Constraint::Length(GHOST_COLUMN));
    }
    let areas = Layout::horizontal(constraints).split(area);
    for (i, c) in shown.clone().enumerate() {
        if columns[c].minimized {
            hits.add(areas[i], Target::Minimize(c));
            draw_minimized_column(frame, app, &columns[c], c, areas[i]);
        } else {
            draw_column(frame, app, &columns[c], c, areas[i], hits);
        }
    }
    if ghost {
        hits.add(areas[shown.len()], Target::Key(tasktrail_client::keys::Key::plain(tasktrail_client::keys::KeyCode::Char('b'))));
        draw_add_column(frame, areas[shown.len()]);
    }
}

/// The columns that fit in `width` at their narrowest, always with `focus` among them:
/// the board scrolls just far enough to show it, then fills the room left on either side.
fn visible_columns(widths: &[u16], focus: usize, width: u16) -> std::ops::Range<usize> {
    let mut first = focus;
    let mut end = focus + 1;
    let mut used = widths[focus];
    // Keep the columns before the focused one in view first, as scrolling did before.
    while first > 0 && used + widths[first - 1] <= width {
        first -= 1;
        used += widths[first];
    }
    while end < widths.len() && used + widths[end] <= width {
        used += widths[end];
        end += 1;
    }
    first..end
}

/// A minimized column: a thin strip with its number and name written top to bottom.
fn draw_minimized_column(frame: &mut Frame, app: &App, col: &Column, index: usize, area: Rect) {
    let selected = index == app.col && app.moving.is_none();
    let target = app.moving.as_ref().is_some_and(|m| m.target == index);
    let color = column_color(col);
    let border = if target {
        Style::default().fg(Color::Yellow)
    } else if selected {
        Style::default().fg(color)
    } else {
        Style::default().fg(FAINT)
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(if selected || target { BorderType::Thick } else { BorderType::Rounded })
        .border_style(border);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let name_style = if selected || target {
        Style::default().fg(color).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::Indexed(250)).add_modifier(Modifier::BOLD)
    };
    let mut lines = vec![Line::styled("●", Style::default().fg(color))];
    lines.extend(vertical_label(&format!("{}", index + 1), Style::default().fg(DIM)));
    lines.push(Line::raw(""));
    lines.extend(vertical_label(&col.name, name_style));
    lines.push(Line::raw(""));
    lines.extend(vertical_label(&col.total.to_string(), Style::default().fg(Color::Indexed(250)).bg(Color::Indexed(237))));
    let height = inner.height as usize;
    if lines.len() > height && height > 0 {
        lines.truncate(height - 1);
        lines.push(Line::styled("…", Style::default().fg(DIM)));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

/// One line per character of `text`; a space stays an empty line.
fn vertical_label(text: &str, style: Style) -> Vec<Line<'static>> {
    text.chars().map(|c| if c.is_whitespace() { Line::raw("") } else { Line::styled(c.to_string(), style) }).collect()
}

/// The empty slot after the last column that says how to add one.
fn draw_add_column(frame: &mut Frame, area: Rect) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(Color::Indexed(237)));
    let lines = vec![
        Line::raw(""),
        Line::styled("+ add column", Style::default().fg(DIM).add_modifier(Modifier::BOLD)),
        Line::raw(""),
        Line::from(vec![Span::styled("press ", Style::default().fg(FAINT)), key_chip("b")]),
        Line::raw(""),
        Line::styled("a branch, or your", Style::default().fg(FAINT)),
        Line::styled("own column", Style::default().fg(FAINT)),
    ];
    frame.render_widget(Paragraph::new(lines).centered().block(block), area);
}

/// The value of a "Work on cards" row.
fn cards_text(row: &tasktrail_client::app::rules_screen::RulesRow) -> String {
    use tasktrail_client::app::rules_screen::RulesRow;
    match row {
        RulesRow::Cards { work, fine: true, .. } => format!("{}, but as set below", work.label()),
        RulesRow::Cards { work, .. } => work.label().into(),
        RulesRow::CardGroup { answer, .. } => answer.label().into(),
        RulesRow::CardScope { every: true, .. } => "every card".into(),
        RulesRow::CardScope { .. } => "its own card and that card's parts".into(),
        _ => String::new(),
    }
}

fn type_text(column: bool) -> &'static str {
    if column {
        "Column agent: has its own column"
    } else {
        "Card agent: you give it cards (@)"
    }
}

/// Where a column agent's column sits, on the Agent rules tab.
fn place_text(after: &str) -> &'static str {
    match after {
        "wip" => "after Work in Progress",
        _ => "after Review",
    }
}

fn draw_column(frame: &mut Frame, app: &App, col: &Column, index: usize, area: Rect, hits: &mut Hits) {
    hits.add(area, Target::Column(index));
    // The minimize button, on the top border's right end.
    let button = Rect { x: area.right().saturating_sub(4), y: area.y, width: 3, height: 1 }.intersection(area);
    hits.add(button, Target::Minimize(index));
    // Picking cards to move (PLAN-37 37.2), their column keeps its cursor.
    let picking = app.moving.as_ref().filter(|m| m.from.as_deref() == Some(col.board_id.as_str()));
    let selected = index == app.col && (app.moving.is_none() || picking.is_some());
    let target = app.moving.as_ref().is_some_and(|m| m.target == index);
    let color = column_color(col);
    let mut count = if col.cards.len() == col.total {
        format!("{}", col.total)
    } else {
        format!("{}/{}", col.cards.len(), col.total)
    };
    // Cards on their way count too, as "+1" (PLAN-29, 29.5).
    if !col.pending.is_empty() {
        count.push_str(&format!(" +{}", col.pending.len()));
    }
    let name_style = if selected || target {
        Style::default().fg(color).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::Indexed(250)).add_modifier(Modifier::BOLD)
    };
    let mut title = vec![
        Span::styled(" ● ", Style::default().fg(color)),
        Span::styled(format!("{}. {} ", index + 1, col.name), name_style),
    ];
    if let Some(stage) = col.stage {
        title.push(Span::styled(format!("{stage} "), Style::default().fg(DIM)));
    }
    // A board event runs when a card arrives here (Settings → Board events).
    if app.event_boards().contains(&col.board_id) {
        title.push(Span::styled("⚡ ", Style::default().fg(Color::Yellow)));
    }
    // Every card that comes here goes to this agent; a click changes it.
    if let Some(a) = app.board_agent(&col.board_id) {
        let x = title.iter().map(|s| tw::width(&s.content)).sum::<usize>() as u16;
        let text = format!("· {} ", a.agent);
        hits.add(Rect { x: area.x + 1 + x, y: area.y, width: tw::width(&text) as u16, height: 1 }.intersection(area), Target::BoardAgent(index));
        title.push(Span::styled(text, Style::default().fg(ACCENT)));
    }
    title.push(Span::styled(format!(" {count} "), Style::default().fg(Color::Indexed(250)).bg(Color::Indexed(237))));
    title.push(Span::raw(" "));
    if let Some(warn) = &col.warn {
        title.push(Span::styled(format!("⚠ {warn} "), Style::default().fg(Color::Black).bg(Color::Yellow).add_modifier(Modifier::BOLD)));
    }
    if let Some(m) = picking {
        title.push(Span::styled(format!("✓ {} picked ", m.picked.len()), Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)));
    }
    let border = if target {
        Style::default().fg(Color::Yellow)
    } else if selected {
        Style::default().fg(color)
    } else {
        Style::default().fg(FAINT)
    };
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(if selected || target { BorderType::Thick } else { BorderType::Rounded })
        .border_style(border)
        .title(Line::from(title))
        .title(Line::styled(" − ", Style::default().fg(if selected { color } else { FAINT })).right_aligned());
    let inner = block.inner(area);
    if target {
        block = block.title_bottom(Line::styled(" ⏎ move here ", Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)).centered());
    }

    // The count of picks, where a narrow column's title can't cut it off (PLAN-39).
    let archiving = app.archiving.as_ref().filter(|a| a.board == col.board_id);
    if let Some(a) = archiving {
        let note = format!(" ✓ {} to archive ", a.picked.len());
        block = block.title_bottom(Line::styled(note, Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)).centered());
    }

    // A tile on its way is drawn by draw_tiles, even on an empty column (PLAN-29, 29.5).
    if col.cards.is_empty() && col.pending.is_empty() {
        let dim = Style::default().fg(DIM);
        let faint = Style::default().fg(FAINT);
        let lines: Vec<Line> = if col.total > 0 {
            vec![Line::raw(""), Line::styled("No card matches the filter.", dim), Line::styled("Esc clears it.", faint)]
        } else {
            match col.kind {
                ColumnKind::Planning => vec![
                    Line::raw(""),
                    Line::styled("Nothing being planned.", dim),
                    Line::raw(""),
                    Line::styled("Press c on a To do task,", faint),
                    Line::styled("or move one here.", faint),
                ],
                ColumnKind::Todo => vec![
                    Line::raw(""),
                    Line::styled("No tasks yet.", dim),
                    Line::raw(""),
                    Line::from(vec![key_chip("n"), Span::styled(" new task", faint)]),
                    Line::from(vec![key_chip("i"), Span::styled(" import from VivaOS", faint)]),
                ],
                ColumnKind::Regular => vec![
                    Line::raw(""),
                    Line::styled("Empty.", dim),
                    Line::raw(""),
                    Line::styled("Move a card here with", faint),
                    Line::from(vec![key_chip("m"), Span::styled(" or ", faint), key_chip("Shift+←→")]),
                ],
                ColumnKind::WorkInProgress => vec![
                    Line::raw(""),
                    Line::styled("Nothing in progress.", dim),
                    Line::raw(""),
                    Line::styled("Move a card here with", faint),
                    Line::from(vec![key_chip("m"), Span::styled(" or ", faint), key_chip("Shift+→")]),
                ],
                ColumnKind::Review => vec![
                    Line::raw(""),
                    Line::styled("Nothing to review.", dim),
                    Line::raw(""),
                    Line::styled("Cards land here when", faint),
                    Line::styled("their Worker is done.", faint),
                ],
                ColumnKind::Agent => vec![
                    Line::raw(""),
                    Line::styled("Nothing here yet.", dim),
                    Line::raw(""),
                    Line::styled("Your agent for this board", faint),
                    Line::styled("works on the cards that land here.", faint),
                    Line::raw(""),
                    Line::styled("B removes it and its agent.", faint),
                ],
                ColumnKind::ReadyToMerge => vec![
                    Line::raw(""),
                    Line::styled("Nothing approved yet.", dim),
                    Line::raw(""),
                    Line::styled("The Reviewer moves cards here;", faint),
                    Line::styled("move one to a branch to merge it.", faint),
                ],
                ColumnKind::Destination => vec![
                    Line::raw(""),
                    Line::styled(format!("Nothing merged into {} yet.", col.name), dim),
                    Line::raw(""),
                    Line::styled("Move a card here to merge", faint),
                    Line::styled("its branch.", faint),
                ],
            }
        };
        for (i, line) in lines.iter().enumerate() {
            hits.chips(Rect { y: inner.y + i as u16, height: 1, ..inner }.intersection(inner), line, Alignment::Center, KEY_BG);
        }
        frame.render_widget(Paragraph::new(lines).centered().wrap(Wrap { trim: true }).block(block), area);
        return;
    }
    // Tiles: one card each, with its status on it (see tiles.rs).
    let content = inner;
    frame.render_widget(block.clone(), area);
    let ctx = crate::tiles::TileCtx { app, col, index, focused: selected, color };
    let (above, below) = crate::tiles::draw_tiles(frame, &ctx, content, hits);
    if above + below > 0 && !target && archiving.is_none() {
        let mut more = Vec::new();
        if above > 0 {
            more.push(format!("↑ {above}"));
        }
        if below > 0 {
            more.push(format!("↓ {below}"));
        }
        // On the bottom border, right of center.
        let note = format!(" {} more ", more.join("  "));
        let w = (note.chars().count() as u16).min(area.width.saturating_sub(4));
        let at = Rect { x: area.right().saturating_sub(w + 2), y: area.bottom().saturating_sub(1), width: w, height: 1 };
        frame.render_widget(Paragraph::new(note).style(Style::default().fg(DIM)), at);
    }
}

/// Shortens text to `max` cells with an ellipsis, cut between letters.
pub(crate) fn clip(text: &str, max: usize) -> String {
    tw::clip(text, max)
}

fn draw_missing(frame: &mut Frame, reason: &str, repo_root: Option<&str>, area: Rect) {
    let mut lines = vec![Line::raw(""), Line::styled(format!("  {reason}"), Style::default().add_modifier(Modifier::BOLD))];
    match repo_root {
        Some(root) => {
            lines.push(Line::raw(""));
            lines.push(Line::raw(format!("  Repo: {root}")));
            lines.push(Line::raw(""));
            lines.push(Line::raw("  Press i to set it up (or run `tasktrail init` here)."));
        }
        None => {
            lines.push(Line::raw(""));
            lines.push(Line::raw("  Start TaskTrail inside a git repo to see its boards."));
        }
    }
    frame.render_widget(Paragraph::new(lines), area);
}

// --- card detail -----------------------------------------------------------------------

fn draw_card(frame: &mut Frame, app: &App, area: Rect, hits: &mut Hits) {
    let Some(view) = &app.card else { return };
    let Some(card) = app.model().and_then(|m| m.cards.get(&view.id)) else { return };
    let board = app.model().and_then(|m| m.boards.iter().find(|b| b.id == card.home_board));
    let heading = Style::default().fg(ACCENT).add_modifier(Modifier::BOLD);

    let mut lines = vec![
        Line::from(vec![
            Span::styled(format!(" {} ", card.code()), Style::default().fg(DIM)),
            Span::styled(card.title.clone(), Style::default().add_modifier(Modifier::BOLD)),
        ]),
        Line::styled(
            match &card.tracker {
                Some(t) if t.code != card.id => format!(" on {} · VivaOS {} {} in {} · first logged as {}", board.map(|b| b.name.as_str()).unwrap_or("?"), t.kind.label(), t.code, t.project, card.id),
                Some(t) => format!(" on {} · VivaOS {} in {}", board.map(|b| b.name.as_str()).unwrap_or("?"), t.kind.label(), t.project),
                None => format!(" on {}", board.map(|b| b.name.as_str()).unwrap_or("?")),
            },
            Style::default().fg(DIM),
        ),
    ];
    if let Some(from) = &card.cloned_from {
        let code = app.model().and_then(|m| m.cards.get(from)).map(|o| o.code().to_string()).unwrap_or_else(|| format!("{from} (no longer on the board)"));
        lines.push(Line::styled(
            format!(" ⧉ clone of {code}: the same task on another branch; its agents read how {code} was done"),
            Style::default().fg(Color::Indexed(141)),
        ));
    }
    // The card it is a part of, and its own parts: links that `^` and a click open.
    let links_from = lines.len();
    let link = Style::default().fg(Color::Indexed(117)).add_modifier(Modifier::UNDERLINED);
    if let Some(p) = &card.parent {
        let (code, title) = app.model().and_then(|m| m.cards.get(p)).map_or_else(|| (p.clone(), "(no longer on the board)".to_string()), |c| (c.code().to_string(), c.title.clone()));
        let key = if card.parts.is_empty() { "  ^ opens it" } else { "" };
        lines.push(Line::from(vec![Span::styled(" ↳ part of ", Style::default().fg(DIM)), Span::styled(code, link), Span::raw(format!(" {}", clip(&title, 50))), Span::styled(key, Style::default().fg(DIM))]));
    }
    if !card.parts.is_empty() {
        let done = card.parts.iter().filter(|id| app.model().is_some_and(|m| m.is_done(id))).count();
        lines.push(Line::from(vec![Span::styled(" ⊞ ", Style::default().fg(DIM)), Span::styled(format!("{done}/{} parts done", card.parts.len()), link), Span::styled("  ^ lists them", Style::default().fg(DIM))]));
    }
    let links = links_from..lines.len();
    // The task's time (29.8): a panel on the right when there is room, else at the top.
    let time = time_panel(app, card);
    let (area, side) = if area.width >= 100 {
        let [main, side] = Layout::horizontal([Constraint::Min(60), Constraint::Length(30)]).areas(area);
        (main, Some(side))
    } else {
        lines.push(Line::raw(""));
        lines.extend(time.iter().cloned());
        (area, None)
    };
    if let Some(side) = side {
        let block = Block::default().borders(Borders::LEFT).border_style(Style::default().fg(DIM));
        let inner = block.inner(side);
        frame.render_widget(block, side);
        frame.render_widget(Paragraph::new(time).wrap(Wrap { trim: false }), inner);
    }
    lines.extend([Line::raw(""), Line::styled(" Story", heading)]);
    // Which lines are the story's and the plan's, for Ctrl+A and Y (29.4).
    let story_from = lines.len();
    match &view.story {
        None => lines.push(Line::styled(" loading…", Style::default().fg(DIM))),
        Some(s) if s.trim().is_empty() => lines.push(Line::styled(" (none: press e to write one)", Style::default().fg(DIM))),
        Some(s) => lines.extend(crate::markdown::render(s, " ")),
    }
    let story_lines = story_from..lines.len();
    let mut plan_lines = 0..0;
    lines.push(Line::raw(""));
    lines.push(Line::styled(" Workspace", heading));
    match &card.workspace {
        None => lines.push(Line::styled(" none yet: w picks a branch (moving to Work in Progress asks too)", Style::default().fg(DIM))),
        Some(w) => {
            let row = |k: &str, v: String| {
                Line::from(vec![Span::styled(format!(" {k:<13}"), Style::default().fg(DIM)), Span::raw(v)])
            };
            lines.push(row("branch", w.branch.clone()));
            let mut place = w.worktree.clone();
            if w.in_primary {
                place.push_str("  (your primary checkout)");
            }
            lines.push(row("worktree", place));
            if let Some(g) = app.model().and_then(|m| m.group_of(&card.id)) {
                lines.push(row("shared", format!("{} {} · {} cards · = lists them", g.pattern(), g.label(), g.cards.len())));
            }
            // Shared dependencies (PLAN-31): where its node_modules came from.
            if let Some(d) = &w.deps {
                lines.push(row("deps", d.summary()));
                if let Some(n) = &d.note {
                    lines.push(Line::styled(format!(" ⚠ {n}"), Style::default().fg(Color::Yellow)));
                }
            }
            if let Some(e) = tasktrail_core::tasktime::editor_note(card) {
                lines.push(Line::from(vec![Span::styled(format!(" {:<13}", "editor"), Style::default().fg(DIM)), Span::styled(e, Style::default().fg(Color::Indexed(75)))]));
            }
            if let Some(f) = &w.fork_point {
                lines.push(row("started from", format!("{} at {}", f.branch, &f.commit[..f.commit.len().min(10)])));
            }
            if w.missing {
                lines.push(Line::styled(" ⚠ the worktree folder is gone: w makes it again from the branch", Style::default().fg(Color::Yellow)));
            }
            lines.push(row("environment", w.env.clone().unwrap_or_else(|| "none (fallback env file)".into())));
            if let Some(c) = &card.checks {
                let size = format!("{} files, +{} −{}", c.files, c.added, c.removed);
                let (text, color) = match c.state {
                    tasktrail_proto::CheckState::Running => (format!("running… · {size}"), Color::Yellow),
                    tasktrail_proto::CheckState::Passed => (format!("passed · {size}"), Color::Green),
                    tasktrail_proto::CheckState::Failed => (format!("failed · {size} · V runs them again"), Color::Red),
                    tasktrail_proto::CheckState::None => (format!("{size} (no check command: Settings → Check command)"), DIM),
                };
                lines.push(Line::from(vec![Span::styled(format!(" {:<13}", "checks"), Style::default().fg(DIM)), Span::styled(text, Style::default().fg(color))]));
                for l in c.summary.lines() {
                    lines.push(Line::styled(format!("   {}", clip(l, 110)), Style::default().fg(DIM)));
                }
            }
            if card.worked_secs > 0 {
                let unlogged = card.unlogged_secs();
                let mut text = format!("{} working", tasktrail_proto::duration_text(card.worked_secs));
                if card.logged_secs > 0 {
                    text.push_str(&format!(" · {} logged", tasktrail_proto::duration_text(card.logged_secs)));
                }
                if unlogged > 0 && card.tracker.is_some() {
                    text.push_str(" · U logs it");
                }
                lines.push(row("agent time", text));
            }
            if let Some(url) = w.url() {
                let state = match app.dev_session(&card.id) {
                    Some(_) => Span::styled(" · running", Style::default().fg(Color::Green)),
                    None => Span::styled(" · stopped", Style::default().fg(DIM)),
                };
                lines.push(Line::from(vec![
                    Span::styled(format!(" {:<12}", "app"), Style::default().fg(DIM)),
                    Span::raw(url),
                    state,
                    Span::styled(if app.dev_session(&card.id).is_some() { "  l output · x stops it" } else { "  r runs it" }, Style::default().fg(DIM)),
                ]));
                if let Some(host) = w.host.as_ref().or(w.domain.as_ref()).filter(|_| w.host_unlisted) {
                    lines.push(Line::styled(
                        format!(" {:<12}{host} isn't in the hosts file: add \"127.0.0.1 {host}\" to open it by name", ""),
                        Style::default().fg(Color::Yellow),
                    ));
                }
            }
        }
    }
    let steps = app.progress(&card.id);
    if !steps.is_empty() {
        lines.push(Line::raw(""));
        lines.push(Line::styled(" Branches", heading));
        // dev ✓ develop → staging … main → production … prod
        let mut spans = vec![Span::raw(" ")];
        for (i, s) in steps.iter().enumerate() {
            if i > 0 {
                spans.push(Span::styled(" → ", Style::default().fg(DIM)));
            }
            let (mark, style) = match &s.placement {
                Some(p) if p.state.is_in() && !p.newer_commits => ("✓", Style::default().fg(Color::Green)),
                Some(p) if p.state.is_in() => ("+", Style::default().fg(Color::Yellow)),
                Some(_) => ("⇄", Style::default().fg(Color::Yellow)),
                None => ("…", Style::default().fg(DIM)),
            };
            spans.push(Span::styled(format!("{} {mark} ", s.stage.label()), style));
            spans.push(Span::raw(s.branch.clone()));
        }
        lines.push(Line::from(spans));
        for s in &steps {
            let Some(p) = &s.placement else { continue };
            let mut text = p.state.label();
            if let Some(pk) = &p.picked {
                text.push_str(&format!(" · only its own commits, via {}", pk.branch));
            }
            if p.newer_commits {
                text.push_str(" · has newer commits (move the card here again to merge them)");
            }
            let (_, style) = placement_badge(p);
            lines.push(Line::from(vec![
                Span::styled(format!(" {:<12}", s.branch), Style::default().fg(DIM)),
                Span::styled(text, style),
            ]));
            match &p.state {
                PlacementState::Conflicts { .. } | PlacementState::HookFailed { .. } | PlacementState::Blocked { .. } => {
                    let detail = match &p.state {
                        PlacementState::HookFailed { output } => output.lines().find(|l| !l.trim().is_empty()).unwrap_or("").to_string(),
                        PlacementState::Blocked { reason } => reason.clone(),
                        _ => format!("in {}", p.merge_worktree.as_deref().unwrap_or("?")),
                    };
                    lines.push(Line::styled(format!("              {}", clip(&detail, 80)), Style::default().fg(DIM)));
                    let keys = if matches!(p.state, PlacementState::Conflicts { .. }) {
                        "              R resolve here · E in the editor · C commit · X cancel"
                    } else {
                        "              E open in the editor · C commit · X cancel"
                    };
                    lines.push(Line::styled(keys, Style::default().fg(DIM)));
                }
                _ => {}
            }
        }
    }
    if !card.linked.is_empty() {
        lines.push(Line::raw(""));
        lines.push(Line::styled(" Also open in", heading));
        for l in &card.linked {
            let port = l.workspace.port.map(|p| format!(" · port {p}")).unwrap_or_default();
            lines.push(Line::from(vec![
                Span::styled(format!(" {:<12}", l.project), Style::default().fg(DIM)),
                Span::raw(format!("{}{port}", l.workspace.worktree)),
            ]));
            for p in &l.placements {
                let (_, style) = placement_badge(p);
                let newer = if p.newer_commits { " · has newer commits" } else { "" };
                lines.push(Line::styled(format!("              {} {}{newer}", p.branch, p.state.label()), style));
            }
        }
    }
    lines.push(Line::raw(""));
    // The prompt, in its order: [instruction][template][story] (PLAN.md, section 20).
    let ready = app.prompt_ready(card);
    let state = if ready {
        Span::styled("  ● ready", Style::default().fg(Color::Green).add_modifier(Modifier::BOLD))
    } else {
        Span::styled("  not ready · p prepares it", Style::default().fg(DIM))
    };
    lines.push(Line::from(vec![Span::styled(" Prompt", heading), state]));
    let instruction = card.instruction.as_deref().map(str::trim).filter(|i| !i.is_empty());
    let first = instruction.map(|i| clip(i.lines().next().unwrap_or(""), 70)).unwrap_or_else(|| "—".into());
    lines.push(Line::from(vec![Span::styled(format!(" {:<12}", "Instruction"), Style::default().fg(DIM)), Span::raw(first)]));
    let template = match card.template.as_deref() {
        Some(t) if app.config.is_none() || app.templates().iter().any(|x| x.name == t) => t.to_string(),
        Some(t) => format!("{t} (removed)"),
        None => match app.default_template(card.kind()) {
            Some(d) => format!("— (the default, {d}, until one is saved)"),
            None => "—".into(),
        },
    };
    lines.push(Line::from(vec![Span::styled(format!(" {:<12}", "Template"), Style::default().fg(DIM)), Span::raw(template)]));
    let story = match view.story.as_deref().map(|s| s.split_whitespace().count()) {
        Some(0) => "⚠ empty".to_string(),
        Some(n) => format!("{n} words"),
        None => "…".into(),
    };
    lines.push(Line::from(vec![Span::styled(format!(" {:<12}", "Story"), Style::default().fg(DIM)), Span::raw(story)]));
    lines.push(Line::raw(""));
    lines.push(Line::styled(" Agents", heading));
    // Commit & log runs: what it does, so a card whose agent is done isn't taken for idle.
    if let Some(s) = app.commit_session(&card.id) {
        let mut t = match s.status {
            AgentStatus::WaitingForInput | AgentStatus::Stalled => "Commit & log needs you: a opens the session list".to_string(),
            _ => format!("{} Commit & log commits the changes; the Reviewer starts after", crate::tiles::spinner()),
        };
        if let Some(e) = s.last_event.as_ref().filter(|_| s.status == AgentStatus::Working) {
            t = format!("{t} · {e}");
        }
        lines.push(Line::from(vec![
            Span::styled(format!(" {:<12}", "Committing"), Style::default().fg(DIM)),
            Span::styled(t, Style::default().fg(Color::Yellow)),
        ]));
    }
    if let Some(why) = &card.waits {
        lines.push(Line::from(vec![
            Span::styled(format!(" {:<12}", "Waits"), Style::default().fg(DIM)),
            Span::styled(why.clone(), Style::default().fg(Color::Yellow)),
        ]));
    }
    if let Some(at) = tasktrail_core::review::status_line(card) {
        let warns = tasktrail_core::review::warning(card).is_some() || card.review.as_ref().is_some_and(|r| r.changed);
        lines.push(Line::from(vec![
            Span::styled(format!(" {:<12}", "Review"), Style::default().fg(DIM)),
            Span::styled(at, if warns { Style::default().fg(Color::Yellow) } else { Style::default() }),
        ]));
    }
    if !card.open_findings.is_empty() {
        lines.push(Line::from(vec![
            Span::styled(format!(" {:<12}", "Findings"), Style::default().fg(DIM)),
            Span::raw(format!("{} open: {}", card.open_findings.len(), card.open_findings.join(", "))),
        ]));
    }
    // Which waiting Worker starts first (PLAN.md, section 22).
    let (prio, prio_style) = match card.priority {
        tasktrail_proto::Priority::High => ("▲ high", Style::default().fg(Color::LightRed).add_modifier(Modifier::BOLD)),
        tasktrail_proto::Priority::Low => ("▼ low", Style::default().fg(DIM)),
        tasktrail_proto::Priority::Normal => ("normal", Style::default()),
    };
    lines.push(Line::from(vec![
        Span::styled(format!(" {:<12}", "Priority"), Style::default().fg(DIM)),
        Span::styled(prio, prio_style),
        Span::styled("  ! changes it", Style::default().fg(DIM)),
    ]));
    // Whether its approval must have everything in order (its own choice, else the project's).
    if let Some(m) = app.model() {
        lines.push(Line::from(vec![
            Span::styled(format!(" {:<12}", "Review gate"), Style::default().fg(DIM)),
            Span::raw(tasktrail_core::review::gate_label(card.review_gate, m.meta.settings.review_gate)),
            Span::styled("  g changes it", Style::default().fg(DIM)),
        ]));
    }
    // The branch the task is heading to, set while triaging.
    lines.push(Line::from(vec![
        Span::styled(format!(" {:<12}", "Heading to"), Style::default().fg(DIM)),
        match &card.target {
            Some(t) => Span::styled(t.clone(), Style::default().fg(Color::Indexed(114))),
            None => Span::styled("not set", Style::default().fg(DIM)),
        },
        Span::styled("  t changes it", Style::default().fg(DIM)),
    ]));
    let queued = app.queue_position(&card.id);
    let now_role = app.agent_role(&card.id);
    let mut roles = card.agent_roles();
    if now_role.is_custom() && !roles.contains(&now_role) {
        roles.push(now_role);
    }
    for role in roles {
        let live = app.agent_sessions(&card.id).into_iter().find(|s| s.role == Some(role)).cloned();
        let record = card.agent(role);
        // What its next start uses: the card's provider and model, else the defaults.
        let provider = app.card_provider(card, role);
        let model = card
            .models
            .get(&role)
            .cloned()
            .or_else(|| record.filter(|r| r.provider == provider && !r.model.is_empty()).map(|r| r.model.clone()))
            .or_else(|| app.default_model(provider, role))
            .unwrap_or_else(|| "default".into());
        let effort = card.effort(role, provider).map(str::to_string).or_else(|| app.default_effort(role)).filter(|_| provider != tasktrail_proto::Provider::Opencode);
        let model = format!("{} · {model}{}", provider.name(), effort.map(|e| format!(" · {e}")).unwrap_or_default());
        let (state, style) = match (&live, record) {
            (Some(s), _) => {
                let mut t = s.status.label();
                if let Some(e) = &s.last_event {
                    t = format!("{t} · {e}");
                }
                (t, status_style(&s.status))
            }
            (None, _) if role == now_role && queued.is_some() => {
                let place = tasktrail_core::model::ordinal(queued.unwrap_or(1));
                (format!("queued ({place}): waits for a free slot"), status_style(&AgentStatus::Queued))
            }
            (None, Some(r)) => (r.status.label(), status_style(&r.status)),
            (None, None) => ("not started".into(), Style::default().fg(DIM)),
        };
        let state = if role == AgentRole::Reviewer && card.review_rounds > 0 {
            format!("{state} · sent back {} time(s)", card.review_rounds)
        } else {
            state
        };
        let hint = match (role == now_role, &live, record) {
            (true, None, _) if queued.is_some() => "  c ↵ leaves the queue",
            (false, _, _) if role == AgentRole::Planner => "  (locked)",
            (false, _, _) => "",
            (true, Some(_), _) => "  c ↵ opens it",
            (true, None, Some(_)) => "  c ↵ resumes it",
            (true, None, None) => "  c n starts it",
        };
        lines.push(Line::from(vec![
            Span::styled(format!(" {:<12}", role.name()), Style::default().fg(DIM)),
            Span::raw(format!("{model:<20} ")),
            Span::styled(clip(&state, 60), style),
            Span::styled(hint, Style::default().fg(DIM)),
        ]));
    }
    let field = |name: &str, text: String| Line::from(vec![Span::styled(format!(" {name:<12}"), Style::default().fg(DIM)), Span::raw(text)]);
    let linked = |ids: &[String]| {
        let one = |id: &String| {
            let name = app.model().and_then(|m| m.cards.get(id)).map_or_else(|| id.clone(), |c| format!("{} {}", c.code(), clip(&c.title, 30)));
            format!("{}{name}", if app.model().is_some_and(|m| m.is_done(id)) { "✓ " } else { "" })
        };
        ids.iter().map(one).collect::<Vec<_>>().join(" · ")
    };
    if !card.parts.is_empty() {
        lines.push(field("Parts", linked(&card.parts)));
    }
    if !card.needs.is_empty() {
        lines.push(field("Needs first", linked(&card.needs)));
    }
    if card.changes > 0 {
        let s = if card.changes == 1 { "" } else { "s" };
        lines.push(Line::from(vec![
            Span::styled(format!(" {:<12}", "Proposed"), Style::default().fg(DIM)),
            Span::styled(format!("{} change{s} to look at", card.changes), Style::default().fg(Color::Yellow)),
            Span::styled("  @ lists them", Style::default().fg(DIM)),
        ]));
    }
    lines.push(Line::from(vec![
        Span::styled(format!(" {:<12}", "Shell log"), Style::default().fg(DIM)),
        Span::styled("$ shows what TaskTrail ran for it: git, merges, worktrees", Style::default().fg(DIM)),
    ]));
    if !card.sessions.is_empty() {
        // Every run of its agents is kept (PLAN.md, 23.5): the latest few, H lists them all.
        lines.push(Line::from(vec![
            Span::styled(format!(" {:<12}", "Sessions"), Style::default().fg(DIM)),
            Span::raw(format!("{} kept", card.sessions.len())),
            Span::styled("  H lists them: their output, or go back to one", Style::default().fg(DIM)),
        ]));
        let rows = tasktrail_core::usage::rows(card, false);
        if let Some(t) = tasktrail_core::usage::line(&tasktrail_core::usage::sum("", &rows)) {
            lines.push(Line::from(vec![Span::styled(format!(" {:<12}", "Tokens"), Style::default().fg(DIM)), Span::raw(t)]));
        }
        for s in card.sessions.iter().rev().take(3) {
            lines.push(Line::styled(format!("              {}", clip(&session_summary(s), 100)), Style::default().fg(DIM)));
        }
    }
    if !card.commits.is_empty() {
        let live: Vec<_> = card.live_commits().collect();
        let gone = card.commits.len() - live.len();
        lines.push(Line::raw(""));
        let count = if gone > 0 { format!("  {} on the branch · {gone} no longer on it", live.len()) } else { format!("  {}", live.len()) };
        lines.push(Line::from(vec![Span::styled(" Commits", heading), Span::styled(count, Style::default().fg(DIM))]));
        for c in card.commits.iter().rev().take(12) {
            let style = if c.gone { Style::default().fg(DIM).add_modifier(Modifier::CROSSED_OUT) } else { Style::default() };
            lines.push(Line::from(vec![
                Span::styled(format!(" {} ", &c.hash[..c.hash.len().min(10)]), Style::default().fg(Color::Yellow)),
                Span::styled(clip(&c.subject, 90), style),
            ]));
        }
        if card.commits.len() > 12 {
            lines.push(Line::styled(format!("   … {} older", card.commits.len() - 12), Style::default().fg(DIM)));
        }
    }
    // What the user's agents found out, before the plan that may use it.
    for r in &view.reports {
        lines.push(Line::raw(""));
        lines.push(Line::from(vec![Span::styled(format!(" Report · {}", r.from), heading), Span::styled(format!("  {}", when(r.at / 1000)), Style::default().fg(DIM))]));
        lines.extend(crate::markdown::render(&r.text, " "));
    }
    if let Some(plan) = &view.plan {
        lines.push(Line::raw(""));
        lines.push(Line::styled(" Plan", heading));
        let from = lines.len();
        lines.extend(crate::markdown::render(plan, " "));
        plan_lines = from..lines.len();
    }
    if !view.timeline.is_empty() {
        lines.push(Line::raw(""));
        lines.push(Line::styled(" Timeline", heading));
        for ev in view.timeline.iter().rev() {
            let mut spans = vec![
                Span::styled(format!(" {}  ", when(ev.at)), Style::default().fg(DIM)),
                Span::raw(ev.kind.clone()),
            ];
            if !ev.detail.is_empty() {
                spans.push(Span::styled(format!("  {}", ev.detail), Style::default().fg(DIM)));
            }
            lines.push(Line::from(spans));
        }
    }
    // The view wraps its own rows, so a selection knows what each screen row holds (29.4).
    let part = |i: usize| {
        if story_lines.contains(&i) {
            select::Part::Story
        } else if plan_lines.contains(&i) {
            select::Part::Plan
        } else {
            select::Part::Other
        }
    };
    let rows_before = |n: usize| textview::wrap(lines[..n].to_vec(), area.width, part).len();
    let links = if links.is_empty() { 0..0 } else { rows_before(links.start)..rows_before(links.end) };
    let wrapped = textview::wrap(lines, area.width, part);
    let rows: Vec<select::TextRow> = wrapped.iter().map(|(_, r)| r.clone()).collect();
    let shown: Vec<Line> = wrapped.into_iter().skip(view.scroll as usize).take(area.height as usize).map(|(l, _)| l).collect();
    frame.render_widget(Paragraph::new(shown), area);
    if let Some(sel) = &app.select {
        textview::paint_selection(frame.buffer_mut(), area, &rows, view.scroll as usize, sel);
    }
    hits.add(area, Target::Text { row: 0, col: 0 });
    for y in links.filter_map(|r| r.checked_sub(view.scroll as usize)).filter(|y| *y < area.height as usize) {
        hits.add(Rect { y: area.y + y as u16, height: 1, ..area }, Target::Key(tasktrail_client::keys::Key::plain(tasktrail_client::keys::KeyCode::Char('^'))));
    }
    *app.text_rows.borrow_mut() = rows;
    app.text_height.set(area.height);
}

/// Cards as rows of a dialog: the code, the title, and the column each is on.
fn member_lines(members: &[tasktrail_client::app::worktree::MemberRow], index: usize, first: usize, room: usize, width: usize) -> Vec<Line<'static>> {
    let code_w = members.iter().map(|r| tw::width(&r.code)).max().unwrap_or(0);
    let row = |(i, r): (usize, &tasktrail_client::app::worktree::MemberRow)| {
        let place = if r.filtered { format!("{} · filtered", r.column) } else { r.column.clone() };
        let title_w = width.saturating_sub(code_w + tw::width(&place) + 7);
        let title = clip(&r.title, title_w);
        let style = if i == index { Style::default().bg(SELECTED_BG).add_modifier(Modifier::BOLD) } else { Style::default() };
        let mark = if i == index { ">" } else { " " };
        Line::styled(format!(" {mark} {}  {}  {place} ", tw::pad(&r.code, code_w), tw::pad(&title, title_w)), style)
    };
    members.iter().enumerate().skip(first).take(room).map(row).collect()
}

/// The time panel's lines: a heading with its keys, then label and value rows.
fn time_panel(app: &App, card: &tasktrail_core::model::CardMeta) -> Vec<Line<'static>> {
    let heading = Style::default().fg(ACCENT).add_modifier(Modifier::BOLD);
    let Some(m) = app.model() else { return vec![] };
    let notes = tasktrail_core::tasktime::time_notes(card, &m.cards);
    let rows = tasktrail_core::tasktime::panel_lines(card, &m.meta.settings.worklog.buffer, tasktrail_core::model::now(), &notes);
    let mut out = vec![Line::from(vec![Span::styled(" Time", heading), Span::styled("  z size · b buffer", Style::default().fg(DIM))])];
    for (label, value) in rows {
        let style = if label == "Total" || label == "To log" { Style::default().add_modifier(Modifier::BOLD) } else { Style::default() };
        if label.is_empty() {
            out.push(Line::styled(format!(" {value}"), Style::default().fg(DIM)));
        } else {
            out.push(Line::from(vec![Span::styled(format!(" {label:<8}"), Style::default().fg(DIM)), Span::styled(value, style)]));
        }
    }
    out
}

/// One session in a line: "#3 Worker · Claude opus · 2026-12-14 12:30 · done".
fn session_summary(s: &tasktrail_core::model::SessionRecord) -> String {
    let model = if s.model.is_empty() { String::new() } else { format!(" {}", s.model) };
    let mut t = format!("#{} {} · {}{model} · {} · {}", s.n, s.role.name(), s.provider.name(), when(s.started_at), s.outcome_text());
    if s.resumed {
        t.push_str(" · resumed");
    }
    if s.blocked > 0 {
        t.push_str(&format!(" · {} stopped by rules", s.blocked));
    }
    t
}

/// What an agent of the card's agents list is doing, in a word or two.
fn agent_state(s: &AgentStatus) -> (&'static str, Color) {
    match s {
        AgentStatus::Working => ("working", Color::Green),
        AgentStatus::WaitingForInput => ("needs you", Color::Yellow),
        AgentStatus::Idle => ("idle", DIM),
        AgentStatus::Starting => ("starting", Color::Yellow),
        AgentStatus::Stalled => ("no activity", Color::Yellow),
        AgentStatus::Queued => ("queued", DIM),
        AgentStatus::Done | AgentStatus::Exited { code: 0 } => ("done", Color::Cyan),
        AgentStatus::Failed | AgentStatus::Exited { .. } => ("failed", Color::Red),
        AgentStatus::Interrupted => ("stopped", Color::Red),
        AgentStatus::Limited { .. } => ("at its limit", Color::Yellow),
    }
}

/// `c`: the card's agents, running ones first; empty, it says so and offers to run one.
fn draw_card_agents(frame: &mut Frame, app: &App, card: &str, index: usize, area: Rect, hits: &mut Hits) {
    let list = app.card_agents(card);
    let width = area.width.saturating_sub(6).clamp(44, 100);
    let height = (list.len().max(1) as u16 + 4).min(area.height.saturating_sub(2));
    let rect = centered(area, width, height);
    hits.add(rect, Target::Dialog);
    frame.render_widget(Clear, rect);
    let title = format!("{card}: agents");
    let block = dialog_block(&title);
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    let [rows, _, buttons] = Layout::vertical([Constraint::Min(1), Constraint::Length(1), Constraint::Length(1)]).areas(inner);

    let foot = if list.is_empty() {
        let text = vec![Line::styled(" No agents available: none has run on this card yet.", Style::default().fg(DIM))];
        frame.render_widget(Paragraph::new(text), rows);
        Line::from(vec![Span::raw(" "), key_chip("n"), Span::styled(" run an agent   ", Style::default().fg(DIM)), key_chip("Esc"), Span::styled(" close", Style::default().fg(DIM))])
    } else {
        let room = rows.width as usize;
        let first = index.saturating_sub(rows.height.saturating_sub(1) as usize);
        let lines: Vec<Line> = list
            .iter()
            .enumerate()
            .skip(first)
            .map(|(i, a)| {
                let chosen = i == index;
                let bg = if chosen { Style::default().bg(SELECTED_BG) } else { Style::default() };
                let (word, color) = match a.queued {
                    Some(pos) => (format!("queued ({})", tasktrail_core::model::ordinal(pos)), Color::Yellow),
                    None => {
                        let (w, c) = agent_state(&a.status);
                        (w.to_string(), c)
                    }
                };
                let model = if a.model.is_empty() { String::new() } else { format!(" {}", a.model) };
                let (mark, mark_style) = if a.running() { ("▶", bg.fg(Color::Green)) } else { ("·", bg.fg(DIM)) };
                let mut spans = vec![
                    Span::styled(if chosen { "▌" } else { " " }, bg.fg(ACCENT)),
                    Span::styled(format!("{mark} "), mark_style),
                    Span::styled(a.role.name().to_string(), bg.add_modifier(Modifier::BOLD)),
                    Span::styled(format!(" · {}{model} · ", a.provider.name()), bg.fg(DIM)),
                    Span::styled(word, bg.fg(color)),
                ];
                let tail = match (&a.activity, a.running(), a.started_at) {
                    (Some(act), true, _) => format!(" · ↳ {act}"),
                    (_, false, t) if t != u64::MAX && a.queued.is_none() => format!(" · {}{}", when(t), if app.takes_back(card, a.role).is_some() { " · Enter shows it" } else if a.resume.is_some() { " · Enter resumes" } else { "" }),
                    _ => String::new(),
                };
                let used: usize = spans.iter().map(|s| tw::width(&s.content)).sum();
                spans.push(Span::styled(clip(&tail, room.saturating_sub(used)), bg.fg(FAINT)));
                let used: usize = spans.iter().map(|s| tw::width(&s.content)).sum();
                spans.push(Span::styled(" ".repeat(room.saturating_sub(used)), bg));
                Line::from(spans)
            })
            .collect();
        frame.render_widget(Paragraph::new(lines), rows);
        hits.rows(rows, first, list.len(), Target::Row);
        let mut foot = vec![Span::raw(" "), key_chip("Enter"), Span::styled(" open   ", Style::default().fg(DIM)), key_chip("n"), Span::styled(" run an agent   ", Style::default().fg(DIM))];
        if list.get(index).is_some_and(|a| a.running()) {
            foot.extend([key_chip("x"), Span::styled(" stop   ", Style::default().fg(DIM))]);
        }
        foot.extend([key_chip("H"), Span::styled(" sessions   ", Style::default().fg(DIM)), key_chip("Esc"), Span::styled(" close", Style::default().fg(DIM))]);
        Line::from(foot)
    };
    hits.chips(buttons, &foot, Alignment::Left, KEY_BG);
    frame.render_widget(Paragraph::new(foot), buttons);
}

/// `YYYY-MM-DD HH:MM` (UTC) from Unix seconds.
fn when(secs: u64) -> String {
    tasktrail_core::model::utc_time(secs)
}

// --- dialogs ---------------------------------------------------------------------------

pub(crate) fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let [row] = Layout::vertical([Constraint::Length(height.min(area.height))]).flex(Flex::Center).areas(area);
    let [cell] = Layout::horizontal([Constraint::Length(width.min(area.width))]).flex(Flex::Center).areas(row);
    cell
}

pub(crate) fn dialog_block(title: &str) -> Block<'_> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(ACCENT))
        .title(Span::styled(format!(" {title} "), Style::default().add_modifier(Modifier::BOLD)))
}

fn draw_dialog(frame: &mut Frame, app: &App, dialog: &Dialog, area: Rect, hits: &mut Hits) {
    match dialog {
        Dialog::ArchiveMenu { plan, index } => {
            let can = plan.ready.len();
            let mut note = format!(" {can} card{} can be archived", if can == 1 { "" } else { "s" });
            if plan.blocked > 0 {
                note.push_str(&format!(" · {} can't now", plan.blocked));
            }
            let mut lines = vec![Line::styled(note, Style::default().fg(DIM)), Line::raw("")];
            for (i, text) in ["1  Bulk archive: a number of cards from the bottom", "2  Choose cards"].into_iter().enumerate() {
                let style = if i == *index { Style::default().bg(SELECTED_BG).add_modifier(Modifier::BOLD) } else { Style::default() };
                lines.push(Line::styled(format!(" {text} "), style));
            }
            let rect = centered(area, 58, lines.len() as u16 + 2);
            hits.add(rect, Target::Dialog);
            let inner = rect.inner(Margin { horizontal: 1, vertical: 1 });
            for i in 0..2 {
                hits.line(inner, 2 + i, Target::Row(i));
            }
            frame.render_widget(Clear, rect);
            frame.render_widget(Paragraph::new(lines).block(dialog_block(&format!("Archive from {}", plan.name))), rect);
        }
        Dialog::ArchiveCount { plan, number } => {
            let lines = vec![
                Line::raw(format!(" How many, from the bottom of {}? 1 to {}", plan.name, plan.ready.len())),
                Line::raw(""),
                Line::styled(format!(" {number}▏"), Style::default().add_modifier(Modifier::BOLD)),
            ];
            let rect = centered(area, 58, lines.len() as u16 + 2);
            hits.add(rect, Target::Dialog);
            frame.render_widget(Clear, rect);
            frame.render_widget(Paragraph::new(lines).block(dialog_block("Bulk archive")), rect);
        }
        Dialog::ArchiveConfirm { name, cards } => {
            const SHOWN: usize = 10;
            let m = app.model();
            let of = |id: &String| m.and_then(|m| m.cards.get(id));
            let trees = cards.iter().filter(|c| of(c).is_some_and(|c| c.workspace.as_ref().is_some_and(|w| !w.missing))).count();
            let mut lines = vec![Line::raw(format!(" Archive {} card{} from {name}?", cards.len(), if cards.len() == 1 { "" } else { "s" })), Line::raw("")];
            for id in cards.iter().take(SHOWN) {
                if let Some(c) = of(id) {
                    lines.push(Line::raw(format!("   {}  {}", c.code(), clip(&c.title, 48))));
                }
            }
            if cards.len() > SHOWN {
                lines.push(Line::styled(format!("   …and {} more", cards.len() - SHOWN), Style::default().fg(DIM)));
            }
            if trees > 0 {
                let still = if trees == 1 { "1 still has its worktree, which stays".to_string() } else { format!("{trees} still have their worktrees, which stay") };
                lines.push(Line::raw(""));
                lines.push(Line::styled(format!(" {still} (D on a card cleans up)."), Style::default().fg(Color::Yellow)));
            }
            lines.push(Line::raw(""));
            let buttons = Line::from(vec![Span::raw(" "), key_chip("y"), Span::styled(" yes   ", Style::default().fg(DIM)), key_chip("n"), Span::styled(" no", Style::default().fg(DIM))]);
            let at = lines.len();
            lines.push(buttons.clone());
            let rect = centered(area, 66, lines.len() as u16 + 2);
            hits.add(rect, Target::Dialog);
            let inner = rect.inner(Margin { horizontal: 1, vertical: 1 });
            if at < inner.height as usize {
                hits.chips(Rect { y: inner.y + at as u16, height: 1, ..inner }, &buttons, Alignment::Left, KEY_BG);
            }
            frame.render_widget(Clear, rect);
            frame.render_widget(Paragraph::new(lines).block(dialog_block("Archive")), rect);
        }
        Dialog::Help { scroll } => draw_help(frame, *scroll, area, hits, &app.help_max, &app.help_groups),
        // With nothing but the card it is a plain yes/no, as before.
        Dialog::Delete(d) if d.only_the_card() => confirm(frame, area, "Delete task", &format!("Delete {} \"{}\"? Its story and history go too.", d.card, d.title), hits),
        Dialog::Delete(d) => draw_delete(frame, d, area, hits),
        Dialog::Sessions { card, index } => {
            let list = app.card_sessions(card);
            let mut lines = vec![];
            for (i, s) in list.iter().enumerate() {
                let mark = if *index == i { "▌" } else { " " };
                let style = if *index == i { Style::default().bg(SELECTED_BG).add_modifier(Modifier::BOLD) } else { Style::default() };
                lines.push(Line::styled(format!("{mark}{}", session_summary(s)), style));
                if let Some(last) = s.last.as_deref().filter(|l| !l.is_empty()) {
                    lines.push(Line::styled(format!("    {}", clip(last, 90)), Style::default().fg(DIM)));
                }
            }
            let height = (lines.len() as u16 + 2).min(area.height.saturating_sub(2));
            let rect = centered(area, area.width.saturating_sub(6).clamp(40, 110), height);
            hits.add(rect, Target::Dialog);
            // Keep the chosen one in view.
            let row = lines.iter().position(|l| l.spans.first().is_some_and(|s| s.content.starts_with('▌'))).unwrap_or(0) as u16;
            let scroll = row.saturating_sub(height.saturating_sub(4));
            frame.render_widget(Clear, rect);
            frame.render_widget(Paragraph::new(lines).scroll((scroll, 0)).block(dialog_block(&format!("{card}: agent sessions"))), rect);
        }
        Dialog::SessionLog { title, text, scroll, .. } => {
            let rect = area.inner(Margin { horizontal: 2, vertical: 1 });
            hits.add(rect, Target::Dialog);
            frame.render_widget(Clear, rect);
            let body = match text {
                None => Paragraph::new(Line::styled(" reading…", Style::default().fg(DIM))),
                Some(Err(e)) => Paragraph::new(Line::styled(format!(" {e}"), Style::default().fg(Color::Red))),
                Some(Ok(t)) => Paragraph::new(t.lines().map(|l| Line::raw(l.to_string())).collect::<Vec<_>>()).scroll((*scroll, 0)),
            };
            frame.render_widget(body.block(dialog_block(title)), rect);
        }
        Dialog::CardAgents { card, index } => draw_card_agents(frame, app, card, *index, area, hits),
        Dialog::Give(f) => crate::give::draw(frame, app, f, area, hits),
        Dialog::Changes(f) => crate::changes::draw(frame, app, f, area, hits),
        Dialog::Switch(f) => {
            let mut lines = vec![Line::raw(format!(" Switch {}'s {} to another CLI; its work carries over:", f.card, f.role.name())), Line::raw("")];
            for (i, o) in f.options.iter().enumerate() {
                let style = if i == f.index { Style::default().bg(SELECTED_BG).add_modifier(Modifier::BOLD) } else { Style::default() };
                lines.push(Line::styled(format!(" {}", clip(&o.label, 80)), style));
            }
            let rect = centered(area, 86, lines.len() as u16 + 2);
            hits.add(rect, Target::Dialog);
            let inner = rect.inner(Margin { horizontal: 1, vertical: 1 });
            for i in 0..f.options.len() {
                hits.line(inner, 2 + i, Target::Row(i));
            }
            frame.render_widget(Clear, rect);
            frame.render_widget(Paragraph::new(lines).block(dialog_block("Switch CLI")), rect);
        }
        Dialog::StopAgent { card, role, .. } => {
            confirm(frame, area, "Stop agent", &format!("Stop the {} on {card}? Its session is kept: c then Enter resumes it.", role.name()), hits)
        }
        Dialog::ConfirmResume { card, n, role, to } => {
            confirm(frame, area, "Go back to a session", &format!("{card} is done. Going back to session {n} moves it to {to} and starts the {} there. Move it?", role.name()), hits)
        }
        Dialog::ConfirmMove { card, role, to, .. } => {
            let who = role.name();
            confirm(frame, area, "Move card", &format!("The {who} is working on {card}. Moving it to {to} stops the {who}: each agent works only on its own board. Move it?"), hits)
        }
        Dialog::ConfirmPlan { card, .. } => confirm(
            frame,
            area,
            "Plan this task",
            &format!("Moving {card} to Planning starts the Planner. It reads the code and writes a plan, and changes nothing else. y plans it now, m only moves it."),
            hits,
        ),
        Dialog::ConfirmBatch { text, note, .. } => {
            let text = match note {
                Some(n) => format!("{text} {n}."),
                None => text.clone(),
            };
            // A line per 54 cells of text, plus the border and the buttons.
            let rows = (tasktrail_client::width::width(&text) / 54 + 1) as u16;
            confirm_sized(frame, area, "Move cards", &text, (rows + 3).clamp(6, 14), hits)
        }
        Dialog::LeaveQueue { card, position } => {
            let place = tasktrail_core::model::ordinal(*position);
            confirm(frame, area, "Waiting for a slot", &format!("{card}'s Worker is {place} in the queue. Take it out? It won't start by itself then."), hits)
        }
        Dialog::ConfirmRemoveBoard { name, agent, .. } => {
            let text = if *agent {
                format!("Remove the {name} board and its agent? Cards go straight on to the next board then.")
            } else {
                format!("Remove the {name} board?")
            };
            confirm(frame, area, "Remove board", &text, hits)
        }
        Dialog::ConfirmGroupRemove { group, project } => {
            let text = match project {
                Some(p) => format!("Take {p} out of {group}? Links to it go too."),
                None => format!("Remove the group {group} and its project list?"),
            };
            confirm(frame, area, "Linked groups", &text, hits)
        }
        Dialog::ConfirmRuleRemove { name, .. } => {
            confirm(frame, area, "Agent rules", &format!("Remove the rule \"{name}\"? The agent may then do what it stopped."), hits)
        }
        Dialog::ConfirmMoveEventRemove { line, .. } => {
            confirm(frame, area, "Board events", &format!("Remove the board event \"{line}\"? Cards moving that way then keep their worktree and branch."), hits)
        }
        Dialog::MoveEvent(f) => {
            use tasktrail_client::app::board_events::FIELD_FORCE;
            use tasktrail_core::settings::MoveAction;
            let e = &f.event;
            let mut rows = vec![
                ("When a card moves from", app.board_label(&e.from)),
                ("to", app.board_label(&e.to)),
                ("TaskTrail will", e.action.label().to_string()),
            ];
            if e.action == MoveAction::RemoveBranch {
                rows.push(("Even if not merged", if e.force { "yes: delete it anyway".into() } else { "no: keep a branch whose work is only here".into() }));
            }
            let mut lines = vec![Line::raw(""),];
            let mut choices = Vec::new();
            for (i, (label, value)) in rows.into_iter().enumerate() {
                let style = if i == f.field { Style::default().bg(SELECTED_BG).add_modifier(Modifier::BOLD) } else { Style::default() };
                let shown = if i == FIELD_FORCE { format!("{} {value}", if e.force { "[x]" } else { "[ ]" }) } else { format!("‹ {value} ›") };
                if i != FIELD_FORCE {
                    choices.push((lines.len(), 25, tw::width(&shown) as u16));
                }
                lines.push(Line::from(vec![Span::styled(format!(" {label:<24}"), Style::default().fg(DIM)), Span::styled(shown, style)]));
            }
            lines.push(Line::raw(""));
            let about = match e.action {
                MoveAction::RemoveWorktree => "The branch stays: w makes the worktree again.",
                MoveAction::RemoveBranch => "The worktree goes first; with no worktree, only the branch. origin is never touched.",
            };
            lines.push(Line::styled(format!(" {about}"), Style::default().fg(DIM)));
            lines.push(Line::styled(" Kept always: uncommitted changes, worktrees TaskTrail didn't make or others use.", Style::default().fg(DIM)));
            let rect = centered(area, 86, lines.len() as u16 + 2);
            hits.add(rect, Target::Dialog);
            choice_hits(hits, rect, &choices);
            if f.fields() > FIELD_FORCE {
                // The checkbox: a click switches it.
                let y = rect.y + 1 + 1 + FIELD_FORCE as u16;
                hits.add(Rect { x: rect.x + 1, y, width: rect.width.saturating_sub(2), height: 1 }, Target::Field { index: FIELD_FORCE, step: 1 });
            }
            frame.render_widget(Clear, rect);
            let title = if f.index.is_some() { "Change the board event" } else { "New board event" };
            frame.render_widget(Paragraph::new(lines).block(dialog_block(title)), rect);
        }
        Dialog::NewAgentType { index } => {
            let mut lines = vec![Line::raw("")];
            let kinds = [("1  Column agent", "has its own column and works on each card there"), ("2  Card agent", "you give it a card, or a column without an agent (@)")];
            for (i, (name, about)) in kinds.into_iter().enumerate() {
                let style = if i == *index { Style::default().bg(SELECTED_BG).add_modifier(Modifier::BOLD) } else { Style::default() };
                lines.push(Line::from(vec![Span::styled(format!(" {name:<17}"), style), Span::styled(format!(" {about}"), Style::default().fg(DIM))]));
            }
            let rect = centered(area, 76, lines.len() as u16 + 2);
            hits.add(rect, Target::Dialog);
            let inner = rect.inner(Margin { horizontal: 1, vertical: 1 });
            for i in 0..2 {
                hits.line(inner, 1 + i, Target::Row(i));
            }
            frame.render_widget(Clear, rect);
            frame.render_widget(Paragraph::new(lines).block(dialog_block("A new agent")), rect);
        }
        Dialog::Parts { card, index } => {
            let Some(c) = app.model().and_then(|m| m.cards.get(card)) else { return };
            let members = app.part_rows(card);
            let width = area.width.saturating_sub(6).clamp(30, 90);
            let room = usize::from(area.height.saturating_sub(4)).max(1);
            let first = (index + 1).saturating_sub(room);
            let marks = usize::from(c.parent.as_ref().is_some_and(|p| members.first().is_some_and(|r| r.id == *p)));
            let mut lines = member_lines(&members, *index, first, room, usize::from(width - 2));
            if marks == 1 && first == 0 {
                if let Some(l) = lines.first_mut() {
                    l.spans.push(Span::styled("↑", Style::default().fg(DIM)));
                }
            }
            let rect = centered(area, width, lines.len() as u16 + 2);
            hits.add(rect, Target::Dialog);
            let inner = rect.inner(Margin { horizontal: 1, vertical: 1 });
            for (y, i) in (first..members.len()).take(room).enumerate() {
                hits.line(inner, y, Target::Row(i));
            }
            let title = format!("{} · {} parts", c.code(), members.len() - marks);
            frame.render_widget(Clear, rect);
            frame.render_widget(Paragraph::new(lines).block(dialog_block(&title)), rect);
        }
        Dialog::Worktree { key, card, index } => {
            let Some(group) = app.model().and_then(|m| m.group(key)) else { return };
            let members = app.worktree_members(key);
            let workspace = app.model().and_then(|m| m.cards.get(card)).and_then(|c| c.workspace.as_ref());
            let width = area.width.saturating_sub(6).clamp(30, 90);
            let inner_w = usize::from(width - 2);
            let dim = Style::default().fg(DIM);
            let field = |k: &str, v: &str| Line::from(vec![Span::styled(format!(" {k:<8}"), dim), Span::raw(clip(v, inner_w.saturating_sub(9)))]);
            let mut lines = vec![
                field("Branch", workspace.map_or("", |w| w.branch.as_str())),
                field("Folder", workspace.map_or(key.as_str(), |w| w.worktree.as_str())),
                Line::raw(""),
            ];
            let head = lines.len();
            // As many rows as fit, the chosen one among them.
            let room = usize::from(area.height.saturating_sub(4)).saturating_sub(head).max(1);
            let first = (index + 1).saturating_sub(room);
            lines.extend(member_lines(&members, *index, first, room, inner_w));
            let rect = centered(area, width, lines.len() as u16 + 2);
            hits.add(rect, Target::Dialog);
            let inner = rect.inner(Margin { horizontal: 1, vertical: 1 });
            for (y, i) in (first..members.len()).take(room).enumerate() {
                hits.line(inner, head + y, Target::Row(i));
            }
            let folder = group.key.rsplit('/').next().unwrap_or_default();
            let title = format!("{} · Shared worktree · {folder} · {} cards", group.label(), members.len());
            frame.render_widget(Clear, rect);
            frame.render_widget(Paragraph::new(lines).block(dialog_block(&title).border_style(Style::default().fg(crate::tiles::group_color(group.number)))), rect);
        }
        Dialog::ConfirmAgentRemove { name } => {
            let scope = if app.rules_here() { " from this project" } else { "" };
            confirm(frame, area, "Agent rules", &format!("Remove the {name}{scope}? Its board becomes a plain column, and the cards on it stay there."), hits)
        }
        Dialog::Input { title, input, .. } => {
            let rect = centered(area, area.width.saturating_sub(8).clamp(30, 90), 4);
            hits.add(rect, Target::Dialog);
            frame.render_widget(Clear, rect);
            let block = dialog_block(title);
            let inner = block.inner(rect);
            frame.render_widget(block, rect);
            let [_, line] = Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).areas(inner);
            let w = line.width.saturating_sub(2) as usize;
            let (shown, cursor_x) = input.view(w);
            frame.render_widget(Paragraph::new(format!(" {shown}")).bg(SELECTED_BG), line);
            set_cursor(frame, line, 1 + cursor_x as u16, 0);
        }
        Dialog::SettingsSearch { input, index } => draw_settings_search(frame, app, input, *index, area, hits),
        Dialog::SettingEdit(edit) => draw_setting_edit(frame, app, edit, area, hits),
        Dialog::ModelPick(pick) => draw_model_pick(frame, app, pick, area, hits),
        Dialog::Work(form) => draw_work(frame, form, area, hits),
        Dialog::AlsoOpen { card, group, options, index } => {
            let mut lines = vec![Line::raw(format!(" Open {card}'s branch in other projects of {group} (same port block):")), Line::raw("")];
            for (i, o) in options.iter().enumerate() {
                let mark = if o.open { "[open]" } else if o.ticked { "[x]" } else { "[ ]" };
                let style = if i == *index { Style::default().bg(SELECTED_BG).add_modifier(Modifier::BOLD) } else if o.open { Style::default().fg(DIM) } else { Style::default() };
                lines.push(Line::styled(format!(" {mark:<7}{}{}", tw::pad(&o.name, 16), o.path), style));
            }
            let rect = centered(area, 76, lines.len() as u16 + 2);
            hits.add(rect, Target::Dialog);
            let inner = rect.inner(Margin { horizontal: 1, vertical: 1 });
            for i in 0..options.len() {
                hits.line(inner, 2 + i, Target::Row(i));
            }
            frame.render_widget(Clear, rect);
            frame.render_widget(Paragraph::new(lines).block(dialog_block("Also open in")), rect);
        }
        Dialog::Cleanup { card, steps, blocked } => {
            let mut lines = vec![Line::raw(format!(" Cleaning up {card}:")), Line::raw("")];
            lines.extend(steps.iter().map(|s| Line::raw(format!("  · {}", clip(s, 90)))));
            if steps.is_empty() {
                lines.push(Line::styled("  nothing left to remove", Style::default().fg(DIM)));
            }
            if !blocked.is_empty() {
                lines.push(Line::raw(""));
                lines.push(Line::styled(" Can't clean up yet:", Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)));
                lines.extend(blocked.iter().map(|s| Line::styled(format!("  ! {}", clip(s, 90)), Style::default().fg(Color::Yellow))));
            } else {
                lines.push(Line::raw(""));
                lines.push(Line::styled(" The card stays (with its history); y goes ahead.", Style::default().fg(DIM)));
            }
            let rect = centered(area, area.width.saturating_sub(6).clamp(40, 100), lines.len() as u16 + 2);
            hits.add(rect, Target::Dialog);
            frame.render_widget(Clear, rect);
            frame.render_widget(Paragraph::new(lines).block(dialog_block("Clean up")), rect);
        }
        Dialog::Fetch(f) => draw_fetch(frame, app, f, area, hits),
        Dialog::Agent(f) => crate::agent_panel::draw(frame, app, f, area, hits),
        Dialog::StatusRule(f) => {
            let rules = app.status_rules.clone().unwrap_or_default();
            let loading = app.status_rules.is_none();
            let project = rules.projects.get(f.project).cloned().unwrap_or_else(|| if loading { "…".into() } else { "(none in vivasync's config)".into() });
            let task = App::rule_options(&rules, f.project, false).get(f.task).cloned().unwrap_or_default();
            let issue = App::rule_options(&rules, f.project, true).get(f.issue).cloned().unwrap_or_default();
            let rows = [
                ("VivaOS project", project),
                ("Tasks move to", task),
                ("Issues move to", issue),
                ("Only once pushed", if f.on_push { "yes".into() } else { "no".into() }),
            ];
            let mut lines = vec![Line::raw(format!(" When work lands on {}:", f.branch)), Line::raw("")];
            let mut choices = Vec::new();
            for (i, (label, value)) in rows.into_iter().enumerate() {
                let style = if i == f.field { Style::default().bg(SELECTED_BG).add_modifier(Modifier::BOLD) } else { Style::default() };
                choices.push((lines.len(), 19, tw::width(&format!("‹ {value} ›")) as u16));
                lines.push(Line::from(vec![Span::styled(format!(" {label:<18}"), Style::default().fg(DIM)), Span::styled(format!("‹ {value} ›"), style)]));
            }
            lines.push(Line::raw(""));
            let key = rules.repo_key.clone().map(|k| format!("mainBranches.{k}.{}", f.branch)).unwrap_or_else(|| "a new repo entry".into());
            lines.push(Line::styled(format!(" Saved in vivasync's config.json ({key}); vivasync moves the cards."), Style::default().fg(DIM)));
            let rect = centered(area, 76, lines.len() as u16 + 2);
            hits.add(rect, Target::Dialog);
            choice_hits(hits, rect, &choices);
            frame.render_widget(Clear, rect);
            frame.render_widget(Paragraph::new(lines).block(dialog_block("VivaOS status rule")), rect);
        }
        Dialog::MakeTask(f) => {
            let rules = app.status_rules.clone().unwrap_or_default();
            let project = rules.projects.get(f.project).cloned().unwrap_or_else(|| "…".into());
            let status = rules.workflow.get(&project).and_then(|w| w.task.get(f.status).cloned()).unwrap_or_else(|| "…".into());
            let mut lines = vec![Line::raw(format!(" Create {} as a story in VivaOS, from its plan or story:", f.card)), Line::raw("")];
            let mut choices = Vec::new();
            for (i, (label, value)) in [("VivaOS project", project), ("Status", status)].into_iter().enumerate() {
                let style = if i == f.field { Style::default().bg(SELECTED_BG).add_modifier(Modifier::BOLD) } else { Style::default() };
                choices.push((lines.len(), 17, tw::width(&format!("‹ {value} ›")) as u16));
                lines.push(Line::from(vec![Span::styled(format!(" {label:<16}"), Style::default().fg(DIM)), Span::styled(format!("‹ {value} ›"), style)]));
            }
            lines.push(Line::raw(""));
            lines.push(Line::styled(format!(" Its id {} stays: commits already tagged with it still count.", f.card), Style::default().fg(DIM)));
            let rect = centered(area, 72, lines.len() as u16 + 2);
            hits.add(rect, Target::Dialog);
            choice_hits(hits, rect, &choices);
            frame.render_widget(Clear, rect);
            frame.render_widget(Paragraph::new(lines).block(dialog_block("Make it a VivaOS task")), rect);
        }
        Dialog::Projects { list, index } => {
            let open = app.model().map(|m| m.meta.id.clone());
            let mut lines = vec![Line::styled(" Open another project in this window; agents keep running.", Style::default().fg(DIM)), Line::raw("")];
            let first = lines.len();
            match list {
                None => lines.push(Line::styled(" Reading the projects…", Style::default().fg(DIM))),
                Some(l) if l.is_empty() => lines.push(Line::styled(" No projects yet: run tasktrail init in a repo.", Style::default().fg(DIM))),
                Some(l) => {
                    for (i, p) in l.iter().enumerate() {
                        let on = i == *index;
                        let style = if on { Style::default().bg(SELECTED_BG).add_modifier(Modifier::BOLD) } else { Style::default() };
                        let mut spans = vec![
                            Span::styled(if on { "▌" } else { " " }, Style::default().fg(ACCENT)),
                            Span::styled(format!("{} {:<24}", if i < 9 { (i + 1).to_string() } else { " ".into() }, clip(&p.name, 24)), style),
                            Span::styled(format!(" {}", clip(&p.repo_path, 44)), Style::default().fg(DIM)),
                        ];
                        if open.as_deref() == Some(p.id.as_str()) {
                            spans.push(Span::styled("  open here", Style::default().fg(ACCENT)));
                        }
                        if p.waiting > 0 {
                            spans.push(Span::styled(format!("  ? {} waiting", p.waiting), Style::default().fg(Color::Black).bg(Color::Yellow)));
                        }
                        if p.running > 0 {
                            spans.push(Span::styled(format!("  ● {} running", p.running), Style::default().fg(Color::Green)));
                        }
                        if !p.exists {
                            spans.push(Span::styled("  folder gone", Style::default().fg(Color::Red)));
                        }
                        lines.push(Line::from(spans));
                    }
                }
            }
            let rect = centered(area, area.width.saturating_sub(6).clamp(40, 110), (lines.len() as u16 + 2).min(area.height.saturating_sub(2)));
            hits.add(rect, Target::Dialog);
            if let Some(l) = list {
                let rows = Rect { x: rect.x + 1, y: rect.y + 1 + first as u16, width: rect.width.saturating_sub(2), height: rect.height.saturating_sub(2 + first as u16) };
                hits.rows(rows, 0, l.len(), Target::Row);
            }
            frame.render_widget(Clear, rect);
            frame.render_widget(Paragraph::new(lines).block(dialog_block("Projects")), rect);
        }
        Dialog::LogWork(f) => {
            let field = |i: usize, label: &str, value: String| {
                let on = f.field == i;
                Line::from(vec![
                    Span::styled(format!(" {label:<10}"), if on { Style::default().fg(ACCENT).add_modifier(Modifier::BOLD) } else { Style::default().fg(DIM) }),
                    Span::styled(format!(" {value}{} ", if on { "▏" } else { "" }), if on { Style::default().bg(SELECTED_BG) } else { Style::default() }),
                ])
            };
            let agents = if let Some(sum) = &f.sum {
                format!("The task's time: {sum}; rounded up below.")
            } else if f.suggested == 0 {
                "No agent time is unlogged on this card: type the time you spent.".to_string()
            } else {
                format!("Its agents worked {} that isn't logged yet; rounded up below.", tasktrail_client::worklog::duration_text(f.suggested))
            };
            let mut lines = vec![
                Line::raw(format!(" Log time today on VivaOS {}.", f.code)),
                Line::styled(format!(" {agents}"), Style::default().fg(DIM)),
                Line::raw(""),
                field(0, "Time", f.duration.text()),
                field(1, "Note", f.note.text()),
            ];
            if let Some(p) = &f.problem {
                lines.push(Line::raw(""));
                lines.push(Line::styled(format!(" {p}"), Style::default().fg(Color::Red)));
            }
            let rect = centered(area, 76, lines.len() as u16 + 2);
            hits.add(rect, Target::Dialog);
            for i in 0..2 {
                hits.add(Rect { x: rect.x + 1, y: rect.y + 4 + i as u16, width: rect.width.saturating_sub(2), height: 1 }, Target::Field { index: i, step: 0 });
            }
            frame.render_widget(Clear, rect);
            frame.render_widget(Paragraph::new(lines).block(dialog_block("Log work")), rect);
        }
        Dialog::MergeChoice { card, branch, own, other, sharing, needs, index, .. } => {
            let short = |c: &tasktrail_proto::CommitLine| format!("   {} {}", &c.hash[..c.hash.len().min(8)], clip(&c.subject, 70));
            let option = |i: usize, text: String, enabled: bool| {
                let mark = if *index == i { "▌" } else { " " };
                let style = if !enabled {
                    Style::default().fg(DIM)
                } else if *index == i {
                    Style::default().bg(SELECTED_BG).add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                Line::styled(format!("{mark}{} {text}", i + 1), style)
            };
            let mut lines = Vec::new();
            if !sharing.is_empty() {
                // PLAN.md, 23.6: other cards work on the same branch.
                lines.push(Line::raw(format!(" {card} shares its branch with:")));
                for s in sharing.iter() {
                    let note = if needs.contains(&s.id) { " · its commits build on these" } else { "" };
                    lines.push(Line::styled(format!("   {} {} ({} commit(s)){note}", s.code, clip(&s.title, 50), s.commits), Style::default().fg(Color::Cyan)));
                }
                lines.push(Line::raw(""));
            }
            if !other.is_empty() {
                lines.push(Line::raw(format!(" Merging {card} into {branch} would also bring {} commit(s) that aren't the task's:", other.len())));
                lines.push(Line::raw(""));
            }
            let shown = 8;
            lines.extend(other.iter().take(shown).map(|c| Line::styled(short(c), Style::default().fg(Color::Yellow))));
            if other.len() > shown {
                lines.push(Line::styled(format!("   … and {} more", other.len() - shown), Style::default().fg(DIM)));
            }
            lines.push(Line::raw(""));
            let first_option = lines.len();
            let codes = |ids: &[String]| ids.iter().map(|id| sharing.iter().find(|s| s.id == *id).map_or(id.clone(), |s| s.code.clone())).collect::<Vec<_>>().join(", ");
            let whole = if sharing.is_empty() {
                format!("Whole branch: the task's {} commit(s) and these {}", own.len(), other.len())
            } else {
                let all: Vec<String> = sharing.iter().map(|s| s.id.clone()).collect();
                format!("Whole branch: {} commit(s); {} move with it", own.len() + other.len(), codes(&all))
            };
            lines.push(option(0, whole, true));
            let mut alone = format!("Only the task's own {} commit(s), cherry-picked onto {branch}", own.len());
            if !needs.is_empty() {
                alone.push_str(&format!(" (they build on {}'s)", codes(needs)));
            }
            lines.push(option(1, alone, !own.is_empty()));
            if !needs.is_empty() {
                lines.push(option(2, format!("The task's own commits and {}'s, cherry-picked; {} move with it", codes(needs), codes(needs)), !own.is_empty()));
            }
            lines.extend(own.iter().take(shown).map(|c| Line::styled(short(c), Style::default().fg(DIM))));
            let rect = centered(area, area.width.saturating_sub(6).clamp(40, 100), lines.len() as u16 + 2);
            hits.add(rect, Target::Dialog);
            let inner = rect.inner(Margin { horizontal: 1, vertical: 1 });
            hits.line(inner, first_option, Target::Row(0));
            hits.line(inner, first_option + 1, Target::Row(1));
            if !needs.is_empty() {
                hits.line(inner, first_option + 2, Target::Row(2));
            }
            frame.render_widget(Clear, rect);
            frame.render_widget(Paragraph::new(lines).block(dialog_block("What should the merge bring?")), rect);
        }
        Dialog::RenameProject { name } => {
            let rect = centered(area, 60, 5);
            hits.add(rect, Target::Dialog);
            frame.render_widget(Clear, rect);
            let block = dialog_block("Rename the project");
            let inner = block.inner(rect);
            frame.render_widget(block, rect);
            let [label, input] = Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).areas(inner);
            frame.render_widget(Paragraph::new(" Name (only the shown name changes)").fg(DIM), label);
            let w = input.width.saturating_sub(2) as usize;
            let (shown, cursor_x) = name.view(w);
            frame.render_widget(Paragraph::new(format!(" {shown}")).bg(SELECTED_BG), input);
            set_cursor(frame, input, 1 + cursor_x as u16, 0);
        }
        Dialog::AddColumn(form) => draw_add_column_dialog(frame, form, area, hits),
        Dialog::BoardSettings(form) => draw_board_settings(frame, form, area, hits),
        Dialog::CloneTo { card, boards, index } => {
            let rect = centered(area, area.width.saturating_sub(6).clamp(30, 56), (boards.len() as u16 + 3).min(area.height));
            hits.add(rect, Target::Dialog);
            frame.render_widget(Clear, rect);
            let title = format!("Clone {card} onto");
            let block = dialog_block(&title);
            let inner = block.inner(rect);
            frame.render_widget(block, rect);
            let first = index.saturating_sub(inner.height.saturating_sub(1) as usize);
            let lines: Vec<Line> = boards
                .iter()
                .enumerate()
                .skip(first)
                .map(|(i, (_, name))| {
                    let style = if i == *index { Style::default().bg(SELECTED_BG) } else { Style::default() };
                    Line::styled(format!(" {name}"), style)
                })
                .collect();
            frame.render_widget(Paragraph::new(lines), inner);
        }
        Dialog::Task(form) => {
            let width = area.width.saturating_sub(8).clamp(30, 100);
            let height = area.height.saturating_sub(4).clamp(10, 30);
            let rect = centered(area, width, height);
            hits.add(rect, Target::Dialog);
            frame.render_widget(Clear, rect);
            let name = if form.editing.is_some() { "Edit task" } else { "New local task" };
            let block = dialog_block(name);
            let inner = block.inner(rect);
            frame.render_widget(block, rect);
            if form.loading {
                frame.render_widget(Paragraph::new(" Loading the story…").fg(DIM), inner);
                return;
            }
            // A new task has a third field, its number (PLAN-29, 29.3b).
            let new = form.editing.is_none();
            let number_rows = if new { 4 } else { 0 };
            let [tl, ti, _, numbers, sl, sa] = Layout::vertical([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(number_rows),
                Constraint::Length(1),
                Constraint::Min(1),
            ])
            .areas(inner);
            hits.add(tl.union(ti), Target::Field { index: 0, step: 0 });
            hits.add(sl.union(sa), Target::Field { index: 1, step: 0 });
            let label = |f: Field, text: &'static str| {
                let s = if form.focus == f { Style::default().fg(ACCENT).add_modifier(Modifier::BOLD) } else { Style::default() };
                Paragraph::new(Span::styled(text, s))
            };
            frame.render_widget(label(Field::Title, " Title"), tl);
            // Long titles scroll so the cursor stays visible.
            let title_w = ti.width.saturating_sub(2) as usize;
            let (title, title_x) = form.title.view(title_w);
            frame.render_widget(Paragraph::new(format!(" {title}")).bg(SELECTED_BG), ti);
            let mut number_cursor = None;
            if new {
                let [nl, ni, nh] = Layout::vertical([Constraint::Length(1), Constraint::Length(1), Constraint::Length(2)]).areas(numbers);
                hits.add(nl.union(ni), Target::Field { index: 2, step: 0 });
                frame.render_widget(label(Field::Number, " Task number (optional)"), nl);
                let nw = ni.width.saturating_sub(2) as usize;
                let (number, number_x) = form.number.view(nw);
                frame.render_widget(Paragraph::new(format!(" {number}")).bg(SELECTED_BG), ni);
                number_cursor = Some((ni, 1 + number_x as u16));
                if form.asking_code {
                    frame.render_widget(Paragraph::new(format!(" {}", tasktrail_client::app::TASK_CODE_QUESTION)).fg(Color::Yellow).wrap(Wrap { trim: false }), nh);
                } else {
                    frame.render_widget(Paragraph::new(format!(" {}", tasktrail_client::app::TASK_NUMBER_HINT)).fg(DIM), nh);
                }
            }
            frame.render_widget(label(Field::Story, " Story (what to build and why; Enter adds a line)"), sl);
            // Long lines wrap at the box's edge.
            let width = wrap_width(sa);
            form.story.set_width(width);
            let (rows, (row, col)) = form.story.layout(width);
            let skip = row.saturating_sub(sa.height.saturating_sub(1) as usize);
            // Shown as typed, coloured by its Markdown, so the cursor lines up with the text.
            let source = form.story.lines();
            let code = crate::markdown::code_lines(&source);
            let story: Vec<Line> = rows.iter().skip(skip).map(|r| crate::markdown::source_line(&r.text, code[r.line])).collect();
            frame.render_widget(Paragraph::new(Text::from(story)).bg(Color::Indexed(235)), sa);
            match form.focus {
                Field::Title => set_cursor(frame, ti, 1 + title_x as u16, 0),
                Field::Number => {
                    if let Some((ni, x)) = number_cursor {
                        set_cursor(frame, ni, x, 0)
                    }
                }
                Field::Story => set_cursor(frame, sa, 1 + col as u16, (row - skip) as u16),
            }
        }
    }
}

/// A column's name, and what it does about branches and tasks coming back.
fn draw_board_settings(frame: &mut Frame, form: &BoardForm, area: Rect, hits: &mut Hits) {
    let height = (form.fields().len() as u16 + 5).min(area.height);
    let rect = centered(area, area.width.saturating_sub(6).clamp(40, 76), height);
    hits.add(rect, Target::Dialog);
    frame.render_widget(Clear, rect);
    let title = format!("{} column", form.of.name);
    let block = dialog_block(&title);
    let inner = block.inner(rect).inner(Margin { horizontal: 1, vertical: 0 });
    frame.render_widget(block, rect);
    let row = |field: BoardField, label: &str, value: String| {
        let on = form.field == field;
        let style = if on { Style::default().bg(SELECTED_BG) } else { Style::default() };
        Line::from(vec![
            Span::styled(format!("{label:<14}"), Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)),
            Span::styled(if on && field != BoardField::Name { format!("‹ {value} ›") } else { format!("  {value}") }, style),
        ])
    };
    let mut lines: Vec<Line> = Vec::new();
    for field in form.fields() {
        lines.push(match field {
            BoardField::Name => row(field, "Name", form.name.text().to_string()),
            BoardField::Branch => row(field, "Branch", form.branch.label().to_string()),
            BoardField::Return => row(field, "Come back", form.returns.label().to_string()),
            BoardField::Agent => row(field, "Agent", form.agent.clone().unwrap_or_else(|| "the column's own".into())),
            BoardField::Limit(i) => row(field, LIMITS[i].0, LIMITS[i].1[form.limit_at(i)].to_string()),
        });
    }
    let about = match form.field {
        BoardField::Name => "Cards, commands and agents are unaffected by a new name.",
        BoardField::Branch => match form.branch {
            BranchNeed::NotNeeded => "A task here needs no branch.",
            BranchNeed::MadeHere => "A task without a branch gets one here, from the default source branch.",
            BranchNeed::Required => "A task moves here only once it has its branch.",
        },
        BoardField::Return => "Whether a task that is elsewhere can be moved back to this column.",
        BoardField::Agent => "Who does this column's job, with their model, rules and conversation. The same agent on two columns keeps one conversation per task.",
        BoardField::Limit(_) => "Holds any agent here, beside its own rules. A column never allows more.",
    };
    // The rows scroll on a short screen; what the chosen one means stays below.
    let [body, foot] = Layout::vertical([Constraint::Min(1), Constraint::Length(2)]).areas(inner);
    let at = form.fields().iter().position(|f| *f == form.field).unwrap_or(0) as u16;
    let top = at.saturating_sub(body.height.saturating_sub(1));
    frame.render_widget(Paragraph::new(lines).scroll((top, 0)), body);
    frame.render_widget(Paragraph::new(about).fg(DIM).wrap(Wrap { trim: false }), foot);
    if form.field == BoardField::Name {
        let (_, x) = form.name.view(inner.width.saturating_sub(16) as usize);
        set_cursor(frame, inner, 16 + x as u16, 0);
    }
}

/// Adding a column: a branch of the repo, or a regular column with a name.
fn draw_add_column_dialog(frame: &mut Frame, form: &AddColumnForm, area: Rect, hits: &mut Hits) {
    let branch = form.kind == ColumnType::Branch;
    let rows = form.branches.as_ref().map_or(1, |b| b.len().max(1)) as u16;
    let height = if branch { (rows + 11).min(area.height.saturating_sub(2)).clamp(12, 24) } else { 10 };
    let rect = centered(area, area.width.saturating_sub(6).clamp(40, 76), height);
    hits.add(rect, Target::Dialog);
    frame.render_widget(Clear, rect);
    let block = dialog_block("Add a column");
    let inner = block.inner(rect).inner(Margin { horizontal: 1, vertical: 0 });
    frame.render_widget(block, rect);
    let [tabs, about, _, label, input, body, foot] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(2),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .areas(inner);

    let tab = |on: bool, text: &'static str| {
        if on {
            Span::styled(format!(" {text} "), Style::default().fg(Color::Black).bg(ACCENT).add_modifier(Modifier::BOLD))
        } else {
            Span::styled(format!(" {text} "), Style::default().fg(DIM))
        }
    };
    let (branch_tab, regular_tab) = (tab(branch, "⎇ Branch column"), tab(!branch, "▤ Regular column"));
    hits.spans(tabs, [(branch_tab.width() as u16, Some(Target::Tab(0))), (1, None), (regular_tab.width() as u16, Some(Target::Tab(1)))]);
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            branch_tab,
            Span::raw(" "),
            regular_tab,
            Span::styled("   Tab switches", Style::default().fg(FAINT)),
        ])),
        tabs,
    );
    let text = if branch {
        "A branch of this repo. Moving a card onto it merges the card's branch into it."
    } else {
        "A column for your own workflow (Review, QA, Blocked…). Cards keep their branch and agents; it goes after Work in Progress."
    };
    frame.render_widget(Paragraph::new(text).fg(DIM).wrap(Wrap { trim: true }), about);

    let field = if branch { "Branch" } else { "Name" };
    frame.render_widget(Paragraph::new(field).fg(ACCENT).add_modifier(Modifier::BOLD), label);
    let (value, placeholder) = if branch { (&form.filter, " type to filter the branches") } else { (&form.name, " e.g. Review") };
    let w = input.width.saturating_sub(2) as usize;
    let (shown, cursor_x) = value.view(w);
    let line = if shown.is_empty() { Span::styled(placeholder, Style::default().fg(FAINT)) } else { Span::raw(format!(" {shown}")) };
    frame.render_widget(Paragraph::new(line).bg(SELECTED_BG), input);
    set_cursor(frame, input, 1 + cursor_x as u16, 0);

    if branch {
        match &form.branches {
            None => frame.render_widget(Paragraph::new(" Reading the branches…").fg(DIM), body),
            Some(_) => {
                let matches = form.matches();
                if matches.is_empty() {
                    let text = if form.filter.is_empty() { " Every branch has a column already." } else { " No branch matches." };
                    frame.render_widget(Paragraph::new(text).fg(DIM), body);
                } else {
                    let items: Vec<ListItem> = matches
                        .iter()
                        .map(|b| {
                            let mut spans = vec![Span::raw(format!(" {}", b.name))];
                            if b.remote_only {
                                spans.push(Span::styled("  origin only", Style::default().fg(DIM)));
                            }
                            if b.in_primary {
                                spans.push(Span::styled("  checked out", Style::default().fg(DIM)));
                            }
                            if let Some(c) = &b.card {
                                spans.push(Span::styled(format!("  {c}'s branch"), Style::default().fg(Color::Yellow)));
                            }
                            ListItem::new(Line::from(spans))
                        })
                        .collect();
                    let list = List::new(items)
                        .highlight_style(Style::default().bg(SELECTED_BG).add_modifier(Modifier::BOLD))
                        .highlight_symbol("▌");
                    let mut state = ListState::default().with_selected(Some(form.selected));
                    let rows = body.inner(Margin { horizontal: 0, vertical: 1 });
                    frame.render_stateful_widget(list, rows, &mut state);
                    hits.rows(rows, state.offset(), matches.len(), Target::Row);
                }
            }
        }
    }

    let foot_line = if let Some(p) = &form.problem {
        Line::styled(format!(" {p}"), Style::default().fg(Color::Red))
    } else {
        let mut spans = vec![];
        if branch {
            spans.extend([key_chip("↑↓"), Span::styled(" pick  ", Style::default().fg(DIM))]);
        }
        spans.extend([
            key_chip("Enter"),
            Span::styled(" add  ", Style::default().fg(DIM)),
            key_chip("Esc"),
            Span::styled(" cancel", Style::default().fg(DIM)),
        ]);
        Line::from(spans)
    };
    hits.chips(foot, &foot_line, Alignment::Left, KEY_BG);
    frame.render_widget(Paragraph::new(foot_line), foot);
}

/// Searching VivaOS: the text and a Search button, then the headers found.
fn draw_fetch(frame: &mut Frame, app: &App, f: &tasktrail_client::app::tracker::FetchForm, area: Rect, hits: &mut Hits) {
    use tasktrail_client::app::tracker::FetchForm;
    const SHOWN: usize = 10;
    let found = f.hits.as_deref().unwrap_or_default();
    let list_h = if found.is_empty() { 1 } else { found.len().min(SHOWN) as u16 };
    let rect = centered(area, area.width.saturating_sub(8).clamp(40, 90), 7 + list_h + 2);
    hits.add(rect, Target::Dialog);
    frame.render_widget(Clear, rect);
    let block = dialog_block("Find a VivaOS card");
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    let [project, _, label, line, _, list, _] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(list_h),
        Constraint::Min(0),
    ])
    .areas(inner);

    // Where to search: a code can be in more than one VivaOS project.
    let choice = format!("‹ {} ›", f.project_label());
    let at = " Project  ".chars().count() as u16;
    let style = if f.on_project { Style::default().bg(SELECTED_BG).add_modifier(Modifier::BOLD) } else { Style::default() };
    let note = if f.projects.is_empty() { "   (vivasync lists no projects)" } else { "" };
    frame.render_widget(
        Paragraph::new(Line::from(vec![Span::styled(" Project  ", Style::default().fg(DIM)), Span::styled(choice.clone(), style), Span::styled(note, Style::default().fg(DIM))])),
        project,
    );
    let w = tw::width(&choice) as u16;
    hits.add(project, Target::Field { index: 1, step: 0 });
    hits.add(Rect { x: project.x + at, width: 2, ..project }.intersection(project), Target::Field { index: 1, step: -1 });
    hits.add(Rect { x: project.x + at + w.saturating_sub(2), width: 2, ..project }.intersection(project), Target::Field { index: 1, step: 1 });
    frame.render_widget(Paragraph::new(" Codes (like TK-0084, ST-0050) or words of the title").fg(DIM), label);

    // The text, and the Search button at its end.
    let button = if f.searching.is_some() { " Searching… " } else { " Search " };
    let bw = button.chars().count() as u16;
    let [text, _, btn] = Layout::horizontal([Constraint::Min(1), Constraint::Length(1), Constraint::Length(bw)]).areas(line);
    hits.add(text, Target::Field { index: 0, step: 0 });
    let w = text.width.saturating_sub(2) as usize;
    let (shown, cursor_x) = f.query.view(w);
    let text_bg = if f.in_list || f.on_project { Color::Reset } else { SELECTED_BG };
    frame.render_widget(Paragraph::new(format!(" {shown}")).bg(text_bg), text);
    let btn_style = if f.searching.is_some() { Style::default().fg(DIM).bg(KEY_BG) } else { Style::default().fg(Color::Black).bg(ACCENT).add_modifier(Modifier::BOLD) };
    frame.render_widget(Paragraph::new(button).style(btn_style), btn);
    hits.add(btn, Target::Key(FetchForm::SEARCH));
    if !f.in_list && !f.on_project {
        set_cursor(frame, text, 1 + cursor_x as u16, 0);
    }

    // What the search found: headers only.
    if let Some(e) = &f.error {
        frame.render_widget(Paragraph::new(format!(" {}", clip(e, list.width.saturating_sub(2) as usize))).fg(Color::Red), list);
    } else if f.searching.is_some() && f.hits.is_none() {
        let what = if f.looking_up.is_some() { " Looking the codes up in VivaOS…" } else { " Searching VivaOS…" };
        frame.render_widget(Paragraph::new(what).fg(DIM), list);
    } else if f.hits.is_none() {
        frame.render_widget(Paragraph::new(" Enter or Search looks for matching cards; only their titles load.").fg(DIM), list);
    } else if found.is_empty() {
        frame.render_widget(Paragraph::new(format!(" Nothing matches \"{}\".", f.searched)).fg(DIM), list);
    } else {
        let first = f.selected.saturating_sub(SHOWN - 1).min(found.len().saturating_sub(SHOWN));

        let width = list.width as usize;
        // `[x] TK-0084  Fix GRN filter    Financfy · To Do` (PLAN-29, 29.2).
        let lines: Vec<Line> = found
            .iter()
            .enumerate()
            .skip(first)
            .take(SHOWN)
            .map(|(i, h)| {
                let picked = f.in_list && i == f.selected;
                let base = if picked { Style::default().bg(SELECTED_BG).add_modifier(Modifier::BOLD) } else { Style::default() };
                let blocked = tasktrail_client::app::tracker::row_blocked(h, app.on_board(h));
                let tail = match blocked {
                    Some(why) => [h.project.as_str(), why].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" · "),
                    None => [h.project.as_str(), h.status.as_str()].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" · "),
                };
                let mark = if f.is_ticked(i) && blocked.is_none() { " [x] " } else { " [ ] " };
                let head = format!("{:<9} ", h.code);
                let room = width.saturating_sub(tw::width(mark) + tw::width(&head) + tw::width(&tail) + 2);
                let title = clip(&h.title, room);
                let pad = room.saturating_sub(tw::width(&title));
                Line::from(vec![
                    Span::styled(mark, if blocked.is_some() { base.fg(DIM) } else { base.fg(ACCENT) }),
                    Span::styled(head, base.fg(ACCENT)),
                    Span::styled(title, if blocked.is_some() { base.fg(DIM) } else { base }),
                    Span::styled(format!("{}{tail} ", " ".repeat(pad + 1)), base.fg(DIM)),
                ])
            })
            .collect();
        for i in 0..lines.len() {
            hits.add(Rect { y: list.y + i as u16, height: 1, ..list }, Target::Row(first + i));
        }
        frame.render_widget(Paragraph::new(lines), list);
    }
}

/// The ‹ › choice rows of a form drawn in `rect`: (line, where the ‹ is, the choice's width).
pub(crate) fn choice_hits(hits: &mut Hits, rect: Rect, choices: &[(usize, u16, u16)]) {
    let inner = rect.inner(Margin { horizontal: 1, vertical: 1 });
    for (i, &(line, x, w)) in choices.iter().enumerate() {
        hits.line(inner, line, Target::Field { index: i, step: 0 });
        let row = Rect { x: inner.x, y: inner.y + line as u16, width: inner.width, height: 1 };
        if line < inner.height as usize {
            hits.add(Rect { x: row.x + x, width: 2, ..row }.intersection(row), Target::Field { index: i, step: -1 });
            hits.add(Rect { x: row.x + x + w.saturating_sub(2), width: 2, ..row }.intersection(row), Target::Field { index: i, step: 1 });
        }
    }
}

/// The keys, grouped, in a scrollable box.
fn draw_help(frame: &mut Frame, scroll: u16, area: Rect, hits: &mut Hits, help_max: &std::cell::Cell<u16>, groups_at: &std::cell::RefCell<Vec<u16>>) {
    // Keys stay in a narrow column, and a long description wraps under itself instead of
    // running off the edge of the box.
    let key_w = 20usize;
    let box_w = area.width.saturating_sub(4).min(110);
    let text_w = (box_w as usize).saturating_sub(key_w + 8).max(20);
    let mut lines: Vec<Line> = Vec::new();
    let mut starts = Vec::new();
    for (group, keys) in HELP {
        starts.push(lines.len() as u16);
        lines.push(Line::styled(format!(" {group}"), Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)));
        for (k, what) in keys.iter() {
            let mut rows = wrap_words(what, text_w).into_iter();
            // A key too long for its column gets the line to itself.
            if k.chars().count() > key_w - 1 {
                lines.push(Line::styled(format!("   {k}"), Style::default().fg(KEY_FG)));
                for r in rows {
                    lines.push(Line::raw(format!("   {:<key_w$}{r}", "")));
                }
                continue;
            }
            lines.push(Line::from(vec![Span::styled(format!("   {k:<key_w$}"), Style::default().fg(KEY_FG)), Span::raw(rows.next().unwrap_or_default())]));
            for r in rows {
                lines.push(Line::raw(format!("   {:<key_w$}{r}", "")));
            }
        }
        lines.push(Line::raw(""));
    }
    let rect = centered(area, box_w, area.height.saturating_sub(2).min(lines.len() as u16 + 2));
    hits.add(rect, Target::Dialog);
    frame.render_widget(Clear, rect);
    let visible = rect.height.saturating_sub(2);
    let max = (lines.len() as u16).saturating_sub(visible);
    help_max.set(max);
    *groups_at.borrow_mut() = starts;
    let scroll = scroll.min(max);
    let block = dialog_block("Keys")
        .title(Line::styled(format!(" TaskTrail {} ", tasktrail_core::version()), Style::default().fg(DIM)).right_aligned())
        .title_bottom(Line::styled(" ↑↓ PgUp PgDn scroll · Tab next section · Esc close ", Style::default().fg(DIM)).right_aligned());
    frame.render_widget(Paragraph::new(lines.clone()).block(block).scroll((scroll, 0)), rect);
    if max > 0 {
        let mut state = ScrollbarState::new(max as usize).position(scroll as usize);
        frame.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight).begin_symbol(None).end_symbol(None),
            rect.inner(Margin { horizontal: 0, vertical: 1 }),
            &mut state,
        );
    }
}

/// `text` broken into lines of at most `width` characters, at spaces.
fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        match out.last_mut() {
            Some(line) if tw::width(line) + 1 + tw::width(word) <= width => {
                line.push(' ');
                line.push_str(word);
            }
            _ => out.push(word.to_string()),
        }
    }
    out
}

/// A short placement badge for a destination board row.
fn placement_badge(p: &Placement) -> (String, Style) {
    let (text, color) = match &p.state {
        PlacementState::Merging => ("⋯".to_string(), Color::Yellow),
        PlacementState::Conflicts { count } => (format!("⇄{count}"), Color::Red),
        PlacementState::HookFailed { .. } => ("hook✗".into(), Color::Red),
        PlacementState::Blocked { .. } => ("⏸".into(), Color::Yellow),
        PlacementState::Merged { .. } => ("✓".into(), Color::Cyan),
        PlacementState::Pushed { .. } => ("⇡".into(), Color::Green),
        PlacementState::Found => ("≈".into(), Color::Green),
    };
    let newer = if p.newer_commits { "+" } else { "" };
    (format!(" {text}{newer}"), Style::default().fg(color))
}

fn status_style(status: &AgentStatus) -> Style {
    let color = match status {
        AgentStatus::Working => Color::Green,
        AgentStatus::WaitingForInput => Color::Yellow,
        AgentStatus::Failed | AgentStatus::Exited { .. } | AgentStatus::Interrupted => Color::Red,
        AgentStatus::Done => Color::Cyan,
        _ => DIM,
    };
    let s = Style::default().fg(color);
    if *status == AgentStatus::WaitingForInput {
        s.add_modifier(Modifier::BOLD)
    } else {
        s
    }
}

/// A model setting's picker: the search line, what the provider said, then its models.
fn draw_model_pick(frame: &mut Frame, app: &App, pick: &tasktrail_client::app::model_pick::ModelPick, area: Rect, hits: &mut Hits) {
    let rows = app.model_pick_rows(pick);
    let name = pick.provider.name();
    let status = match app.provider_info(pick.provider) {
        None => format!(" Asking {name} for its models…"),
        Some(i) if !i.installed() => format!(" ⚠ {name} is {}", i.problem.clone().unwrap_or_default()),
        Some(i) if i.models.is_empty() => format!(" {name} gave no model list: type a model's name (Ctrl+R asks again)"),
        Some(i) if pick.query.text().trim().is_empty() => format!(" {} models, as {name} lists them", i.models.len()),
        Some(_) => format!(" {} match", rows.iter().filter(|r| !r.typed).count()),
    };
    let width = area.width.saturating_sub(6).clamp(40, 110);
    let height = (rows.len() as u16 + 7 + pick.effort.is_some() as u16).clamp(9, area.height.saturating_sub(2));
    let rect = centered(area, width, height);
    hits.add(rect, Target::Dialog);
    frame.render_widget(Clear, rect);
    let block = dialog_block(&pick.label);
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    let effort_h = pick.effort.is_some() as u16;
    let [applies, effort_row, search, said, _, list, buttons] =
        Layout::vertical([Constraint::Length(1), Constraint::Length(effort_h), Constraint::Length(1), Constraint::Length(1), Constraint::Length(1), Constraint::Min(1), Constraint::Length(1)]).areas(inner);
    let scope = match (&pick.project, app.model()) {
        (Some(_), Some(m)) => m.meta.name.clone(),
        _ => "all projects".into(),
    };
    let now = match pick.was.as_str() {
        Some(m) if !m.is_empty() => m.to_string(),
        _ => "its own default".into(),
    };
    frame.render_widget(Paragraph::new(Line::styled(clip(&format!(" Applies to {scope} · Now: {now}"), applies.width as usize), Style::default().fg(ACCENT))), applies);
    save_cancel(frame, buttons, hits);
    if let Some(e) = &pick.effort {
        use tasktrail_client::keys::{Key, KeyCode};
        let label = " Effort ";
        let value = format!("‹ {} ›", if e.level.is_empty() { "default" } else { &e.level });
        let (x, w) = (effort_row.x + label.len() as u16, tw::width(&value) as u16);
        for (x, key) in [(x, KeyCode::Left), (x + w - 2, KeyCode::Right)] {
            hits.add(Rect { x, width: 2, ..effort_row }.intersection(effort_row), Target::Key(Key::plain(key)));
        }
        let model = rows.get(pick.cursor).and_then(|r| r.value.clone()).unwrap_or_default();
        let takes = app.effort_choices(pick.provider, &model);
        let takes = if takes.is_empty() { format!("{model} takes no effort") } else { format!("{} · ← → · from the next start, on Claude and Codex", takes.join(" ")) };
        frame.render_widget(
            Paragraph::new(Line::from(vec![Span::styled(label, Style::default().fg(DIM)), Span::styled(value, Style::default().bg(SELECTED_BG)), Span::styled(format!("  {takes}"), Style::default().fg(DIM))])),
            effort_row,
        );
    }

    let prompt = " Search ";
    let w = (search.width as usize).saturating_sub(prompt.len() + 2);
    let (shown, cursor_x) = pick.query.view(w);
    frame.render_widget(
        Paragraph::new(Line::from(vec![Span::styled(prompt, Style::default().fg(DIM)), Span::styled(format!("{shown} "), Style::default().bg(SELECTED_BG))])),
        search,
    );
    set_cursor(frame, search, (prompt.len() + cursor_x) as u16, 0);
    frame.render_widget(Paragraph::new(Line::styled(clip(&status, said.width as usize), Style::default().fg(DIM))), said);

    // The rows around the highlighted one.
    let room = list.height as usize;
    let first = pick.cursor.saturating_sub(room.saturating_sub(1));
    let name_w = rows.iter().map(|r| r.value.as_deref().map_or(9, tw::width)).max().unwrap_or(0).min(40);
    let lines: Vec<Line> = rows
        .iter()
        .enumerate()
        .skip(first)
        .take(room)
        .map(|(i, r)| {
            let on = i == pick.cursor;
            let shown = r.value.clone().unwrap_or_else(|| "(default)".into());
            let style = if on { Style::default().bg(SELECTED_BG).add_modifier(Modifier::BOLD) } else { Style::default() };
            let mark = if r.current { "✓ " } else { "  " };
            let note_w = (list.width as usize).saturating_sub(name_w + 6);
            Line::from(vec![
                Span::styled(if on { "▌" } else { " " }, Style::default().fg(ACCENT)),
                Span::styled(mark, Style::default().fg(Color::Green)),
                Span::styled(format!("{:<name_w$}", clip(&shown, name_w)), style),
                Span::styled(format!("  {}", clip(&r.note, note_w)), Style::default().fg(DIM)),
            ])
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), list);
}

fn draw_work(frame: &mut Frame, form: &WorkForm, area: Rect, hits: &mut Hits) {
    let rect = centered(area, area.width.saturating_sub(6).clamp(40, 100), area.height.saturating_sub(4).clamp(12, 30));
    hits.add(rect, Target::Dialog);
    frame.render_widget(Clear, rect);
    let title = if form.clone {
        format!("Clone {} onto Planning: the clone's branch", form.card)
    } else if form.plan {
        format!("Where {} works: its worktree comes before the plan", form.card)
    } else {
        format!("Where {} works", form.card)
    };
    let block = dialog_block(&title);
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    let [tabs, _, body, _, foot] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(inner);
    let tab = |t: WorkTab, label: &'static str| {
        if form.tab == t && form.on_tabs {
            Span::styled(format!("‹{label}›"), Style::default().fg(Color::Black).bg(ACCENT).add_modifier(Modifier::BOLD))
        } else if form.tab == t {
            Span::styled(format!(" {label} "), Style::default().fg(ACCENT).add_modifier(Modifier::BOLD | Modifier::UNDERLINED))
        } else {
            Span::styled(format!(" {label} "), Style::default().fg(DIM))
        }
    };
    let (new_tab, existing_tab) = (tab(WorkTab::New, "New branch + worktree"), tab(WorkTab::Existing, "Existing branch"));
    let share_tab = (!form.shares.is_empty()).then(|| tab(WorkTab::Share, "Share a card's worktree"));
    let mut spans_at = vec![(1, None), (new_tab.width() as u16, Some(Target::Tab(0))), (1, None), (existing_tab.width() as u16, Some(Target::Tab(1)))];
    let mut tab_line = vec![Span::raw(" "), new_tab, Span::raw(" "), existing_tab];
    if form.keep.is_some() {
        // Moving a card with an unused worktree (PLAN-36): keep it, or join another.
        let t = tab(WorkTab::Share, "Keep its worktree, or join another card's");
        spans_at = vec![(1, None), (t.width() as u16, Some(Target::Tab(0)))];
        tab_line = vec![Span::raw(" "), t];
    } else if let Some(t) = share_tab {
        spans_at.extend([(1, None), (t.width() as u16, Some(Target::Tab(2)))]);
        tab_line.extend([Span::raw(" "), t]);
    }
    hits.spans(tabs, spans_at);
    frame.render_widget(Paragraph::new(Line::from(tab_line)), tabs);
    // A list's pick stands out while the keys are in it, and stays readable when they aren't.
    let picked = |on: bool| if on { Style::default().bg(SELECTED_BG) } else { Style::default().add_modifier(Modifier::BOLD) };
    if form.tab == WorkTab::Share {
        // PLAN.md, 23.6: the card works on that card's branch, in its worktree.
        let [about, rows] = Layout::vertical([Constraint::Length(2), Constraint::Min(1)]).areas(body);
        frame.render_widget(
            Paragraph::new(vec![
                Line::raw(" Work in another card's worktree, on its branch: each card keeps its own commits,"),
                Line::raw(if form.keep.is_some() {
                    " and the agents take turns there (each waits for its turn in line). Joining removes its own unused worktree."
                } else {
                    " and the agents take turns there (each waits for its turn in line)."
                }),
            ])
            .fg(DIM),
            about,
        );
        let keep = form.keep.as_ref().map(|b| ListItem::new(Line::from(vec![Span::raw(" Keep its own worktree"), Span::styled(format!("  {b}"), Style::default().fg(DIM))])));
        let items: Vec<ListItem> = keep
            .into_iter()
            .chain(form.shares.iter().map(|o| {
                let mut spans = vec![Span::raw(format!(" Join {} {}", o.code, clip(&o.title, 40))), Span::styled(format!("  {}", o.branch), Style::default().fg(DIM))];
                if !o.with.is_empty() {
                    spans.push(Span::styled(format!("  also {}", o.with.join(", ")), Style::default().fg(Color::Yellow)));
                }
                ListItem::new(Line::from(spans))
            }))
            .collect();
        let l = List::new(items).highlight_style(picked(!form.on_tabs)).highlight_symbol("▌");
        let mut state = ListState::default().with_selected(Some(form.share));
        frame.render_stateful_widget(l, rows, &mut state);
        hits.rows(rows, state.offset(), form.share_rows(), Target::Row);
        if let Some(p) = &form.problem {
            frame.render_widget(Paragraph::new(Span::styled(format!(" {p}"), Style::default().fg(Color::Red))), foot);
        }
        return;
    }
    let Some(list) = &form.list else {
        frame.render_widget(Paragraph::new(" Reading the branches…").fg(DIM), body);
        return;
    };
    match form.tab {
        WorkTab::New => {
            let [head, rows, _, fields, _, summary] = Layout::vertical([
                Constraint::Length(1),
                Constraint::Min(3),
                Constraint::Length(1),
                Constraint::Length(3),
                Constraint::Length(1),
                Constraint::Length(2),
            ])
            .areas(body);
            // Each section's title, marked while the keys are in it.
            let on = |f: NewField| form.field == f && !form.on_tabs;
            let heading = |text: &str, on: bool| {
                let style = if on { Style::default().fg(ACCENT).add_modifier(Modifier::BOLD) } else { Style::default().add_modifier(Modifier::BOLD) };
                Span::styled(format!(" {} {text:<12}", if on { "▸" } else { " " }), style)
            };
            // A typed value, with the cursor while the keys are in it.
            let typed = |input: &tasktrail_client::text::TextInput, on: bool| {
                let mut chars: Vec<char> = input.text().chars().collect();
                if on {
                    chars.insert(input.cursor().min(chars.len()), '▏');
                }
                chars.into_iter().collect::<String>()
            };

            // Where the branch starts: every branch, the user's checkout tagged.
            let on_source = on(NewField::Source);
            let filter = form.source_filter.text();
            let filter_hint = match (filter.is_empty(), on_source) {
                (true, true) => "  type to filter".to_string(),
                (true, false) => String::new(),
                (false, _) => format!("  filter: {}", typed(&form.source_filter, on_source)),
            };
            frame.render_widget(
                Paragraph::new(Line::from(vec![heading("Start from", on_source), Span::styled(filter_hint, Style::default().fg(DIM))])),
                head,
            );
            hits.line(head, 0, Target::Field { index: 0, step: 0 });
            let matches = form.source_matches();
            let items: Vec<ListItem> = matches
                .iter()
                .map(|name| {
                    let mut spans = vec![Span::raw(format!(" {name}"))];
                    if let Some(tag) = form.source_tag(name) {
                        let color = if tag == "your checkout" { Color::Yellow } else { DIM };
                        spans.push(Span::styled(format!("  {tag}"), Style::default().fg(color)));
                    }
                    ListItem::new(Line::from(spans))
                })
                .collect();
            let len = items.len();
            if len == 0 {
                frame.render_widget(Paragraph::new("   no branch matches").fg(DIM), rows);
            } else {
                let l = List::new(items).highlight_style(picked(on_source)).highlight_symbol("  ▌");
                let mut state = ListState::default().with_selected(Some(form.source));
                frame.render_stateful_widget(l, rows, &mut state);
                hits.rows(rows, state.offset(), len, Target::Row);
            }

            // The environment: every choice in view, the picked one marked. Each is a click.
            let mut env_line = vec![heading("Environment", on(NewField::Env))];
            let mut env_hits = vec![(env_line[0].width() as u16, Some(Target::Field { index: 1, step: 0 }))];
            if list.environments.is_empty() {
                env_line.push(Span::styled("none: no env files in the main checkout (s → Env file per environment)", Style::default().fg(DIM)));
            }
            for (i, e) in list.environments.iter().enumerate() {
                let span = if i == form.env {
                    let style = Style::default().fg(ACCENT).add_modifier(Modifier::BOLD);
                    Span::styled(format!("‹ {e} ›"), if on(NewField::Env) { style.bg(SELECTED_BG) } else { style })
                } else {
                    Span::styled(format!("  {e}  "), Style::default().fg(DIM))
                };
                env_hits.push((span.width() as u16, i8::try_from(i).ok().and_then(|i| i.checked_add(tasktrail_client::mouse::CELL)).map(|step| Target::Field { index: 1, step })));
                env_line.push(span);
            }
            // The rest of the name.
            let field = |f: NewField, label: &str, value: String, hint: &'static str| {
                let value = Span::styled(format!(" {value} "), if on(f) { Style::default().bg(SELECTED_BG) } else { Style::default() });
                Line::from(vec![heading(label, on(f)), value, Span::styled(format!("  {hint}"), Style::default().fg(DIM))])
            };
            let feature = if form.clone {
                let value = if form.feature_typed { typed(&form.feature, on(NewField::Feature)) } else { form.feature_text() };
                field(NewField::Feature, "Feature", value, "the original's number: same task tag")
            } else {
                Line::styled(format!("   {:<12} {}   the task number", "Feature", form.feature.text()), Style::default().fg(DIM))
            };
            frame.render_widget(Paragraph::new(vec![Line::from(env_line), field(NewField::Prefix, "Prefix", typed(&form.prefix, on(NewField::Prefix)), ""), feature]), fields);
            hits.spans(Rect { height: 1.min(fields.height), ..fields }, env_hits);
            for i in 1..if form.clone { 3 } else { 2 } {
                hits.line(fields, i, Target::Field { index: i + 1, step: 0 });
            }

            // What Enter does, in one sentence.
            let source = form.chosen_source();
            let from = match source.as_deref() {
                Some(s) => match form.source_tag(s) {
                    Some(tag) => format!("{s} ({tag})"),
                    None => s.to_string(),
                },
                None => "(pick a branch above)".into(),
            };
            frame.render_widget(
                Paragraph::new(vec![
                    Line::from(vec![
                        Span::styled(" Creates ", Style::default().fg(DIM)),
                        Span::styled(form.branch_name(), Style::default().add_modifier(Modifier::BOLD)),
                        Span::styled(" from ", Style::default().fg(DIM)),
                        Span::styled(from, Style::default().add_modifier(Modifier::BOLD)),
                    ]),
                    Line::styled(
                        if form.clone {
                            " in a worktree of its own; the clone goes on Planning and c runs its Planner there."
                        } else if form.plan {
                            " in a worktree of its own; the card stays on Planning and its Planner plans from the code there."
                        } else {
                            " in a worktree of its own (your checkout is left as it is); c then starts the Worker there."
                        },
                        Style::default().fg(DIM),
                    ),
                ]),
                summary,
            );
        }
        WorkTab::Existing => {
            let [about, filter_line, rows] = Layout::vertical([Constraint::Length(1), Constraint::Length(1), Constraint::Min(1)]).areas(body);
            frame.render_widget(
                Paragraph::new(" Work on a branch that exists: it gets its own worktree, unless it's your checkout.").fg(DIM),
                about,
            );
            frame.render_widget(Paragraph::new(format!(" Filter: {}▏", form.filter.text())), filter_line);
            let items: Vec<ListItem> = form
                .existing_matches()
                .iter()
                .map(|b| {
                    let mut spans = vec![Span::raw(format!(" {}", b.name))];
                    if b.remote_only {
                        spans.push(Span::styled("  origin only", Style::default().fg(DIM)));
                    }
                    if b.in_primary {
                        spans.push(Span::styled("  your checkout", Style::default().fg(Color::Yellow)));
                    } else if b.worktree.is_some() {
                        spans.push(Span::styled("  has a worktree", Style::default().fg(DIM)));
                    }
                    if let Some(c) = &b.card {
                        spans.push(Span::styled(format!("  also {c}"), Style::default().fg(Color::Yellow)));
                    }
                    ListItem::new(Line::from(spans))
                })
                .collect();
            let l = List::new(items).highlight_style(picked(!form.on_tabs)).highlight_symbol("▌");
            let mut state = ListState::default().with_selected(Some(form.selected));
            let len = form.existing_matches().len();
            frame.render_stateful_widget(l, rows, &mut state);
            hits.rows(rows, state.offset(), len, Target::Row);
        }
        WorkTab::Share => {}
    }
    let foot_text = if form.confirm_primary {
        Span::styled(" That's your own checkout: the agent would work in your files. Enter to accept, Esc to cancel.", Style::default().fg(Color::Yellow))
    } else if let Some(p) = &form.problem {
        Span::styled(format!(" {p}"), Style::default().fg(Color::Red))
    } else {
        Span::raw("")
    };
    frame.render_widget(Paragraph::new(foot_text), foot);
}

// --- settings --------------------------------------------------------------------------

fn draw_settings(frame: &mut Frame, app: &App, area: Rect, hits: &mut Hits) {
    let [tabs_area, _, body, _, help_area] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(area);
    draw_settings_tabs(frame, app, tabs_area, hits);
    // The line under the tabs: search, from any of them.
    let search_line = Rect { y: tabs_area.y + 1, ..tabs_area }.intersection(area);
    let search = " / Search settings ";
    hits.add(Rect { width: tw::width(search) as u16, ..search_line }.intersection(search_line), Target::Key(tasktrail_client::keys::Key::plain(tasktrail_client::keys::KeyCode::Char('/'))));
    frame.render_widget(Paragraph::new(search).fg(ACCENT), search_line);
    // The other tabs say their scope here; the settings lists say it under the list.
    let here = || app.model().map_or("this project".to_string(), |m| m.meta.name.clone());
    let scope = match app.settings.tab {
        Tab::Groups | Tab::Links => Some("all projects".to_string()),
        Tab::Rules if app.settings.rules_here => Some(here()),
        Tab::Rules => Some("all projects".to_string()),
        Tab::Events => Some(here()),
        Tab::Project | Tab::Global => None,
    };
    if let Some(scope) = scope {
        let x = search_line.x + tw::width(search) as u16 + 2;
        let rest = Rect { x, width: search_line.right().saturating_sub(x), ..search_line };
        frame.render_widget(Paragraph::new(format!("Applies to {scope}")).fg(DIM), rest);
    }

    let loading = || Paragraph::new("  Loading…").fg(DIM);
    if app.settings.tab == Tab::Groups {
        let Some(_) = &app.config else { return frame.render_widget(loading(), body) };
        let rows = app.group_rows();
        if rows.is_empty() {
            let text = "  No linked groups. Press n to make one, then + to add this repo to it.
                          Groups are apps that call each other in local dev; each gets ports per task branch.";
            frame.render_widget(Paragraph::new(text).fg(DIM), body);
            return;
        }
        let items: Vec<ListItem> = rows
            .iter()
            .map(|r| match r {
                GroupRow::Group { name, summary } => ListItem::new(Line::from(vec![
                    Span::styled(format!(" {name}  "), Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)),
                    Span::styled(summary.clone(), Style::default().fg(DIM)),
                ])),
                GroupRow::Project { name, summary, mother, this_repo, .. } => {
                    let mut spans = vec![
                        Span::raw(format!("   {} {:<14}", if *mother { "★" } else { " " }, name)),
                        Span::styled(summary.clone(), Style::default().fg(DIM)),
                    ];
                    if *this_repo {
                        spans.push(Span::styled("  ◀ this repo", Style::default().fg(Color::Yellow)));
                    }
                    ListItem::new(Line::from(spans))
                }
            })
            .collect();
        let list = List::new(items).highlight_style(Style::default().bg(SELECTED_BG)).highlight_symbol("▌");
        let mut state = ListState::default().with_selected(Some(app.settings.row));
        frame.render_stateful_widget(list, body, &mut state);
        hits.rows(body, state.offset(), rows.len(), Target::Row);
        frame.render_widget(Paragraph::new(" ★ mother project: always points at every other project's port").fg(DIM), help_area);
        return;
    }

    if app.settings.tab == Tab::Links {
        return draw_links(frame, app, body, help_area, hits);
    }
    if app.settings.tab == Tab::Rules {
        return draw_rules(frame, app, body, help_area, hits);
    }
    if app.settings.tab == Tab::Events {
        return draw_board_events(frame, app, body, help_area, hits);
    }

    let tab = app.settings.tab;
    let Some(value) = app.settings_value(tab) else { return frame.render_widget(loading(), body) };
    let fields = app.settings_fields(tab);
    // The shared dependencies group shows its drive, store, check and disk use under the
    // list while one of its fields is selected (PLAN-31).
    let body = match (&app.deps_status, app.on_deps_field()) {
        (Some(status), true) => {
            let mut info: Vec<Line> = status.lines.iter().map(|l| Line::styled(format!("  {l}"), Style::default().fg(DIM))).collect();
            if let Some(r) = &status.refused {
                info.push(Line::styled(format!("  ⚠ {r}"), Style::default().fg(Color::Yellow)));
                if let Some(s) = &status.suggestion {
                    let drive = status.drive.as_deref().map(|d| format!(" · F: for every project on {d}")).unwrap_or_default();
                    info.push(Line::styled(format!("  f: use {s} for this project{drive}"), Style::default().fg(ACCENT)));
                }
            }
            let need = info.iter().map(|l| (l.width() as u16 / body.width.max(1)) + 1).sum::<u16>() + 1;
            let [list_area, _, info_area] = Layout::vertical([Constraint::Min(3), Constraint::Length(1), Constraint::Length(need.min(body.height / 2))]).areas(body);
            frame.render_widget(Paragraph::new(info).wrap(Wrap { trim: false }), info_area);
            list_area
        }
        _ => body,
    };
    // The selected field in full, under the list: what it applies to, what it does, and
    // the setting it is easy to mistake it for.
    let mut about: Vec<Line> = vec![];
    if let Some(f) = fields.get(app.settings.row) {
        let applies = match app.model() {
            Some(m) if tab == Tab::Project => format!("Applies to {}.", m.meta.name),
            _ => "Applies to all projects.".into(),
        };
        let inherited = app.settings_inherited(tab, f).map(|i| format!(" {i}")).unwrap_or_default();
        about.push(Line::styled(format!(" {applies}{inherited}"), Style::default().fg(ACCENT)));
        if !f.help.is_empty() {
            about.push(Line::styled(format!(" {}", f.help), Style::default().fg(DIM)));
        }
        if let Some(when) = cfg::takes_effect(f.path) {
            about.push(Line::styled(format!(" {when}"), Style::default().fg(DIM)));
        }
        if f.path == "/data_folder" {
            if let Some(folder) = &app.settings.restart_pending {
                about.push(Line::styled(format!(" Waiting for a restart: TaskTrail moves to {folder}. Close every window, or run `tasktrail daemon stop`."), Style::default().fg(Color::Yellow)));
            }
        }
        match app.setting_save(tab, f.path) {
            Some(SaveState::Failed { error, .. }) => {
                about.insert(0, Line::styled(format!(" Not saved: {error}. Enter tries again with what you typed."), Style::default().fg(Color::Red)));
            }
            Some(SaveState::Saving) => about.insert(0, Line::styled(" Saving…", Style::default().fg(Color::Yellow))),
            Some(SaveState::Saved) => about.insert(0, Line::styled(" Saved.", Style::default().fg(Color::Green))),
            None => {}
        }
        if let Some(related) = app.settings_related(f) {
            about.push(Line::styled(format!(" {related}"), Style::default().fg(DIM)));
        }
    }
    let whole = body.union(help_area);
    let body = if whole.width >= WIDE_SETTINGS {
        // Room for both: the details beside the list.
        let [list_area, _, about_area] = Layout::horizontal([Constraint::Min(60), Constraint::Length(2), Constraint::Length((whole.width / 3).clamp(36, 60))]).areas(whole);
        frame.render_widget(Paragraph::new(about).wrap(Wrap { trim: false }), about_area);
        list_area
    } else {
        // Words wrap early, so allow a line more than the characters need.
        let width = whole.width.max(1) as usize;
        let need: usize = about.iter().map(|l| l.width() / width + 1 + usize::from(l.width() > width)).sum();
        let need = (need as u16).min(whole.height / 2);
        let [list_area, _, about_area] = Layout::vertical([Constraint::Min(1), Constraint::Length(1), Constraint::Length(need)]).areas(whole);
        frame.render_widget(Paragraph::new(about).wrap(Wrap { trim: false }), about_area);
        list_area
    };

    // A narrow window clips long labels before it hides the values.
    let label_w = (fields.iter().map(|f| f.label.len()).max().unwrap_or(10) + 3).min((body.width as usize * 3 / 5).max(12));
    let value_w = (body.width as usize).saturating_sub(label_w + 2);
    let mut items: Vec<ListItem> = vec![];
    // The field on each line of the list; a heading has none.
    let mut at: Vec<Option<usize>> = vec![];
    let mut heading = "";
    for (i, f) in fields.iter().enumerate() {
        let category = cfg::category(f);
        if category != heading {
            heading = category;
            let all = if tab == Tab::Project { cfg::PROJECT_FIELDS } else { cfg::GLOBAL_FIELDS };
            let hidden = if app.settings.advanced { 0 } else { all.iter().filter(|f| f.advanced && cfg::category(f) == category).count() };
            let more = if hidden == 0 { String::new() } else { format!(" · {hidden} more with a") };
            items.push(ListItem::new(Line::from(vec![
                Span::styled(format!(" {heading}"), Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)),
                Span::styled(more, Style::default().fg(DIM)),
            ])));
            at.push(None);
        }
        let shown = cfg::show(&value, f);
        let unset = value.pointer(f.path).is_none_or(cfg::is_unset);
        let style = if unset { Style::default().fg(DIM) } else { Style::default() };
        let (mark, color) = match app.setting_save(tab, f.path) {
            Some(SaveState::Saving) => ("  Saving…", Color::Yellow),
            Some(SaveState::Saved) => ("  ✓ Saved", Color::Green),
            Some(SaveState::Failed { .. }) => ("  ✗ Not saved", Color::Red),
            None => ("", Color::Reset),
        };
        items.push(ListItem::new(Line::from(vec![
            Span::raw(format!(" {:<label_w$}", clip(f.label, label_w - 1))),
            Span::styled(clip(&shown, value_w.saturating_sub(tw::width(mark))), style),
            Span::styled(mark, Style::default().fg(color)),
        ])));
        at.push(Some(i));
    }
    let list = List::new(items)
        .highlight_style(Style::default().bg(SELECTED_BG).add_modifier(Modifier::BOLD))
        .highlight_symbol("▌");
    let selected = at.iter().position(|i| *i == Some(app.settings.row));
    let mut state = ListState::default().with_selected(selected);
    frame.render_stateful_widget(list, body, &mut state);
    for (y, i) in at.iter().skip(state.offset()).take(body.height as usize).enumerate() {
        if let Some(i) = *i {
            hits.add(Rect { y: body.y + y as u16, height: 1, ..body }, Target::Row(i));
        }
    }
}

/// From this width the selected setting's details sit beside the list.
const WIDE_SETTINGS: u16 = 118;

/// `Save` and `Cancel` for the mouse, on the last line of an editor.
fn save_cancel(frame: &mut Frame, line: Rect, hits: &mut Hits) {
    use tasktrail_client::keys::{Key, KeyCode};
    let button = Style::default().fg(Color::Black).bg(ACCENT);
    let (save, cancel) = (" Save ", " Cancel ");
    let mut x = line.x + 1;
    for (text, key) in [(save, KeyCode::Enter), (cancel, KeyCode::Esc)] {
        let w = text.len() as u16;
        hits.add(Rect { x, width: w, ..line }.intersection(line), Target::Key(Key::plain(key)));
        x += w + 2;
    }
    frame.render_widget(Paragraph::new(Line::from(vec![Span::raw(" "), Span::styled(save, button), Span::raw("  "), Span::styled(cancel, Style::default().bg(SELECTED_BG))])), line);
}

/// The settings tabs; where they don't all fit, the current one between `‹` and `›`.
fn draw_settings_tabs(frame: &mut Frame, app: &App, area: Rect, hits: &mut Hits) {
    let shown: Vec<Tab> = Tab::ALL.into_iter().filter(|t| !matches!(t, Tab::Project | Tab::Events) || app.model().is_some()).collect();
    // The project's own tab says which project.
    let name = |tab: Tab| match app.model() {
        Some(m) if tab == Tab::Project => format!("{}: {}", tab.label(), m.meta.name),
        _ => tab.label().to_string(),
    };
    let on = Style::default().fg(Color::Black).bg(ACCENT).add_modifier(Modifier::BOLD);
    let full: usize = shown.iter().map(|t| tw::width(t.label()) + 3).sum::<usize>() + 1;
    let mut pieces: Vec<(String, Style, Option<Target>)> = vec![(" ".into(), Style::default(), None)];
    if full <= area.width as usize {
        for (i, tab) in shown.iter().enumerate() {
            let style = if *tab == app.settings.tab { on } else { Style::default().fg(DIM) };
            pieces.push((format!(" {} ", tab.label()), style, Some(Target::Tab(i))));
            pieces.push((" ".into(), Style::default(), None));
        }
    } else {
        let now = shown.iter().position(|t| *t == app.settings.tab).unwrap_or(0);
        let count = shown.len();
        pieces.push((" ‹ ".into(), Style::default().fg(ACCENT), Some(Target::Tab((now + count - 1) % count))));
        let room = (area.width as usize).saturating_sub(18).max(8);
        pieces.push((format!(" {} ", clip(&name(app.settings.tab), room)), on, None));
        pieces.push((" › ".into(), Style::default().fg(ACCENT), Some(Target::Tab((now + 1) % count))));
        pieces.push((format!(" [{}/{count}]", now + 1), Style::default().fg(DIM), None));
    }
    let mut x = area.x;
    let mut spans = vec![];
    for (text, style, target) in pieces {
        let w = tw::width(&text) as u16;
        if let Some(t) = target {
            hits.add(Rect { x, width: w, ..area }.intersection(area), t);
        }
        x = x.saturating_add(w);
        spans.push(Span::styled(text, style));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// The editor of one setting: what it is and applies to, the value now, and the new one.
fn draw_setting_edit(frame: &mut Frame, app: &App, edit: &SettingEdit, area: Rect, hits: &mut Hits) {
    let width = area.width.saturating_sub(8).clamp(30, 90);
    let scope = match (&edit.project, app.model()) {
        (Some(id), Some(m)) if m.meta.id == *id => m.meta.name.clone(),
        (Some(_), _) => "another project".into(),
        (None, _) => "all projects".into(),
    };
    let now = app.settings_value(edit.tab).map_or_else(|| "—".into(), |v| cfg::show(&v, &edit.def));
    let dim = Style::default().fg(DIM);
    let mut above = vec![Line::styled(format!(" Applies to {scope}."), Style::default().fg(ACCENT)), Line::styled(format!(" Now: {now}"), dim), Line::raw("")];
    let mut below: Vec<Line> = vec![];
    if let Some(e) = &edit.error {
        below.push(Line::styled(format!(" Not saved: {e}"), Style::default().fg(Color::Red)));
    }
    if edit.confirm {
        below.push(Line::styled(" TaskTrail's data is copied there when it restarts; the old folder stays. Enter again to save.", Style::default().fg(Color::Yellow)));
    } else if let Some(when) = cfg::takes_effect(edit.def.path) {
        below.push(Line::styled(format!(" {when}"), dim));
    }
    if let Some((provider, model)) = app.effort_model(edit.def.path) {
        let model = if model.is_empty() { "its default model" } else { &model };
        below.push(Line::styled(format!(" These are the levels of {model} on {}.", provider.name()), dim));
    }
    if !edit.def.help.is_empty() {
        below.push(Line::styled(format!(" {}", edit.def.help), dim));
    }
    let choices = match &edit.editor {
        Editor::Text(_) => 1,
        Editor::Choice { options, .. } => options.len() as u16,
    };
    let inner_w = (width as usize).saturating_sub(2).max(1);
    let below_h = below.iter().map(|l| (l.width() / inner_w + 1 + usize::from(l.width() > inner_w)) as u16).sum::<u16>();
    let above_h = above.len() as u16;
    let rect = centered(area, width, above_h + choices + below_h + 5);
    hits.add(rect, Target::Dialog);
    frame.render_widget(Clear, rect);
    let block = dialog_block(edit.def.label);
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    let [above_area, value_area, _, below_area, buttons] = Layout::vertical([Constraint::Length(above_h), Constraint::Length(choices), Constraint::Length(1), Constraint::Min(0), Constraint::Length(1)]).areas(inner);
    save_cancel(frame, buttons, hits);
    frame.render_widget(Paragraph::new(std::mem::take(&mut above)), above_area);
    match &edit.editor {
        Editor::Text(input) => {
            let (shown, cursor_x) = input.view(value_area.width.saturating_sub(2) as usize);
            frame.render_widget(Paragraph::new(format!(" {shown}")).bg(SELECTED_BG), value_area);
            set_cursor(frame, value_area, 1 + cursor_x as u16, 0);
        }
        Editor::Choice { options, cursor } => {
            let items: Vec<ListItem> = options.iter().map(|o| ListItem::new(format!(" {}", option_label(o)))).collect();
            let list = List::new(items).highlight_style(Style::default().bg(SELECTED_BG).add_modifier(Modifier::BOLD)).highlight_symbol("▌");
            let mut state = ListState::default().with_selected(Some(*cursor));
            frame.render_stateful_widget(list, value_area, &mut state);
            hits.rows(value_area, state.offset(), options.len(), Target::Row);
        }
    }
    frame.render_widget(Paragraph::new(below).wrap(Wrap { trim: false }), below_area);
}

/// `/` on the settings screen: what was typed, and the settings it finds.
fn draw_settings_search(frame: &mut Frame, app: &App, input: &tasktrail_client::text::TextInput, index: usize, area: Rect, hits: &mut Hits) {
    let rect = centered(area, area.width.saturating_sub(4).clamp(30, 96), area.height.saturating_sub(2).clamp(8, 24));
    hits.add(rect, Target::Dialog);
    frame.render_widget(Clear, rect);
    let block = dialog_block("Search settings");
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    let [line, _, list_area] = Layout::vertical([Constraint::Length(1), Constraint::Length(1), Constraint::Min(1)]).areas(inner);
    let (typed, cursor_x) = input.view(line.width.saturating_sub(3) as usize);
    frame.render_widget(Paragraph::new(format!(" > {typed}")).bg(SELECTED_BG), line);
    set_cursor(frame, line, 3 + cursor_x as u16, 0);

    let results = app.settings_search(&input.text());
    if results.is_empty() {
        let text = format!(" Nothing matches \"{}\". Change the words, or press Esc to go back.", input.text().trim());
        return frame.render_widget(Paragraph::new(text).fg(DIM).wrap(Wrap { trim: false }), list_area);
    }
    let width = list_area.width.saturating_sub(1) as usize;
    let label_w = (width * 3 / 5).clamp(12, 42);
    let items: Vec<ListItem> = results
        .iter()
        .map(|r| {
            let more = if r.advanced { " · advanced" } else { "" };
            ListItem::new(Line::from(vec![
                Span::raw(format!(" {}", tw::pad(&clip(r.label, label_w - 1), label_w))),
                Span::styled(clip(&format!("{}{more}", r.place), width.saturating_sub(label_w + 1)), Style::default().fg(DIM)),
            ]))
        })
        .collect();
    let list = List::new(items).highlight_style(Style::default().bg(SELECTED_BG).add_modifier(Modifier::BOLD)).highlight_symbol("▌");
    let mut state = ListState::default().with_selected(Some(index));
    frame.render_stateful_widget(list, list_area, &mut state);
    hits.rows(list_area, state.offset(), results.len(), Target::Row);
}

/// The agents as chips, TaskTrail's three │ the user's │ + add, on a line that starts at
/// `x`; returns the spans, and where the next one goes.
fn agent_chips(roles: &[tasktrail_proto::RulesRole], chosen: tasktrail_proto::RulesRole, line: Rect, hits: &mut Hits) -> (Vec<Span<'static>>, u16) {
    use tasktrail_client::keys::{Key, KeyCode};
    let on = Style::default().fg(Color::Black).bg(ACCENT).add_modifier(Modifier::BOLD);
    let off = Style::default().fg(Color::Gray).bg(Color::Indexed(236));
    let mut pieces: Vec<(String, Style, Option<Target>)> = vec![(" ".into(), Style::default(), None)];
    for (i, role) in roles.iter().enumerate() {
        if i == 3 {
            pieces.push(("│ ".into(), Style::default().fg(DIM), None));
        }
        pieces.push((format!(" {} ", role.name()), if *role == chosen { on } else { off }, Some(Target::Agent(i))));
        pieces.push((" ".into(), Style::default(), None));
    }
    pieces.push((" + agent ".into(), Style::default().fg(ACCENT), Some(Target::Key(Key::plain(KeyCode::Char('a'))))));
    let mut x = line.x;
    let mut spans = vec![];
    for (text, style, target) in pieces {
        let w = tw::width(&text) as u16;
        if let Some(t) = target {
            hits.add(Rect { x, y: line.y, width: w.min(line.right().saturating_sub(x)), height: 1 }, t);
        }
        x = x.saturating_add(w);
        spans.push(Span::styled(text, style));
    }
    (spans, x)
}

/// The Agent links tab (PLAN.md 41.1): the chosen agent on the left, the others on the
/// right, and an arrow each way that a click switches.
fn draw_links(frame: &mut Frame, app: &App, body: Rect, help_area: Rect, hits: &mut Hits) {
    use tasktrail_client::app::links_screen::LinkRow;
    if app.config.is_none() || app.rules.is_none() {
        return frame.render_widget(Paragraph::new("  Loading…").fg(DIM), body);
    }
    let [head, _, graph, _, limit, summary] =
        Layout::vertical([Constraint::Length(1), Constraint::Length(1), Constraint::Min(3), Constraint::Length(1), Constraint::Length(1), Constraint::Length(2)]).areas(body);
    let me = app.link_agent();
    let (chips, _) = agent_chips(&app.link_agents(), me, head, hits);
    frame.render_widget(Paragraph::new(Line::from(chips)), head);

    const ARROW: usize = 28;
    let rows = app.link_rows();
    let peers = rows.len() / 2;
    let boxed = |name: &str, w: usize| {
        let name = clip(name, w - 4);
        let pad = w - 2 - tw::width(&name);
        [format!("┌{}┐", "─".repeat(w - 2)), format!("│{}{name}{}│", " ".repeat(pad / 2), " ".repeat(pad - pad / 2)), format!("└{}┘", "─".repeat(w - 2))]
    };
    let left_w = (tw::width(me.name()) + 6).clamp(14, 24);
    let right_w = app.link_agents().iter().map(|r| tw::width(r.name()) + 4).max().unwrap_or(12).clamp(12, 28);
    // A line between the agents where there is room.
    let each = if graph.height as usize >= peers * 4 { 4 } else { 3 };
    let fit = (graph.height as usize / each).max(1);
    let chosen = (app.settings.row / 2).min(peers.saturating_sub(1));
    let first = (chosen + 1).saturating_sub(fit);
    let shown = fit.min(peers - first);
    let left = Rect { x: graph.x + 2, width: left_w as u16, y: graph.y + (shown * each).saturating_sub(4) as u16 / 2, height: 3 }.intersection(graph);
    let mine = boxed(me.name(), left_w).map(|l| Line::styled(l, Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)));
    frame.render_widget(Paragraph::new(mine.to_vec()), left);
    let x = graph.x + 2 + left_w as u16 + 2;
    for peer in first..first + shown {
        let y = graph.y + ((peer - first) * each) as u16;
        let LinkRow::Arrow { to, .. } = rows[peer * 2] else { continue };
        let named = boxed(to.name(), right_w);
        for (line, name) in named.into_iter().enumerate() {
            let at = Rect { x, y: y + line as u16, width: (ARROW + 3 + right_w) as u16, height: 1 }.intersection(graph);
            // Out on the box's first line, in on its last.
            let index = peer * 2 + line / 2;
            let mut spans = vec![];
            match rows.get(index) {
                Some(LinkRow::Arrow { on, .. }) if line != 1 => {
                    let (dash, word) = if *on { ("━", " may ask ") } else { ("┄", " off ") };
                    let fill = ARROW - 1 - tw::width(word);
                    let shaft = format!("{}{word}{}", dash.repeat(fill / 2), dash.repeat(fill - fill / 2));
                    let text = if line == 0 { format!("{shaft}▶") } else { format!("◀{shaft}") };
                    let mut style = if *on { Style::default().fg(Color::Green).add_modifier(Modifier::BOLD) } else { Style::default().fg(DIM) };
                    let selected = index == app.settings.row;
                    if selected {
                        style = style.bg(SELECTED_BG);
                    }
                    spans.push(Span::styled(if selected { "▌" } else { " " }, Style::default().fg(ACCENT)));
                    spans.push(Span::styled(text, style));
                    hits.add(Rect { width: (ARROW + 1) as u16, ..at }.intersection(at), Target::Field { index, step: 0 });
                }
                _ => spans.push(Span::raw(" ".repeat(ARROW + 1))),
            }
            spans.push(Span::raw("  "));
            spans.push(Span::raw(name));
            frame.render_widget(Paragraph::new(Line::from(spans)), at);
        }
    }
    if shown < peers {
        let more = format!("{}–{} of {peers} agents, ↑↓ shows the rest", first + 1, first + shown);
        let at = Rect { x: graph.x, y: graph.bottom(), width: graph.width, height: 1 };
        frame.render_widget(Paragraph::new(format!("  {more}")).fg(DIM), at);
    }

    let last = rows.len().saturating_sub(1);
    if let Some(LinkRow::PerSession(n)) = rows.last() {
        let label = "  Questions per session  ";
        let value = if *n == 0 { "‹ no limit ›".to_string() } else { format!("‹ {n} ›") };
        let style = if app.settings.row == last { Style::default().bg(SELECTED_BG).add_modifier(Modifier::BOLD) } else { Style::default() };
        frame.render_widget(Paragraph::new(Line::from(vec![Span::raw(label), Span::styled(value.clone(), style)])), limit);
        let x = limit.x + tw::width(label) as u16;
        hits.add(Rect { width: 2, x, ..limit }, Target::Field { index: last, step: -1 });
        hits.add(Rect { width: 2, x: x + tw::width(&value) as u16 - 2, ..limit }, Target::Field { index: last, step: 1 });
    }
    frame.render_widget(Paragraph::new(format!("  {}", app.links_summary())).wrap(Wrap { trim: false }).fg(DIM), summary);
    frame.render_widget(Paragraph::new(clip(&format!(" {}", app.links_help()), help_area.width as usize)).fg(DIM), help_area);
}

/// The Agent rules tab (PLAN.md 25): the agents and the scope as chips, then the shown
/// agent's board, job, permissions (checkboxes and ‹ › choices), card moves and advanced
/// rules, with a line about the selected row.
fn draw_rules(frame: &mut Frame, app: &App, body: Rect, help_area: Rect, hits: &mut Hits) {
    use tasktrail_client::app::rules_screen::RulesRow;
    use tasktrail_client::keys::{Key, KeyCode};
    use tasktrail_core::access::Act;
    /// How wide a checkbox of the access table is, with its title over it.
    const CELL_W: usize = 9;
    /// The room for a file's `‹ read and write ›`, before its checkboxes.
    const LEVEL_W: usize = 21;
    let Some(view) = &app.rules else { return frame.render_widget(Paragraph::new("  Loading…").fg(DIM), body) };
    let [head, summary, list_area] = Layout::vertical([Constraint::Length(1), Constraint::Length(1), Constraint::Min(1)]).areas(body);
    let here = app.rules_here();

    let on = Style::default().fg(Color::Black).bg(ACCENT).add_modifier(Modifier::BOLD);
    let off = Style::default().fg(Color::Gray).bg(Color::Indexed(236));
    let (mut spans, mut x) = agent_chips(&app.rules_roles(), app.settings.rules_role, head, hits);
    spans.push(Span::raw("    "));
    x += 4;
    for (name, active) in [("All projects", !here), ("This project", here)] {
        let text = format!(" {name} ");
        let w = tw::width(&text) as u16;
        hits.add(Rect { x, y: head.y, width: w.min(head.right().saturating_sub(x)), height: 1 }, Target::Key(Key::plain(KeyCode::Char('g'))));
        x = x.saturating_add(w + 1);
        spans.push(Span::styled(text, if active { on } else { off }));
        spans.push(Span::raw(" "));
    }
    // The ● legend, when this project's own settings show (29.6).
    if here {
        spans.push(Span::styled("  ● set for this project only · u: back to all projects", Style::default().fg(DIM)));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), head);
    // The permissions in one sentence, as the rows below set them.
    frame.render_widget(Paragraph::new(format!(" {}", clip(&app.rules_summary(), summary.width.saturating_sub(1) as usize))).fg(DIM), summary);

    let rows = app.rules_rows();
    let columns = app.rules_columns();
    // "● " marks a row this project sets itself; the label column after it.
    let label_w = 28;
    let value_w = (list_area.width as usize).saturating_sub(label_w + 8);
    let mark = |own: bool| -> Span<'static> {
        if here && own {
            Span::styled("● ", Style::default().fg(ACCENT))
        } else {
            Span::raw("  ")
        }
    };
    let label = |text: &str| Span::raw(format!("{:<label_w$}", text));
    let choice = |text: String| Span::styled(format!("‹ {} ›", clip(&text, value_w)), Style::default().fg(Color::White).add_modifier(Modifier::BOLD));
    let check = |on: bool| {
        if on {
            Span::styled("[x] ", Style::default().fg(Color::Green).add_modifier(Modifier::BOLD))
        } else {
            Span::styled("[ ] ", Style::default().fg(DIM))
        }
    };
    let items: Vec<ListItem> = rows
        .iter()
        .map(|r| {
            let line = match r {
                RulesRow::Access { mode, own } => Line::from(vec![mark(*own), label("It may do"), choice(mode.label().into())]),
                RulesRow::FilesHead => {
                    let titles: String = Act::ALL.iter().map(|a| format!("{:<CELL_W$}", a.key())).collect();
                    Line::from(vec![mark(false), label(""), Span::raw(" ".repeat(LEVEL_W)), Span::styled(titles, Style::default().fg(DIM))])
                }
                RulesRow::File { file, boxes, .. } => {
                    let level = choice(clip(&file.label(), LEVEL_W - 5));
                    let room = LEVEL_W.saturating_sub(tw::width(&level.content));
                    let mut spans = vec![mark(false), label(&clip(&file.path, label_w - 1)), level];
                    if *boxes {
                        spans.push(Span::raw(" ".repeat(room)));
                        for act in Act::ALL {
                            spans.push(check(file.may(act)));
                            spans.push(Span::raw(" ".repeat(CELL_W - 4)));
                        }
                    }
                    Line::from(spans)
                }
                RulesRow::Listed { kind, text, .. } => Line::from(vec![mark(false), label(&clip(text, label_w - 1)), Span::styled(kind.says(), Style::default().fg(DIM))]),
                RulesRow::AddListed(kind) => Line::from(vec![mark(false), Span::styled(kind.add_label(), Style::default().fg(ACCENT))]),
                RulesRow::Heading(text) => Line::from(Span::styled(format!(" {}", text.to_uppercase()), Style::default().fg(ACCENT).add_modifier(Modifier::BOLD))),
                RulesRow::Board(name) => Line::from(vec![
                    mark(false),
                    label("Works on"),
                    Span::raw(name.clone()),
                ]),
                RulesRow::Type { column, own } => Line::from(vec![mark(*own), label("Type"), choice(type_text(*column).into())]),
                RulesRow::Column { column, own } => {
                    let taken = columns.iter().any(|c| c.eq_ignore_ascii_case(column));
                    let text = if taken { format!("your column {column} (taken over)") } else { format!("a new column: {column}") };
                    Line::from(vec![mark(*own), label("Its column"), choice(text)])
                }
                RulesRow::Place { after, own } => {
                    Line::from(vec![mark(*own), label("Runs"), choice(place_text(after).into())])
                }
                RulesRow::OwnFile { path, yours } => {
                    let shown = if *yours { format!("yours: {path}") } else { format!("none yet: i writes {path}") };
                    Line::from(vec![
                        mark(*yours),
                        label("Instructions file"),
                        Span::styled(clip(&shown, value_w + 4), if *yours { Style::default() } else { Style::default().fg(DIM) }),
                    ])
                }
                RulesRow::Job(job) => {
                    let empty = job.trim().is_empty();
                    let shown = if empty { "— none: TaskTrail's own instructions only".to_string() } else { job.replace('\n', " ") };
                    Line::from(vec![
                        mark(!empty),
                        label("Extra instructions"),
                        Span::styled(clip(&shown, value_w + 4), if empty { Style::default().fg(DIM) } else { Style::default() }),
                    ])
                }
                RulesRow::Perm { perm, value, on: Some(on), own } => Line::from(vec![mark(*own), check(*on), Span::raw(perm.label().to_string()), Span::raw(value.clone())]),
                RulesRow::Perm { perm, value, on: None, own } => Line::from(vec![mark(*own), label(perm.label()), choice(value.clone())]),
                RulesRow::Cards { open, own, .. } => {
                    let more = if *open { "" } else { "  Enter: each on its own" };
                    Line::from(vec![mark(*own), label("What it does to cards"), choice(cards_text(r)), Span::styled(more, Style::default().fg(DIM))])
                }
                RulesRow::CardGroup { group, own, .. } => Line::from(vec![mark(*own), label(&format!("  {}", group.label())), choice(cards_text(r))]),
                RulesRow::CardScope { own, .. } => Line::from(vec![mark(*own), label("  \"yes\" counts for"), choice(cards_text(r))]),
                RulesRow::Move { label: text, on, own, .. } => Line::from(vec![mark(*own), check(*on), Span::raw(text.clone())]),
                RulesRow::Rule { rule, .. } => {
                    let what = tasktrail_client::app::rules_screen::rule_sentence(rule);
                    Line::from(vec![
                        mark(false),
                        label(&clip(&rule.label(), label_w - 1)),
                        Span::styled(clip(&format!("· {what}"), value_w + 4), Style::default().fg(DIM)),
                    ])
                }
                RulesRow::AddRule => Line::from(vec![mark(false), Span::styled("+ add a custom rule", Style::default().fg(ACCENT))]),
            };
            ListItem::new(line)
        })
        .collect();
    let list = List::new(items).highlight_style(Style::default().bg(SELECTED_BG)).highlight_symbol("▌");
    let mut state = ListState::default().with_selected(Some(app.settings.row));
    frame.render_stateful_widget(list, list_area, &mut state);
    hits.rows(list_area, state.offset(), rows.len(), Target::Row);
    // The checkboxes and the ‹ › arrows: after the highlight mark and the "● " column.
    let left = list_area.x + 3;
    for (y, i) in (state.offset()..rows.len()).take(list_area.height as usize).enumerate() {
        let y = list_area.y + y as u16;
        let at = |x: u16, width: u16| Rect { x, y, width, height: 1 };
        if let RulesRow::File { boxes: true, .. } = &rows[i] {
            for n in 0..Act::ALL.len() {
                let x = left + (label_w + LEVEL_W + n * CELL_W) as u16;
                if x + 3 <= list_area.right() {
                    hits.add(at(x, 3), Target::Field { index: i, step: tasktrail_client::mouse::CELL + n as i8 });
                }
            }
        }
        match &rows[i] {
            r if r.check().is_some() => hits.add(at(left, 3), Target::Field { index: i, step: 0 }),
            r if r.steps() => {
                let value = match r {
                    RulesRow::Column { column, .. } => {
                        let taken = columns.iter().any(|c| c.eq_ignore_ascii_case(column));
                        if taken { format!("your column {column} (taken over)") } else { format!("a new column: {column}") }
                    }
                    RulesRow::Type { column, .. } => type_text(*column).to_string(),
                    RulesRow::Place { after, .. } => place_text(after).to_string(),
                    RulesRow::Perm { value, .. } => value.clone(),
                    RulesRow::Access { mode, .. } => mode.label().to_string(),
                    RulesRow::File { file, .. } => clip(&file.label(), LEVEL_W - 5),
                    RulesRow::Cards { .. } | RulesRow::CardGroup { .. } | RulesRow::CardScope { .. } => cards_text(r),
                    _ => String::new(),
                };
                let x = left + label_w as u16;
                let width = tw::width(&clip(&value, value_w)) as u16 + 4;
                hits.add(at(x, 1), Target::Field { index: i, step: -1 });
                hits.add(at(x + width - 1, 1), Target::Field { index: i, step: 1 });
            }
            _ => {}
        }
    }

    let path = if here { view.project_path.clone().unwrap_or_default() } else { view.global_path.clone() };
    let (text, style) = if let Some(e) = &view.error {
        (format!(" The rules file doesn't read, so agents don't start: {e}"), Style::default().fg(Color::Red))
    } else if let Some(p) = view.problems.first() {
        (format!(" Agents don't start until this is fixed: {p}"), Style::default().fg(Color::Red))
    } else {
        match rows.get(app.settings.row) {
            Some(RulesRow::Rule { rule, .. }) if !rule.message.trim().is_empty() => (format!(" Tells the agent: {}", rule.message.trim()), Style::default().fg(DIM)),
            Some(RulesRow::Rule { rule, .. }) => (format!(" {}", rule.kind.about()), Style::default().fg(DIM)),
            Some(r) => {
                let text = format!(" {}", r.help());
                // The file, where there is room for it.
                let with_path = format!("{text} · {path}");
                (if tw::width(&with_path) <= help_area.width as usize { with_path } else { text }, Style::default().fg(DIM))
            }
            None => (String::new(), Style::default()),
        }
    };
    frame.render_widget(Paragraph::new(clip(&text, help_area.width as usize)).style(style), help_area);
}

/// The Board events tab (PLAN.md 26): one line per event, then "+ add".
fn draw_board_events(frame: &mut Frame, app: &App, body: Rect, help_area: Rect, hits: &mut Hits) {
    use tasktrail_client::app::board_events::EventRow;
    let rows = app.event_rows();
    let [intro, _, list_area] = Layout::vertical([Constraint::Length(1), Constraint::Length(1), Constraint::Min(1)]).areas(body);
    frame.render_widget(
        Paragraph::new(" When a card moves from one board to another, TaskTrail can remove its worktree, or its branch too.").fg(DIM),
        intro,
    );
    let items: Vec<ListItem> = rows
        .iter()
        .map(|r| match r {
            EventRow::Event { event, .. } => {
                let (box_, style) = if event.off { ("[ ] ", Style::default().fg(DIM)) } else { ("[x] ", Style::default().fg(Color::Green).add_modifier(Modifier::BOLD)) };
                let text = Style::default().fg(if event.off { DIM } else { Color::White });
                ListItem::new(Line::from(vec![
                    Span::raw(" "),
                    Span::styled(box_, style),
                    Span::styled(format!("{} → {}", app.board_label(&event.from), app.board_label(&event.to)), text.add_modifier(Modifier::BOLD)),
                    Span::styled("   ", text),
                    Span::styled(clip(&app.event_line(event).split_once(": ").map(|(_, w)| w.to_string()).unwrap_or_default(), 60), text),
                ]))
            }
            EventRow::Add => ListItem::new(Line::from(vec![Span::raw(" "), Span::styled("+ add an event", Style::default().fg(ACCENT))])),
        })
        .collect();
    let list = List::new(items).highlight_style(Style::default().bg(SELECTED_BG)).highlight_symbol("▌");
    let mut state = ListState::default().with_selected(Some(app.settings.row));
    frame.render_stateful_widget(list, list_area, &mut state);
    hits.rows(list_area, state.offset(), rows.len(), Target::Row);
    // The checkboxes: a click switches the event on or off.
    for (y, i) in (state.offset()..rows.len()).take(list_area.height as usize).enumerate() {
        if matches!(rows[i], EventRow::Event { .. }) {
            hits.add(Rect { x: list_area.x + 2, y: list_area.y + y as u16, width: 3, height: 1 }, Target::Field { index: i, step: 0 });
        }
    }
    let help = match rows.get(app.settings.row) {
        Some(EventRow::Event { event, .. }) if event.off => " Switched off: kept, but does nothing. Space switches it on.".to_string(),
        Some(EventRow::Event { .. }) => " Runs in TaskTrail when a card moves that way; the card's timeline says what it did.".to_string(),
        _ => " Never removed: uncommitted changes, worktrees TaskTrail didn't make or other cards use, anything on origin.".to_string(),
    };
    frame.render_widget(Paragraph::new(clip(&help, help_area.width as usize)).fg(DIM), help_area);
}

/// A yes/no question, with its keys as buttons.
/// The delete dialog (PLAN-32 32.3.2): three boxes, a warning under a row that would lose
/// work, greyed rows with the reason, and the button that names what goes.
fn draw_delete(frame: &mut Frame, d: &tasktrail_client::app::delete_dialog::DeleteDialog, area: Rect, hits: &mut Hits) {
    use tasktrail_client::app::delete_dialog::Part;
    use tasktrail_client::keys::{Key, KeyCode};
    let warn = Style::default().fg(Color::Yellow);
    let mut lines = vec![Line::raw(format!(" Delete {} \"{}\"?", d.card, clip(&d.title, 60))), Line::raw("")];
    let mut row_lines = Vec::new();
    for (i, p) in d.rows().into_iter().enumerate() {
        row_lines.push(lines.len());
        let selected = d.selected == i;
        let greyed = d.greyed(p);
        let mark = if greyed.is_some() { "[-]" } else if d.is_ticked(p) { "[x]" } else { "[ ]" };
        let what = if greyed.is_some() || d.checked(p) { d.what(p) } else { format!("{} · checking…", d.what(p)) };
        let mut style = if selected { Style::default().bg(SELECTED_BG).add_modifier(Modifier::BOLD) } else { Style::default() };
        if greyed.is_some() {
            style = style.fg(DIM);
        }
        lines.push(Line::styled(format!("{}{mark} {} {:<16} {}", if selected { "▌" } else { " " }, i + 1, p.label(), clip(&what, 54)), style));
        if let Some(why) = greyed {
            lines.push(Line::styled(format!("        {why}"), Style::default().fg(DIM)));
        } else if let Some(w) = d.warning(p) {
            lines.push(Line::styled(format!("        {}", clip(&w, 66)), warn));
        }
        let details = d.details(p);
        if selected && d.expanded {
            for line in details {
                lines.push(Line::styled(format!("        {}", clip(&line, 66)), Style::default().fg(DIM)));
            }
        } else if details.len() > 1 && p != Part::Sessions {
            lines.push(Line::styled("        → each repo".to_string(), Style::default().fg(FAINT)));
        } else if let Some(one) = details.first().filter(|l| l.contains("fetched")) {
            lines.push(Line::styled(format!("        {one}"), Style::default().fg(DIM)));
        }
    }
    if let Some(pre) = &d.preview {
        if !pre.lines.is_empty() {
            lines.push(Line::raw(""));
            for l in &pre.lines {
                lines.push(Line::styled(format!(" {}", clip(l, 70)), Style::default().fg(DIM)));
            }
        }
    }
    lines.push(Line::raw(""));
    let button = format!(" {} ", d.button());
    let button_style = if d.loses().is_some() { Style::default().fg(Color::Black).bg(Color::Yellow).add_modifier(Modifier::BOLD) } else { Style::default().fg(Color::Black).bg(ACCENT).add_modifier(Modifier::BOLD) };
    let button_line = lines.len();
    lines.push(Line::from(vec![Span::raw(" "), Span::styled(button.clone(), button_style), Span::raw("  "), Span::styled(" Cancel ", Style::default().bg(KEY_BG))]));
    let width = lines.iter().map(|l| l.width() as u16).max().unwrap_or(40).clamp(56, 84) + 2;
    let rect = centered(area, width, lines.len() as u16 + 2);
    hits.add(rect, Target::Dialog);
    let inner = rect.inner(Margin { horizontal: 1, vertical: 1 });
    for (i, l) in row_lines.iter().enumerate() {
        hits.line(inner, *l, Target::Row(i));
    }
    // The button deletes, Cancel closes.
    if button_line < inner.height as usize {
        let y = inner.y + button_line as u16;
        let bw = button.chars().count() as u16;
        hits.add(Rect { x: inner.x + 1, y, width: bw, height: 1 }, Target::Key(Key::plain(KeyCode::Enter)));
        hits.add(Rect { x: inner.x + 3 + bw, y, width: 8, height: 1 }, Target::Key(Key::plain(KeyCode::Esc)));
    }
    frame.render_widget(Clear, rect);
    frame.render_widget(Paragraph::new(lines).block(dialog_block("Delete task")), rect);
}

fn confirm(frame: &mut Frame, area: Rect, title: &str, text: &str, hits: &mut Hits) {
    confirm_sized(frame, area, title, text, 6, hits)
}

/// [`confirm`] with room for a longer text: `height` rows in all.
fn confirm_sized(frame: &mut Frame, area: Rect, title: &str, text: &str, height: u16, hits: &mut Hits) {
    let rect = centered(area, 60, height);
    hits.add(rect, Target::Dialog);
    frame.render_widget(Clear, rect);
    let block = dialog_block(title);
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    let [body, buttons] = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(inner);
    frame.render_widget(Paragraph::new(format!(" {text}")).wrap(Wrap { trim: false }), body);
    let line = Line::from(vec![
        Span::raw(" "),
        key_chip("y"),
        Span::styled(" yes   ", Style::default().fg(DIM)),
        key_chip("n"),
        Span::styled(" no", Style::default().fg(DIM)),
    ]);
    hits.chips(buttons, &line, Alignment::Left, KEY_BG);
    frame.render_widget(Paragraph::new(line), buttons);
}

/// The width a text box's lines wrap at: one column of margin on the left, one for the
/// cursor at the end of a full row.
pub(crate) fn wrap_width(rect: Rect) -> usize {
    rect.width.saturating_sub(2).max(1) as usize
}

pub(crate) fn set_cursor(frame: &mut Frame, area: Rect, x: u16, y: u16) {
    if x < area.width && y < area.height {
        frame.set_cursor_position(Position { x: area.x + x, y: area.y + y });
    }
}

// --- archive ---------------------------------------------------------------------------

/// A branch column's archived cards (PLAN-39), a page at a time.
fn draw_archive(frame: &mut Frame, app: &App, area: Rect, hits: &mut Hits) {
    let v = &app.archive;
    let [head, search, _, list] = Layout::vertical([Constraint::Length(1), Constraint::Length(1), Constraint::Length(1), Constraint::Min(0)]).areas(area);
    let whose = if v.all { "all branches".to_string() } else { v.branch.clone() };
    let mut facts = format!("{} card{} · page {} of {}", v.total, if v.total == 1 { "" } else { "s" }, v.page + 1, v.pages.max(1));
    if !v.picked.is_empty() {
        facts.push_str(&format!(" · {} selected", v.picked.len()));
        let elsewhere = v.picked.iter().filter(|p| !v.rows.iter().any(|r| &&r.id == p)).count();
        if elsewhere > 0 {
            facts.push_str(&format!(" ({elsewhere} not shown)"));
        }
    }
    let title = Line::from(vec![
        Span::styled(format!(" Archive · {whose}   "), Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)),
        Span::styled(facts, Style::default().fg(DIM)),
    ]);
    frame.render_widget(Paragraph::new(title), head);
    let query = v.query.text();
    let typed = match (v.searching, query.is_empty()) {
        (true, _) => Span::raw(format!("{query}▏")),
        (false, true) => Span::styled("/ to search by number or title", Style::default().fg(FAINT)),
        (false, false) => Span::raw(query.clone()),
    };
    let label = Style::default().fg(if v.searching { ACCENT } else { DIM });
    frame.render_widget(Paragraph::new(Line::from(vec![Span::styled(" Search: ", label), typed])), search);
    if v.rows.is_empty() {
        let text = if v.loading {
            "   Reading the archive…"
        } else if !query.is_empty() {
            "   No archived card matches."
        } else if v.all {
            "   Nothing is archived yet."
        } else {
            "   Nothing from this branch is archived yet."
        };
        frame.render_widget(Paragraph::new(text).fg(DIM), list);
        return;
    }
    let codes = v.rows.iter().map(|c| tw::width(&c.code)).max().unwrap_or(0);
    let offset = v.cursor.saturating_sub((list.height as usize).saturating_sub(1));
    let mut lines = Vec::new();
    for (i, c) in v.rows.iter().enumerate().skip(offset).take(list.height as usize) {
        let here = i == v.cursor;
        let picked = v.picked.contains(&c.id);
        let date: String = tasktrail_core::proc::utc(c.archived_at).chars().take(10).collect();
        let others: Vec<&str> = c.branches.iter().map(String::as_str).filter(|b| v.all || *b != v.branch).collect();
        let also = match others.as_slice() {
            [] => String::new(),
            o if v.all => format!("{}  ", o.join(", ")),
            o => format!("also: {}  ", o.join(", ")),
        };
        let code = format!("{}{}", c.code, " ".repeat(codes - tw::width(&c.code)));
        // What the title may take: the rest of the row is the mark, the code and the tail.
        let tail = tw::width(&also) + tw::width(&date) + 1;
        let room = (list.width as usize).saturating_sub(codes + 9 + tail);
        let text = clip(&c.title, room);
        let gap = " ".repeat(room.saturating_sub(tw::width(&text)) + 1);
        let bg = if here { Style::default().bg(SELECTED_BG) } else { Style::default() };
        lines.push(Line::from(vec![
            Span::styled(if here { " ▸ " } else { "   " }, bg),
            Span::styled(if picked { "[x] " } else { "[ ] " }, bg.fg(if picked { Color::Yellow } else { DIM })),
            Span::styled(format!("{code}  "), bg.fg(ACCENT)),
            Span::styled(text, if here { bg.add_modifier(Modifier::BOLD) } else { bg }),
            Span::styled(format!("{gap}{also}{date} "), bg.fg(DIM)),
        ]));
        hits.line(list, i - offset, Target::Row(i));
    }
    frame.render_widget(Paragraph::new(lines), list);
}

// --- agent sessions --------------------------------------------------------------------

/// The Background jobs screen (PLAN-32 32.3.9): failed jobs first, then running, then
/// finished; failed and running ones show their steps, the running step a progress bar.
fn draw_jobs(frame: &mut Frame, app: &App, area: Rect, hits: &mut Hits) {
    use tasktrail_client::app::jobs_screen::step_mark;
    use tasktrail_proto::{JobState, StepState};
    let jobs = app.visible_jobs();
    let running = app.jobs.iter().filter(|j| matches!(j.state, JobState::Running | JobState::Waiting)).count();
    let failed = app.jobs.iter().filter(|j| j.state == JobState::Failed).count();
    let mut head = format!(" Background jobs · {running} running");
    if failed > 0 {
        head.push_str(&format!(" · {failed} failed"));
    }
    if !app.jobs_screen.filter.is_empty() || app.jobs_screen.filtering {
        head.push_str(&format!(" · filter: {}{}", app.jobs_screen.filter, if app.jobs_screen.filtering { "▏" } else { "" }));
    }
    let mut lines = vec![Line::styled(head, Style::default().add_modifier(Modifier::BOLD)), Line::styled("─".repeat(area.width as usize), Style::default().fg(FAINT))];
    if jobs.is_empty() {
        lines.push(Line::styled(" Nothing runs in the background now. A card you delete goes at once; what it made is removed here.", Style::default().fg(DIM)));
    }
    let width = area.width as usize;
    let mut row_of = Vec::new();
    let with_project = app.jobs.iter().map(|j| j.project_name.as_str()).collect::<std::collections::HashSet<_>>().len() > 1 || true;
    let name_w = app.jobs.iter().map(|j| tw::width(&j.project_name)).max().unwrap_or(0).min(14);
    for (i, j) in jobs.iter().enumerate() {
        row_of.push(lines.len());
        let selected = i == app.jobs_screen.selected;
        let (mark, color) = match j.state {
            JobState::Failed => ("✗", Color::Yellow),
            JobState::Running | JobState::Waiting => ("⟳", ACCENT),
            JobState::Done => ("✓", Color::Green),
        };
        let when = |t: u64| tasktrail_core::proc::utc(t).get(11..16).unwrap_or_default().to_string();
        let right = match j.state {
            JobState::Failed => format!("failed {}", when(j.finished.unwrap_or(j.created))),
            JobState::Running | JobState::Waiting => format!("{}% · {}", j.percent(), tasktrail_proto::duration_text(tasktrail_core::model::now().saturating_sub(j.created)).replace('m', "m")),
            JobState::Done => {
                let s = j.summary();
                if s.is_empty() { format!("done {}", when(j.finished.unwrap_or(j.created))) } else { format!("done {} · {s}", when(j.finished.unwrap_or(j.created))) }
            }
        };
        let project = if with_project { format!("{:<w$}  ", clip(&j.project_name, name_w), w = name_w) } else { String::new() };
        let left = format!("{}{mark} {project}{}", if selected { "▌" } else { " " }, clip(&j.what, width.saturating_sub(tw::width(&right) + name_w + 8).max(10)));
        let gap = width.saturating_sub(tw::width(&left) + tw::width(&right) + 1);
        let style = if selected { Style::default().bg(SELECTED_BG) } else { Style::default() };
        lines.push(Line::from(vec![
            Span::styled(left, style.fg(color).add_modifier(Modifier::BOLD)),
            Span::styled(" ".repeat(gap), style),
            Span::styled(right, style.fg(if j.state == JobState::Failed { Color::Yellow } else { DIM })),
        ]));
        if !app.jobs_screen.is_open(j) {
            continue;
        }
        for st in j.steps.iter().filter(|s| !s.hidden || matches!(s.state, StepState::Failed { .. })) {
            let m = step_mark(&st.state);
            let text = match &st.state {
                StepState::Failed { error, holder, next } => {
                    let why = holder.clone().unwrap_or_else(|| error.clone());
                    format!("     {m} {}: {why}. {next}.", st.label)
                }
                StepState::Skipped { reason } => format!("     {m} {}: {reason}", st.label),
                StepState::Running if st.total > 0 => {
                    let bar_w = 16usize;
                    let filled = ((st.done as f64 / st.total.max(1) as f64) * bar_w as f64).round() as usize;
                    format!("     {m} {:<34} {}{}  {} of {} files", st.label, "█".repeat(filled.min(bar_w)), "░".repeat(bar_w - filled.min(bar_w)), group(st.done), group(st.total))
                }
                _ => format!("     {m} {}", st.label),
            };
            let color = match st.state {
                StepState::Failed { .. } => Color::Yellow,
                StepState::Done => Color::Indexed(250),
                StepState::Running => ACCENT,
                _ => DIM,
            };
            lines.push(Line::styled(clip(&text, width.saturating_sub(1)), Style::default().fg(color)));
            for n in &st.notes {
                lines.push(Line::styled(clip(&format!("         {n}"), width.saturating_sub(1)), Style::default().fg(DIM)));
            }
        }
    }
    let height = area.height as usize;
    let sel_line = row_of.get(app.jobs_screen.selected).copied().unwrap_or(0);
    let scroll = sel_line.saturating_sub(height.saturating_sub(3));
    for (i, l) in row_of.iter().enumerate() {
        if *l >= scroll && *l - scroll < height {
            hits.add(Rect { x: area.x, y: area.y + (*l - scroll) as u16, width: area.width, height: 1 }, Target::Row(i));
        }
    }
    frame.render_widget(Paragraph::new(lines).scroll((scroll as u16, 0)), area);
}

/// 48210 → "48,210".
fn group(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn draw_sessions(frame: &mut Frame, app: &App, area: Rect, hits: &mut Hits) {
    let sessions = app.project_sessions();
    let [head, area] = Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(area);
    // Whose sessions these are, and that the others are a project switch away.
    let whose = match app.model() {
        Some(m) => {
            let others = app.sessions.len() - sessions.len();
            let rest = if others > 0 { format!(" · {others} more in other projects (P switches)") } else { String::new() };
            format!(" Sessions of {}{rest}", m.meta.name)
        }
        None => " Every session".to_string(),
    };
    frame.render_widget(Paragraph::new(whose).fg(DIM), head);
    if sessions.is_empty() {
        let text = "\n  No sessions in this project yet. Press n to start Claude, or t for a shell.";
        frame.render_widget(Paragraph::new(text), area);
        return;
    }
    let items: Vec<ListItem> = sessions
        .iter()
        .map(|s| {
            let badge = status_style(&s.status);
            let mut spans = vec![
                Span::raw(format!(" {:<14}", s.title)),
                Span::styled(format!(" {:<16}", s.status.label()), badge),
            ];
            if let Some(p) = s.provider.filter(|_| s.role.is_some()) {
                spans.push(Span::styled(format!(" {:<9}", p.name()), Style::default().fg(DIM)));
            }
            if let Some(ev) = &s.last_event {
                spans.push(Span::styled(format!(" {ev}"), Style::default().fg(DIM)));
            }
            ListItem::new(Line::from(spans))
        })
        .collect();
    let list = List::new(items)
        .highlight_style(Style::default().bg(SELECTED_BG).add_modifier(Modifier::BOLD))
        .highlight_symbol("▶");
    let mut state = ListState::default().with_selected(Some(app.selected));
    frame.render_stateful_widget(list, area, &mut state);
    hits.rows(area, state.offset(), sessions.len(), Target::Row);
}

fn draw_terminal(frame: &mut Frame, app: &App, area: Rect, hits: &mut Hits) {
    // The front end turns the pointer into this window's cell. A window that only shows
    // output selects as text does.
    let read_only = app.read_only();
    hits.add(area, if read_only { Target::Text { row: 0, col: 0 } } else { Target::Terminal { col: 0, row: 0 } });
    let held = app.log_view.as_ref();
    let lines = held.map_or(&app.term.lines[..], |v| v.lines.get(v.top..).unwrap_or_default());
    // Each span at the agent's own column: a letter that took more cells in the agent's
    // terminal than its text measures (Bangla কি) keeps them, so the row lines up.
    let buf = frame.buffer_mut();
    for (y, row) in lines.iter().take(area.height as usize).enumerate() {
        let y = area.y + y as u16;
        let mut x = area.x;
        for s in row {
            if x >= area.right() {
                break;
            }
            let room = (area.right() - x) as usize;
            let st = style(&s.style);
            if s.cells == 0 {
                x = buf.set_stringn(x, y, &s.text, room, st).0;
                continue;
            }
            let cells = (s.cells as usize).min(room);
            let end = buf.set_stringn(x, y, &s.text, cells, st).0;
            if end < x + cells as u16 {
                buf.set_stringn(end, y, " ".repeat(x as usize + cells - end as usize), cells, st);
            }
            x += cells as u16;
        }
    }
    if let Some(v) = held {
        if let Some(sel) = &v.select {
            textview::paint_selection(buf, area, &v.rows, v.top, sel);
        }
        draw_log_place(frame, v, area, hits);
    }
    let c = app.term.cursor;
    if !read_only && c.visible && c.row < area.height && c.col < area.width {
        frame.set_cursor_position(Position { x: area.x + c.col, y: area.y + c.row });
    }
}

/// Over the output's bottom right corner while it is scrolled up: how far, and the way back.
fn draw_log_place(frame: &mut Frame, v: &tasktrail_client::app::log_view::LogView, area: Rect, hits: &mut Hits) {
    let below = v.below(area.height as usize);
    if below == 0 {
        return;
    }
    let text = format!(" ↓ {below} more{} · End ", if v.newer { ", and new output" } else { "" });
    let width = (tw::width(&text) as u16).min(area.width);
    let rect = Rect { x: area.right() - width, y: area.bottom() - 1, width, height: 1 };
    frame.render_widget(Clear, rect);
    frame.render_widget(Paragraph::new(text).style(Style::default().fg(KEY_FG).bg(KEY_BG)), rect);
    hits.add(rect, Target::Key(tasktrail_client::keys::Key::plain(tasktrail_client::keys::KeyCode::End)));
}

fn style(s: &CellStyle) -> Style {
    let mut style = Style::default();
    if let Some(fg) = color(s.fg) {
        style = style.fg(fg);
    }
    if let Some(bg) = color(s.bg) {
        style = style.bg(bg);
    }
    let mut m = Modifier::empty();
    if s.has(CellStyle::BOLD) {
        m |= Modifier::BOLD;
    }
    if s.has(CellStyle::ITALIC) {
        m |= Modifier::ITALIC;
    }
    if s.has(CellStyle::UNDERLINE) {
        m |= Modifier::UNDERLINED;
    }
    if s.has(CellStyle::INVERSE) {
        m |= Modifier::REVERSED;
    }
    style.add_modifier(m)
}

fn color(c: proto::Color) -> Option<Color> {
    match c {
        proto::Color::Default => None,
        proto::Color::Idx(i) => Some(Color::Indexed(i)),
        proto::Color::Rgb(r, g, b) => Some(Color::Rgb(r, g, b)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A project as drawn before the To do column existed: most tests are about the
    /// columns after it, and their widths leave no room for one more.
    fn project_without_todo(meta: ProjectMeta) -> ProjectState {
        let mut p = ProjectState::new(meta);
        p.boards.retain(|b| b.id != tasktrail_core::model::TODO);
        p
    }
    use ratatui::{backend::TestBackend, Terminal};
    use tasktrail_client::keys::{Key, KeyCode};
    use tasktrail_core::project::ProjectState;
    use tasktrail_proto::{DaemonMsg, ProjectMeta, ProjectView, SessionInfo, Stage};

    fn screen(app: &App, w: u16, h: u16) -> String {
        drawn(app, w, h).0
    }

    /// The screen as text, and where it put what can be clicked.
    fn drawn(app: &App, w: u16, h: u16) -> (String, Hits) {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        let mut hits = Hits::default();
        term.draw(|f| hits = draw(f, app)).unwrap();
        let buf = term.backend().buffer();
        ((0..h).map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>() + "\n").collect(), hits)
    }

    #[test]
    fn a_columns_settings_are_drawn() {
        let p = tasktrail_client::board::fixtures::sample(1);
        let mut app = App::new(None, None);
        for (board, field, values) in [("todo", "Name", "not needed"), ("planning", "Branch", "made here")] {
            let b = p.boards.iter().find(|b| b.id == board).unwrap();
            app.dialog = Some(Dialog::BoardSettings(Box::new(tasktrail_client::columns::BoardForm::new(b, vec![]))));
            for (w, h) in [(100, 30), (44, 12)] {
                let text = screen(&app, w, h);
                for want in [format!("{} column", b.name), field.to_string(), values.to_string()] {
                    assert!(text.contains(&want), "{want} at {w}x{h}:\n{text}");
                }
            }
        }
    }

    #[test]
    fn shared_worktrees_have_a_strip_that_opens_their_list() {
        use tasktrail_client::keys::{Key, KeyCode};
        use tasktrail_client::mouse::{Mouse, Target};
        use tasktrail_proto::{Workspace, WorkspaceOrigin};
        let mut p = tasktrail_client::board::fixtures::sample(4);
        for id in ["TT-1", "TT-2", "TT-4"] {
            let mut card = p.cards[id].clone();
            card.workspace = Some(Workspace { branch: "feat/checkout".into(), worktree: "D:/w/checkout".into(), origin: WorkspaceOrigin::Existing, fork_point: None, env: None, port: None, domain: None, host: None, host_unlisted: false, provider: Default::default(), installed: true, in_primary: false, created: true, missing: false, deps: None });
            p.put_card(card);
        }
        p.meta.worktree_tags.assign("d:/w/checkout");
        let mut app = App::new(Some("/r".into()), None);
        let cards = p.cards.values().cloned().collect();
        app.on_daemon(tasktrail_proto::DaemonMsg::ProjectOpened { project: tasktrail_proto::ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards } });
        let (s, hits) = drawn(&app, 200, 30);
        assert_eq!(s.matches(":+ WT-01").count(), 3, "{s}");
        // Narrow columns drop the folder and keep the number.
        let narrow = screen(&app, 110, 30);
        assert!(narrow.contains(":+ WT-01 x3"), "{narrow}");
        // The strip is the tile's first line: both its ends open the list, the line under
        // it is the card again.
        let (x, y) = find(&s, ":+ WT-01");
        let strip = hits.at(x, y).unwrap();
        assert!(matches!(strip.1, Target::CardKey { key, .. } if key == Key::plain(KeyCode::Char('='))), "{strip:?}");
        assert_eq!(hits.at(strip.0.right() - 1, y).map(|h| h.1), Some(strip.1));
        assert!(!matches!(hits.at(x, y + 1).map(|h| h.1), Some(Target::CardKey { key, .. }) if key == Key::plain(KeyCode::Char('='))));
        app.on_mouse(Mouse::click(strip.1));
        let list = screen(&app, 110, 30);
        for text in ["WT-01 · Shared worktree · checkout · 3 cards", "feat/checkout", "D:/w/checkout", "TT-1", "TT-2", "TT-4", "Work in Progress"] {
            assert!(list.contains(text), "{text:?}:\n{list}");
        }
        // A short terminal still shows the chosen row.
        app.on_key(Key::plain(KeyCode::Down));
        app.on_key(Key::plain(KeyCode::Down));
        let short = screen(&app, 60, 8);
        assert!(short.contains('>'), "{short}");
    }

    /// PLAN.md, 47: a part links to its card, on the tile and in the task view.
    #[test]
    fn a_part_links_to_its_card() {
        use tasktrail_client::mouse::Mouse;
        let mut p = tasktrail_client::board::fixtures::sample(4);
        let mut top = p.cards["TT-1"].clone();
        top.parts = vec!["TT-2".into(), "TT-3".into()];
        p.put_card(top);
        for id in ["TT-2", "TT-3"] {
            let mut c = p.cards[id].clone();
            c.parent = Some("TT-1".into());
            p.put_card(c);
        }
        let mut app = App::new(Some("/r".into()), None);
        let cards = p.cards.values().cloned().collect();
        app.on_daemon(tasktrail_proto::DaemonMsg::ProjectOpened { project: tasktrail_proto::ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards } });
        let up = Key::plain(KeyCode::Char('^'));
        let (s, hits) = drawn(&app, 200, 40);
        assert_eq!(s.matches("↳ TT-1 Task number 0").count(), 2, "{s}");
        assert!(screen(&app, 80, 24).contains("↳ TT-1"));
        // A click on it opens the card, where the parts are a link too.
        let (x, y) = find(&s, "↳ TT-1");
        let link = hits.at(x + 3, y).unwrap().1;
        assert!(matches!(link, Target::CardKey { key, .. } if key == up), "{link:?}");
        app.on_mouse(Mouse::click(link));
        let (s, hits) = drawn(&app, 120, 40);
        assert!(s.contains("TT-1") && s.contains("0/2 parts done"), "{s}");
        let (x, y) = find(&s, "0/2 parts done");
        assert_eq!(hits.at(x, y).unwrap().1, Target::Key(up));
        app.on_mouse(Mouse::click(Target::Key(up)));
        for (w, h) in [(120, 40), (60, 8)] {
            let s = screen(&app, w, h);
            assert!(s.contains("TT-1 · 2 parts") && s.contains("> TT-2"), "{s}");
        }
        app.on_key(Key::plain(KeyCode::Enter));
        let (s, hits) = drawn(&app, 120, 40);
        let (x, y) = find(&s, "part of TT-1");
        assert_eq!(hits.at(x, y).unwrap().1, Target::Key(up), "{s}");
    }

    /// PLAN-39: the two ways to archive, the picks on the board, and the archive view.
    #[test]
    fn archive_screens() {
        use tasktrail_client::keys::{Key, KeyCode};
        let mut p = tasktrail_client::board::fixtures::sample(6);
        let dev = "dest:financfy-dev".to_string();
        for id in ["TT-1", "TT-3"] {
            let mut card = p.cards[id].clone();
            card.home_board = dev.clone();
            p.put_card(card);
            for b in &mut p.boards {
                b.card_ids.retain(|c| c != id);
                if b.id == dev {
                    b.card_ids.push(id.to_string());
                }
            }
        }
        let mut app = App::new(Some("/r".into()), None);
        let cards = p.cards.values().cloned().collect();
        app.on_daemon(tasktrail_proto::DaemonMsg::ProjectOpened { project: tasktrail_proto::ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards } });
        app.col = app.columns().iter().position(|c| c.board_id == dev).unwrap();
        app.on_key(Key::ctrl('a'));
        let menu = screen(&app, 110, 30);
        assert!(menu.contains("Bulk archive") && menu.contains("Choose cards") && menu.contains("2 cards can be archived"), "{menu}");
        app.on_key(Key::plain(KeyCode::Char('2')));
        app.on_key(Key::plain(KeyCode::Enter));
        let picking = screen(&app, 110, 30);
        assert!(picking.contains("✓ 1 to archive") && picking.contains("✓ TT-1"), "{picking}");
        app.on_key(Key::plain(KeyCode::Char('a')));
        let confirm = screen(&app, 110, 30);
        assert!(confirm.contains("Archive 1 card from financfy-dev?") && confirm.contains("TT-1  Task number 0"), "{confirm}");
        app.on_key(Key::plain(KeyCode::Char('n')));
        app.on_key(Key::plain(KeyCode::Esc));

        app.on_key(Key::ctrl('o'));
        let card = tasktrail_proto::ArchivedCard { id: "TT-118".into(), code: "TT-118".into(), title: "Fix the login redirect".into(), tags: vec![], branches: vec!["financfy-dev".into(), "main".into()], git_branch: None, worktree: false, tracker: None, archived_at: 1_797_000_000 };
        app.on_daemon(tasktrail_proto::DaemonMsg::ArchivePage { project: p.meta.id.clone(), branch: Some("financfy-dev".into()), query: String::new(), page: 0, pages: 3, total: 42, cards: vec![card] });
        app.on_key(Key::plain(KeyCode::Enter));
        let archive = screen(&app, 100, 14);
        println!("{menu}{picking}{confirm}{archive}");
        for text in ["Archive · financfy-dev", "42 cards · page 1 of 3 · 1 selected", "▸ [x] TT-118  Fix the login redirect", "also: main", "u  unarchive", "Esc  back"] {
            assert!(archive.contains(text), "{text}: {archive}");
        }
    }

    /// PLAN-34 34.5: a 6,000-card column builds only the tiles that fit, and the selection
    /// stays on screen scrolling to the last card and back.
    #[test]
    fn a_long_column_builds_only_what_fits() {
        let m = tasktrail_client::board::fixtures::sample(6000);
        let mut app = App::new(Some("/r".into()), None);
        app.on_daemon(DaemonMsg::ProjectOpened { project: ProjectView { meta: m.meta.clone(), boards: m.boards.clone(), cards: m.cards.values().cloned().collect() } });
        let built = |app: &App| {
            app.tiles_built.set(0);
            app.tiles_shown.set(0);
            let s = screen(app, 160, 40);
            (s, app.tiles_built.get(), app.tiles_shown.get())
        };
        let (_, b, shown) = built(&app);
        let columns = app.columns().iter().filter(|c| !c.minimized).count();
        assert!(shown > 0 && b <= shown + 2 * columns, "{b} built for {shown} shown");
        let cards = app.columns()[0].cards.clone();
        app.on_key(Key::plain(KeyCode::Char('G')));
        let (s, b, shown) = built(&app);
        assert!(s.contains(&cards.last().unwrap().code), "the last card is on screen:\n{s}");
        assert!(b <= shown + 2 * columns, "{b} built for {shown} shown at the end");
        for _ in 0..3 {
            app.on_key(Key::plain(KeyCode::Char('k')));
        }
        let (s, b, shown) = built(&app);
        assert!(s.contains(&cards[cards.len() - 4].code), "{s}");
        assert!(b <= shown + 2 * columns + 1, "{b} built for {shown} shown moving up");
        app.on_key(Key::plain(KeyCode::Char('g')));
        let (s, ..) = built(&app);
        assert!(s.contains(&cards[0].code), "back at the first card:\n{s}");
    }

    /// Where `text` is drawn: (column, row) of its first character.
    fn find(s: &str, text: &str) -> (u16, u16) {
        for (y, line) in s.lines().enumerate() {
            if let Some(i) = line.find(text) {
                return (line[..i].chars().count() as u16, y as u16);
            }
        }
        panic!("{text:?} isn't on the screen:\n{s}");
    }

    #[test]
    fn to_do_comes_first_and_says_how_to_plan() {
        let mut p = ProjectState::new(ProjectMeta {
            id: "p".into(),
            name: "my-repo".into(),
            repo_path: "/r".into(),
            origin: None,
            created_at: 0,
            settings: Default::default(),
            last_prefix: None,
            last_source: None,
            last_env: None, worktree_tags: Default::default(),
        });
        let mut app = App::new(Some("/r".into()), None);
        app.on_daemon(DaemonMsg::ProjectOpened {
            project: ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards: vec![] },
        });
        let s = screen(&app, 160, 16);
        assert!(s.contains("1. To do") && s.contains("2. Planning"), "{s}");
        assert!(s.contains("No tasks yet.") && s.contains("Nothing being planned."), "{s}");

        p.create_card("Login page", 0).unwrap();
        let mut app = App::new(Some("/r".into()), None);
        app.on_daemon(DaemonMsg::ProjectOpened {
            project: ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards: p.cards.values().cloned().collect() },
        });
        let s = screen(&app, 160, 16);
        assert!(s.contains("Login page") && s.contains("plan it"), "a new task waits on To do, and says what comes next:\n{s}");
    }

    #[test]
    fn the_new_task_dialog_has_an_optional_number() {
        // PLAN-29, 29.3b.
        let p = ProjectState::new(ProjectMeta {
            id: "p".into(),
            name: "my-repo".into(),
            repo_path: "/r".into(),
            origin: None,
            created_at: 0,
            settings: Default::default(),
            last_prefix: None,
            last_source: None,
            last_env: None, worktree_tags: Default::default(),
        });
        let mut app = App::new(Some("/r".into()), None);
        app.on_daemon(DaemonMsg::ProjectOpened {
            project: ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards: vec![] },
        });
        app.on_key(Key::plain(KeyCode::Char('n')));
        let (s, hits) = drawn(&app, 120, 30);
        let (t, n, st) = (find(&s, " Title"), find(&s, "Task number (optional)"), find(&s, "Story (what"));
        assert!(t.1 < n.1 && n.1 < st.1, "between Title and Story:\n{s}");
        assert!(s.contains("e.g. BUG-12; leave empty for TT-<n>"), "{s}");
        assert_eq!(hits.at(n.0, n.1).map(|h| h.1), Some(tasktrail_client::mouse::Target::Field { index: 2, step: 0 }), "it can be clicked");
    }

    #[test]
    fn what_is_drawn_can_be_clicked() {
        use tasktrail_client::mouse::Mouse;
        let mut p = project_without_todo(ProjectMeta {
            id: "p".into(),
            name: "my-repo".into(),
            repo_path: "/r".into(),
            origin: None,
            created_at: 0,
            settings: Default::default(),
            last_prefix: None,
            last_source: None,
            last_env: None, worktree_tags: Default::default(),
        });
        p.create_card("Login page", 0).unwrap();
        p.create_card("Sign up", 0).unwrap();
        let mut app = App::new(Some("/r".into()), None);
        app.on_daemon(DaemonMsg::ProjectOpened {
            project: ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards: p.cards.values().cloned().collect() },
        });
        let (s, hits) = drawn(&app, 100, 16);
        let at = |text: &str| {
            let (x, y) = find(&s, text);
            hits.at(x, y).map(|(_, t)| t)
        };
        let row = app.columns()[0].cards.iter().position(|c| c.title == "Sign up").unwrap();
        assert_eq!(at("Sign up"), Some(Target::Card { col: 0, row }));
        assert_eq!(at("Nothing in progress"), Some(Target::Column(1)));
        assert_eq!(at("TaskTrail"), Some(Target::Home));
        assert_eq!(at("new task"), None, "a label isn't a key");
        let (x, y) = find(&s, " new task");
        assert_eq!(hits.at(x - 2, y).map(|(_, t)| t), Some(Target::Key(Key::plain(KeyCode::Char('n')))), "the n chip:\n{s}");
        assert_eq!(at(" − ").map(|t| matches!(t, Target::Minimize(0))), Some(true), "{s}");

        // A dialog: its buttons act, the board behind it doesn't.
        app.on_mouse(Mouse::click(Target::Card { col: 0, row }));
        app.on_key(Key::plain(KeyCode::Char('d')));
        let (s, hits) = drawn(&app, 100, 16);
        let (x, y) = find(&s, " yes");
        assert_eq!(hits.at(x - 2, y).map(|(_, t)| t), Some(Target::Key(Key::plain(KeyCode::Char('y')))), "{s}");
        assert_eq!(hits.at(1, 3).map(|(_, t)| t), Some(Target::Outside));
    }

    #[test]
    fn the_delete_dialog_and_the_background_jobs_screen() {
        use tasktrail_client::mouse::Mouse;
        use tasktrail_proto::{DeletePreview, Job, JobKind, JobState, JobStep, PartPreview, StepState, Workspace, WorkspaceOrigin};
        let mut p = project_without_todo(ProjectMeta { id: "p".into(), name: "shop".into(), repo_path: "/r".into(), origin: None, created_at: 0, settings: Default::default(), last_prefix: None, last_source: None, last_env: None, worktree_tags: Default::default() });
        let c = p.create_card("Fix the login redirect", 0).unwrap();
        let ws = Workspace { branch: "feature/login".into(), worktree: "D:/work/shop.feature-login".into(), origin: WorkspaceOrigin::Existing, fork_point: None, env: None, port: None, domain: None, host: None, host_unlisted: false, provider: Default::default(), installed: false, in_primary: false, created: true, missing: false, deps: None };
        p.set_workspace(&c.id, Some(ws), 0).unwrap();
        let mut app = App::new(Some("/r".into()), None);
        app.on_daemon(DaemonMsg::ProjectOpened { project: ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards: p.cards.values().cloned().collect() } });
        app.on_mouse(Mouse::click(Target::Card { col: 0, row: 0 }));
        let fx = app.on_key(Key::plain(KeyCode::Char('d')));
        assert!(fx.iter().any(|e| matches!(e, tasktrail_client::app::Effect::Send(tasktrail_proto::ClientMsg::DeletePreview { .. }))), "{fx:?}");
        let s = screen(&app, 100, 20);
        assert!(s.contains("checking…") && s.contains("Delete the card, its folder and its branch"), "{s}");
        let branch = PartPreview { present: true, can: true, warning: Some("3 commits are only here (not in develop, not on origin)".into()), loses: Some("3 commits that are only here".into()), what: "feature/login".into(), needs_folder: true, ..Default::default() };
        let worktree = PartPreview { present: true, can: true, what: "D:/work/shop.feature-login".into(), size: Some(1_288_490_189), ..Default::default() };
        app.on_daemon(DaemonMsg::DeletePreview { project: "p".into(), card: c.id.clone(), preview: DeletePreview { worktree, branch, sessions: PartPreview::default(), lines: vec!["The Worker stop first.".into()], sized: true } });
        let s = screen(&app, 100, 20);
        assert!(s.contains("[x] 1 Worktree folder") && s.contains("1.2 GB") && s.contains("[ ] 2 Branch"), "{s}");
        assert!(s.contains("3 commits are only here") && s.contains("Delete the card and its folder"), "{s}");
        // Clicking the branch's row ticks it: the button names the loss.
        let (s, hits) = drawn(&app, 100, 20);
        let (x, y) = find(&s, "2 Branch");
        let row = hits.at(x, y).map(|(_, t)| t);
        app.on_mouse(Mouse::click(row.unwrap()));
        let s = screen(&app, 100, 20);
        assert!(s.contains("Delete, including 3 commits that are only here"), "{s}");
        let fx = app.on_key(Key::plain(KeyCode::Enter));
        let sent = fx.iter().find_map(|e| match e { tasktrail_client::app::Effect::Send(tasktrail_proto::ClientMsg::DeleteCard { parts, .. }) => Some(*parts), _ => None }).unwrap();
        assert!(sent.worktree && sent.branch && sent.force_branch && !sent.sessions, "{sent:?}");

        // The job in the background: the status bar, then the screen on y.
        let mut job = Job { id: "j1".into(), kind: JobKind::DeleteCard, project: "p".into(), project_name: "shop".into(), card: c.id.clone(), title: c.title.clone(), what: format!("Delete {} \"{}\"", c.id, c.title), created: tasktrail_core::model::now(), finished: None, state: JobState::Running, steps: vec![JobStep::new("Stop the Worker"), JobStep::new("Remove the worktree folder")], kept: vec![], freed: 0, restorable: false };
        job.steps[0].state = StepState::Done;
        job.steps[1].state = StepState::Running;
        job.steps[1].total = 48_210;
        job.steps[1].done = 19_840;
        app.on_daemon(DaemonMsg::Jobs { jobs: vec![job.clone()] });
        let (s, hits) = drawn(&app, 100, 20);
        let (x, y) = find(&s, "deleting");
        assert_eq!(hits.at(x, y).map(|(_, t)| t), Some(Target::Key(Key::plain(KeyCode::Char('y')))), "{s}");
        app.on_key(Key::plain(KeyCode::Char('y')));
        let s = screen(&app, 100, 20);
        assert!(s.contains("Background jobs · 1 running") && s.contains("19,840 of 48,210 files") && s.contains("✓ Stop the Worker"), "{s}");
        job.state = JobState::Failed;
        job.steps[1].state = StepState::Failed { error: "couldn't remove".into(), holder: Some("in use by Code.exe (pid 4312)".into()), next: "Close it, then retry".into() };
        job.steps[1].folder = Some("D:/work/shop.feature-login".into());
        app.on_daemon(DaemonMsg::Jobs { jobs: vec![job] });
        let s = screen(&app, 100, 20);
        assert!(s.contains("in use by Code.exe (pid 4312). Close it, then retry."), "{s}");
        assert!(s.contains("retry") && s.contains("skip this step") && s.contains("open the folder"), "{s}");
        app.on_key(Key::plain(KeyCode::Esc));
        let s = screen(&app, 100, 20);
        assert!(s.contains("delete failed · y"), "{s}");
    }

    #[test]
    fn board_events_draw_as_a_list_a_form_and_a_mark_on_the_column() {
        use tasktrail_client::mouse::Mouse;
        use tasktrail_core::settings::{MoveAction, MoveEvent};
        let mut p = project_without_todo(ProjectMeta {
            id: "p".into(),
            name: "my-repo".into(),
            repo_path: "/r".into(),
            origin: None,
            created_at: 0,
            settings: Default::default(),
            last_prefix: None,
            last_source: None,
            last_env: None, worktree_tags: Default::default(),
        });
        p.meta.settings.move_events = vec![MoveEvent { from: "review".into(), to: "ready".into(), action: MoveAction::RemoveBranch, ..Default::default() }];
        let mut app = App::new(Some("/r".into()), None);
        app.on_daemon(DaemonMsg::ProjectOpened { project: ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards: vec![] } });
        let s = screen(&app, 160, 12);
        assert!(s.contains("Ready to merge ⚡"), "{s}");
        assert!(!s.contains("Review ⚡"), "{s}");

        app.on_key(Key::plain(KeyCode::Char('s')));
        app.settings.tab = Tab::Events;
        app.settings.row = 0;
        let (s, hits) = drawn(&app, 120, 20);
        assert!(s.contains("Board events") && s.contains("[x] Review → Ready to merge   remove the branch and its worktree"), "{s}");
        assert!(s.contains("+ add an event"), "{s}");
        let (x, y) = find(&s, "[x] Review");
        assert_eq!(hits.at(x, y).map(|(_, t)| t), Some(Target::Field { index: 0, step: 0 }));
        // A click on the box switches it off.
        assert!(!app.on_mouse(Mouse::click(Target::Field { index: 0, step: 0 })).is_empty());
        assert!(screen(&app, 120, 20).contains("[ ] Review"));

        // The form: choices, and "even if not merged" for the branch.
        app.on_key(Key::plain(KeyCode::Enter));
        let (s, hits) = drawn(&app, 120, 20);
        for text in ["Change the board event", "‹ Review ›", "‹ Ready to merge ›", "‹ remove the branch and its worktree ›", "[ ] no: keep a branch"] {
            assert!(s.contains(text), "{text:?}\n{s}");
        }
        let (x, y) = find(&s, "‹ Review ›");
        assert_eq!(hits.at(x, y).map(|(_, t)| t), Some(Target::Field { index: 0, step: -1 }));
        // The → arrow of "to" steps the board.
        let (x, y) = find(&s, "‹ Ready to merge ›");
        app.on_mouse(Mouse::click(hits.at(x + 17, y).map(|(_, t)| t).unwrap()));
        assert!(!screen(&app, 120, 20).contains("‹ Ready to merge ›"));
    }

    /// The settings screen with the default rules, an agent of the user's, and settings.
    fn settings_with_agents(own: &[&str]) -> App {
        use tasktrail_core::rules::{CustomAgent, RulesFile};
        let mut app = App::new(Some("/r".into()), None);
        app.on_key(Key::plain(KeyCode::Char('s')));
        app.on_daemon(DaemonMsg::Config { settings: Default::default(), groups: Default::default() });
        let agents = own.iter().map(|n| CustomAgent::new(n, "review")).collect();
        app.on_daemon(DaemonMsg::Rules(Box::new(tasktrail_proto::RulesView { global: RulesFile { agents, ..RulesFile::defaults() }, ..Default::default() })));
        app
    }

    #[test]
    fn the_links_tab_draws_an_arrow_each_way_that_clicks() {
        use tasktrail_client::mouse::Mouse;
        let mut app = settings_with_agents(&["Security"]);
        app.settings.tab = Tab::Links;
        app.settings.row = 0;
        app.on_key(Key::plain(KeyCode::Char('r')));
        let (s, hits) = drawn(&app, 120, 30);
        for text in ["│   Worker   │", "│ Planner  │", "│ Reviewer │", "│ Security │", "off", "▶", "◀", "‹ 3 ›", "No agent may ask another yet."] {
            assert!(s.contains(text), "{text:?}:\n{s}");
        }
        // The arrow to Security starts on its box's first line, the one back on the last.
        let (_, y) = find(&s, "│ Security │");
        let (x, _) = find(&s, "▶");
        let out = hits.at(x, y - 1).map(|(_, t)| t).unwrap();
        assert_eq!((out, hits.at(x, y + 1).map(|(_, t)| t)), (Target::Field { index: 4, step: 0 }, Some(Target::Field { index: 5, step: 0 })));
        app.on_mouse(Mouse::click(out));
        let s = screen(&app, 120, 30);
        assert!(s.contains(" may ask ") && s.contains("On now: Worker → Security"), "{s}");

        // More agents than fit: the selected one is shown, on a small screen too.
        let mut app = settings_with_agents(&["A1", "A2", "A3", "A4", "A5"]);
        app.settings.tab = Tab::Links;
        app.settings.row = 13;
        let s = screen(&app, 80, 24);
        assert!(s.contains("│    A5    │") && s.contains("of 7 agents"), "{s}");
        for (w, h) in [(20, 8), (40, 12), (1, 1)] {
            screen(&app, w, h);
        }
    }

    #[test]
    fn the_access_table_draws_a_checkbox_for_each_action() {
        use tasktrail_client::mouse::Mouse;
        use tasktrail_core::access::{Access, Act, Allow, Mode};
        let mut app = settings_with_agents(&[]);
        app.settings.tab = Tab::Rules;
        app.on_key(Key::plain(KeyCode::Char('r')));
        let access = Access { mode: Mode::Listed, allow: vec![Allow { path: "docs/api.md".into(), can: vec![Act::Read] }], commands: vec!["npm test *".into()], ..Default::default() };
        app.rules.as_mut().unwrap().global.worker.access = Some(access);
        let (s, hits) = drawn(&app, 120, 40);
        for text in [
            "The Worker can only: read docs/api.md; run npm test *. It can't change any file yet.",
            "‹ nothing, except what I allow ›",
            "read     change   create   delete",
            "docs/api.md                 ‹ read only ›        [x]      [ ]      [ ]      [ ]",
            "npm test *                  may run",
            "+ add a file or folder",
            "PERMISSIONS BESIDE THE LIST",
        ] {
            assert!(s.contains(text), "{text:?}:\n{s}");
        }
        assert!(!s.contains("Can change files in"), "{s}");
        // The box under "create".
        let (x, y) = find(&s, "create");
        app.on_mouse(Mouse::click(hits.at(x, y + 1).map(|(_, t)| t).unwrap()));
        let (s, hits) = drawn(&app, 120, 40);
        assert!(s.contains("‹ read, create ›     [x]      [ ]      [x]      [ ]"), "{s}");
        // The › arrow: all of it.
        let (x, y) = find(&s, "‹ read, create ›");
        app.on_mouse(Mouse::click(hits.at(x + 15, y).map(|(_, t)| t).unwrap()));
        assert!(screen(&app, 120, 40).contains("‹ read and write ›   [x]      [x]      [x]      [x]"));

        // Everything but a file: no permissions to set, and no checkboxes.
        let access = Access { mode: Mode::Everything, read_only: vec!["docs".into()], block: vec!["secret.txt".into()], ..Default::default() };
        app.rules.as_mut().unwrap().global.worker.access = Some(access);
        let s = screen(&app, 120, 40);
        for text in ["‹ everything, except what I limit ›", "docs                        ‹ read only ›", "secret.txt                  ‹ no access ›", "The Worker can do everything but push. Its limits: never touch secret.txt; only read docs."] {
            assert!(s.contains(text), "{text:?}:\n{s}");
        }
        assert!(!s.contains("PERMISSIONS") && !s.contains("[x]      "), "{s}");
        for (w, h) in [(60, 20), (30, 8), (1, 1)] {
            screen(&app, w, h);
        }
    }

    #[test]
    fn the_rules_tab_draws_checkboxes_and_choices_that_click() {
        use tasktrail_client::mouse::Mouse;
        use tasktrail_core::rules::RulesFile;
        let p = project_without_todo(ProjectMeta {
            id: "p".into(),
            name: "my-repo".into(),
            repo_path: "/r".into(),
            origin: None,
            created_at: 0,
            settings: Default::default(),
            last_prefix: None,
            last_source: None,
            last_env: None, worktree_tags: Default::default(),
        });
        let mut app = App::new(Some("/r".into()), None);
        app.on_daemon(DaemonMsg::ProjectOpened { project: ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards: vec![] } });
        app.on_key(Key::plain(KeyCode::Char('s')));
        app.on_daemon(DaemonMsg::Rules(Box::new(tasktrail_proto::RulesView {
            global: RulesFile::defaults(),
            global_path: "/d/rules.toml".into(),
            project: Some("p".into()),
            project_path: Some("/d/projects/p/rules.toml".into()),
            ..Default::default()
        })));
        app.settings.tab = Tab::Rules;
        app.on_key(Key::plain(KeyCode::Char('r')));
        let (s, hits) = drawn(&app, 120, 40);
        for text in [
            "WHERE IT WORKS",
            "EXTRA INSTRUCTIONS",
            "PERMISSIONS",
            "CARD MOVES",
            "WORK ON CARDS",
            "‹ only looks ›",
            "ACCESS",
            "It may do                   ‹ by the permissions below ›",
            "+ add a file or folder",
            "The Worker can change its worktree, run any command, commit,",
            "Can change files in         ‹ its task's worktree ›",
            "Can use git to              ‹ look and commit ›",
            "[x] Can read secret files",
            "[x] When the Reviewer sends a task back, the Worker starts again by itself, up to 3 rounds",
            "[ ] Can send the card back to Planning with notes",
        ] {
            assert!(s.contains(text), "{text:?}:\n{s}");
        }
        let at = |text: &str| {
            let (x, y) = find(&s, text);
            hits.at(x, y).map(|(_, t)| t)
        };
        assert_eq!(at(" Reviewer "), Some(Target::Agent(2)));
        assert_eq!(at(" + agent "), Some(Target::Key(Key::plain(KeyCode::Char('a')))));
        let (x, y) = find(&s, " + agent ");
        let chips = s.lines().nth(y as usize).unwrap();
        let scope = chips.find(" This project ").map(|i| chips[..i].chars().count() as u16).unwrap();
        assert!(scope > x, "{s}");
        assert_eq!(hits.at(scope, y).map(|(_, t)| t), Some(Target::Key(Key::plain(KeyCode::Char('g')))));
        let rows = app.rules_rows();
        let git = rows.iter().position(|r| r.help().contains("No agent ever pushes")).unwrap();
        let web = rows.iter().position(|r| r.help().contains("only from the code and the card")).unwrap();
        assert_eq!(at("‹ look and commit ›"), Some(Target::Field { index: git, step: -1 }));
        let (x, y) = find(&s, "‹ look and commit ›");
        assert_eq!(hits.at(x + 18, y).map(|(_, t)| t), Some(Target::Field { index: git, step: 1 }), "the › arrow");
        assert_eq!(at("[x] Can use the web"), Some(Target::Field { index: web, step: 0 }));
        // Clicking the › arrow steps Git on, as → does.
        let effects = app.on_mouse(Mouse::click(Target::Field { index: git, step: 1 }));
        assert!(!effects.is_empty());
        let s = screen(&app, 120, 40);
        assert!(s.contains("‹ commit, merge and rebase ›"));
    }

    #[test]
    fn draws_the_board_dialogs_and_the_card() {
        let mut p = project_without_todo(ProjectMeta {
            id: "p".into(),
            name: "my-repo".into(),
            repo_path: "/r".into(),
            origin: None,
            created_at: 0,
            settings: Default::default(),
            last_prefix: None,
            last_source: None,
            last_env: None, worktree_tags: Default::default(),
        });
        p.add_destination("financfy-dev", Stage::Dev).unwrap();
        p.create_card("Report export", 0).unwrap();
        // The newest card is first in its column: this one is selected.
        let c = p.create_card("Login page", 0).unwrap();
        let mut app = App::new(Some("/r".into()), None);
        app.on_daemon(DaemonMsg::ProjectOpened {
            project: ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards: p.cards.values().cloned().collect() },
        });
        let s = screen(&app, 160, 12);
        assert!(s.contains("1. Planning") && s.contains("2. Work in Progress") && s.contains("3. Review") && s.contains("4. Ready to merge") && s.contains("5. financfy-dev dev"), "{s}");
        // A tile: the id on its first line, the title under it.
        let (x, y) = find(&s, &c.id);
        assert_eq!(find(&s, "Login page"), (x, y + 1), "{s}");

        // Narrow window: the board scrolls to keep the selected column on screen.
        for _ in 0..4 {
            app.on_key(Key::plain(KeyCode::Right));
        }
        let s = screen(&app, 30, 12);
        assert!(s.contains("financfy-dev") && !s.contains("Planning"));

        app.on_key(Key::plain(KeyCode::Char('n')));
        let s = screen(&app, 100, 20);
        assert!(s.contains("New local task") && s.contains("Story"));
        app.on_key(Key::plain(KeyCode::Esc));

        app.on_key(Key::plain(KeyCode::Char('?')));
        assert!(screen(&app, 100, 24).contains("Start here"));
        app.on_key(Key::plain(KeyCode::Esc));

        app.on_key(Key::plain(KeyCode::Home));
        for _ in 0..4 {
            app.on_key(Key::plain(KeyCode::Left));
        }
        app.on_key(Key::plain(KeyCode::Enter));
        let card = p.cards[&c.id].clone();
        app.on_daemon(DaemonMsg::CardDetail { project: "p".into(), card, story: "As a user I log in.".into(), plan: None, timeline: vec![], reports: vec![] });
        let s = screen(&app, 100, 12);
        assert!(s.contains("As a user I log in.") && s.contains("on Planning"), "{s}");
    }

    #[test]
    fn the_time_panel_is_on_the_right_when_wide_and_at_the_top_when_narrow() {
        // PLAN-29, 29.8: the task's time beside the card from 100 columns, above it below that.
        let mut p = project_without_todo(ProjectMeta {
            id: "p".into(),
            name: "my-repo".into(),
            repo_path: "/r".into(),
            origin: None,
            created_at: 0,
            settings: Default::default(),
            last_prefix: None,
            last_source: None,
            last_env: None, worktree_tags: Default::default(),
        });
        let c = p.create_card("Export orders", 0).unwrap();
        let now = tasktrail_core::model::now();
        {
            let card = p.cards.get_mut(&c.id).unwrap();
            card.started_at = Some(now - 4 * 3600);
            card.size = Some(tasktrail_core::tasktime::SizeSet { size: tasktrail_core::tasktime::TaskSize::L, by: "you".into(), why: String::new() });
        }
        let mut app = App::new(Some("/r".into()), None);
        app.on_daemon(DaemonMsg::ProjectOpened {
            project: ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards: p.cards.values().cloned().collect() },
        });
        app.on_key(Key::plain(KeyCode::Home));
        for _ in 0..4 {
            app.on_key(Key::plain(KeyCode::Left));
        }
        app.on_key(Key::plain(KeyCode::Enter));
        let card = p.cards[&c.id].clone();
        app.on_daemon(DaemonMsg::CardDetail { project: "p".into(), card, story: "Orders as CSV.".into(), plan: None, timeline: vec![], reports: vec![] });

        let wide = screen(&app, 100, 24);
        if std::env::var("SHOW_SCREEN").is_ok() {
            println!("{wide}");
        }
        let (x, y) = find(&wide, "Time  z size · b buffer");
        assert!(x >= 70, "the panel is the right 30 columns: {x}\n{wide}");
        assert_eq!(find(&wide, " on Planning").1, y + 1, "level with the card's heading: {wide}");
        for text in ["Span", "4 h", "L · by you", "Buffer", "Total", "To log"] {
            assert!(find(&wide, text).0 >= 70, "{text}\n{wide}");
        }

        let narrow = screen(&app, 80, 30);
        if std::env::var("SHOW_SCREEN").is_ok() {
            println!("{narrow}");
        }
        let (x, y) = find(&narrow, "Time  z size · b buffer");
        assert!(x < 3 && y < find(&narrow, "Story").1, "the panel is above the story: {x},{y}\n{narrow}");
        assert!(narrow.contains("L · by you") && narrow.contains("To log"), "{narrow}");
    }

    #[test]
    fn a_selection_in_the_task_view_is_drawn_reversed_and_copied_as_shown() {
        // PLAN-29, 29.4: a drag in the text selects; the copy has no indent and joins wraps.
        let mut p = project_without_todo(ProjectMeta {
            id: "p".into(),
            name: "my-repo".into(),
            repo_path: "/r".into(),
            origin: None,
            created_at: 0,
            settings: Default::default(),
            last_prefix: None,
            last_source: None,
            last_env: None, worktree_tags: Default::default(),
        });
        let c = p.create_card("Export orders", 0).unwrap();
        let mut app = App::new(Some("/r".into()), None);
        app.on_daemon(DaemonMsg::ProjectOpened {
            project: ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards: p.cards.values().cloned().collect() },
        });
        app.on_key(Key::plain(KeyCode::Home));
        for _ in 0..4 {
            app.on_key(Key::plain(KeyCode::Left));
        }
        app.on_key(Key::plain(KeyCode::Enter));
        let story = "As a shop owner I want the orders as a CSV file so that I can open them in a sheet.";
        app.on_daemon(DaemonMsg::CardDetail { project: "p".into(), card: p.cards[&c.id].clone(), story: story.into(), plan: None, timeline: vec![], reports: vec![] });
        let s = screen(&app, 80, 30);
        let (x, y) = find(&s, "As a shop owner");
        let main = main_area(Rect::new(0, 0, 80, 30));
        // The time panel is at the top at 80 columns, so find the story's row in the text.
        let row = (y - main.y) as i16;
        use tasktrail_client::mouse::{Mouse, MouseKind, Target};
        app.on_mouse(Mouse::click(Target::Text { row, col: x }));
        app.on_mouse(Mouse::new(MouseKind::Drag, Target::Text { row: row + 1, col: 5 }));
        let mut term = Terminal::new(TestBackend::new(80, 30)).unwrap();
        term.draw(|f| {
            draw(f, &app);
        })
        .unwrap();
        let buf = term.backend().buffer();
        assert!(buf[(x, y)].modifier.contains(Modifier::REVERSED), "the start is selected");
        assert!(buf[(2, y + 1)].modifier.contains(Modifier::REVERSED), "and the wrapped row");
        assert!(!buf[(x, y + 2)].modifier.contains(Modifier::REVERSED), "not past the end");
        let fx = app.on_key(Key::plain(KeyCode::Char('y')));
        let copied = fx.iter().find_map(|e| if let tasktrail_client::app::Effect::Copy(t) = e { Some(t.clone()) } else { None }).unwrap();
        assert!(story.starts_with(&copied) && copied.len() > 70 && !copied.contains('\n'), "{copied:?}");
        // Y copies the story's Markdown.
        app.on_key(Key::plain(KeyCode::Char('s')));
        let fx = app.on_key(Key::plain(KeyCode::Char('Y')));
        assert!(fx.iter().any(|e| matches!(e, tasktrail_client::app::Effect::Copy(t) if t == story)), "{fx:?}");
    }

    #[test]
    fn a_minimized_column_is_a_thin_strip_with_its_name_down_it() {
        let mut p = project_without_todo(ProjectMeta {
            id: "p".into(),
            name: "my-repo".into(),
            repo_path: "/r".into(),
            origin: None,
            created_at: 0,
            settings: Default::default(),
            last_prefix: None,
            last_source: None,
            last_env: None, worktree_tags: Default::default(),
        });
        p.add_destination("develop", Stage::Dev).unwrap();
        p.create_card("Login page", 0).unwrap();
        p.set_minimized("wip", true).unwrap();
        p.set_minimized("review", true).unwrap();
        p.set_minimized("ready", true).unwrap();
        let mut app = App::new(Some("/r".into()), None);
        app.on_daemon(DaemonMsg::ProjectOpened {
            project: ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards: p.cards.values().cloned().collect() },
        });
        // Five columns at full width don't fit in 60; with three minimized they do.
        let s = screen(&app, 60, 26);
        if std::env::var("SHOW_SCREEN").is_ok() {
            println!("{s}");
        }
        assert!(s.contains("Login page") && s.contains("develop") && !s.contains("Work in Progress"), "{s}");
        // The strips' middles, left to right.
        let strip = s.lines().nth(1).and_then(|l| l.find("╭─╮")).map(|b| s.lines().nth(1).unwrap()[..b].chars().count() + 1).unwrap();
        let down = |x: usize| -> String { s.lines().skip(2).filter_map(|l| l.chars().nth(x)).collect() };
        assert!(down(strip).contains("Work") && down(strip).contains("Progress"), "the name reads down the strip: {:?}\n{s}", down(strip));
        assert!(down(strip + 3).contains("Review"), "{s}");
    }

    #[test]
    fn shows_how_to_add_a_column_and_what_empty_columns_are_for() {
        let mut p = project_without_todo(ProjectMeta {
            id: "p".into(),
            name: "my-repo".into(),
            repo_path: "/r".into(),
            origin: None,
            created_at: 0,
            settings: Default::default(),
            last_prefix: None,
            last_source: None,
            last_env: None, worktree_tags: Default::default(),
        });
        p.add_destination("develop", Stage::Dev).unwrap();
        p.create_card("Login page", 0).unwrap();
        let mut app = App::new(Some("/r".into()), None);
        app.on_daemon(DaemonMsg::ProjectOpened {
            project: ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards: p.cards.values().cloned().collect() },
        });
        let s = screen(&app, 140, 16);
        if std::env::var("SHOW_SCREEN").is_ok() {
            println!("{s}");
        }
        assert!(s.contains("+ add column") && s.contains("Nothing in progress") && s.contains("Nothing merged into"), "{s}");
        assert!(!s.contains(" b  add column"), "the footer keeps to the essentials: {s}");
        assert!(s.contains("◆ TaskTrail") && s.contains("1 task"), "{s}");
        assert!(s.contains(&format!("◆ TaskTrail v{} │", tasktrail_core::version_number())), "{s}");
        // Too narrow for every column: no add slot, the footer still says how.
        assert!(!screen(&app, 70, 16).contains("+ add column"));

        app.on_key(Key::plain(KeyCode::Char('+')));
        assert!(screen(&app, 140, 24).contains("Reading the branches"));
        let entry = |name: &str| tasktrail_proto::BranchEntry { name: name.into(), remote_only: false, worktree: None, in_primary: name == "main", card: None };
        let list = tasktrail_proto::BranchList {
            branches: vec![entry("main"), entry("staging"), entry("feature/dev@login")],
            environments: vec![],
            sources: vec![],
            primary_branch: None,
            destinations: vec![],
        };
        app.on_daemon(DaemonMsg::RepoBranches { project: "p".into(), list });
        let s = screen(&app, 140, 24);
        if std::env::var("SHOW_SCREEN").is_ok() {
            println!("{s}");
        }
        assert!(s.contains("Branch column") && s.contains("Regular column") && s.contains("feature/dev@login") && s.contains("checked out"), "{s}");
        assert!(!s.contains("production"), "no stage to pick: {s}");
        app.on_key(Key::plain(KeyCode::Tab));
        let s = screen(&app, 140, 24);
        if std::env::var("SHOW_SCREEN").is_ok() {
            println!("{s}");
        }
        assert!(s.contains("e.g. Review") && !s.contains("feature/dev@login"), "{s}");
        app.on_key(Key::plain(KeyCode::Esc));

        // The help is grouped and scrolls in a short window.
        app.on_key(Key::plain(KeyCode::Char('?')));
        let s = screen(&app, 120, 20);
        if std::env::var("SHOW_SCREEN").is_ok() {
            println!("{s}");
        }
        assert!(s.contains("Start here") && !s.contains("VivaOS"), "{s}");
        for _ in 0..300 {
            app.on_key(Key::plain(KeyCode::Down));
        }
        assert!(screen(&app, 120, 20).contains("make the local task a VivaOS story"));
        app.on_key(Key::plain(KeyCode::Esc));
        assert!(app.dialog.is_none());
    }

    #[test]
    fn draws_the_workspace_dialog_and_section() {
        let meta = ProjectMeta {
            id: "p".into(),
            name: "my-repo".into(),
            repo_path: "/r".into(),
            origin: None,
            created_at: 0,
            settings: Default::default(),
            last_prefix: Some("fix".into()),
            last_source: None,
            last_env: None, worktree_tags: Default::default(),
        };
        let mut p = project_without_todo(meta);
        let c = p.create_card("Login page", 0).unwrap();
        let mut app = App::new(Some("/r".into()), None);
        app.on_daemon(DaemonMsg::ProjectOpened {
            project: ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards: p.cards.values().cloned().collect() },
        });
        app.on_key(Key::plain(KeyCode::Char('w')));
        assert!(screen(&app, 100, 24).contains("Reading the branches"));
        let entry = |name: &str, in_primary: bool| tasktrail_proto::BranchEntry {
            name: name.into(),
            remote_only: false,
            worktree: None,
            in_primary,
            card: None,
        };
        let list = tasktrail_proto::BranchList {
            branches: vec![entry("main", true), entry("develop", false)],
            environments: vec!["dev".into()],
            sources: vec!["develop".into(), "main".into()],
            primary_branch: Some("main".into()),
            destinations: vec![],
        };
        app.on_daemon(DaemonMsg::Branches { project: "p".into(), card: c.id.clone(), list });
        let s = screen(&app, 100, 24);
        let branch = format!("fix/dev@{}", c.code().to_lowercase());
        assert!(s.contains("New branch") && s.contains("develop") && s.contains(&format!("Creates {branch} from develop")), "{s}");
        assert!(s.contains("main  your checkout") && s.contains(&branch) && s.contains("‹ dev ›") && s.contains("c then starts the Worker"), "{s}");
        // Every section is in view, and the marker shows the one the keys are in.
        assert!(s.contains("▸ Start from") && s.contains("  Environment") && s.contains("  Prefix"), "{s}");
        app.on_key(Key::plain(KeyCode::Tab));
        let s = screen(&app, 100, 24);
        assert!(s.contains("▸ Environment") && !s.contains("▸ Start from") && s.contains("choose the environment"), "{s}");
        app.on_key(Key::plain(KeyCode::Tab));
        let s = screen(&app, 100, 24);
        assert!(s.contains("▸ Prefix") && s.contains("fix▏"), "{s}");
        // On to the tabs, the next one, and into its list.
        app.on_key(Key::plain(KeyCode::Tab));
        app.on_key(Key::plain(KeyCode::Right));
        assert!(screen(&app, 100, 24).contains("‹Existing branch›"));
        app.on_key(Key::plain(KeyCode::Enter));
        app.on_key(Key::plain(KeyCode::Enter));
        let s = screen(&app, 100, 24);
        assert!(s.contains("your checkout") && s.contains("your own checkout"), "{s}");
        app.on_key(Key::plain(KeyCode::Esc));
        // Another card's worktree to share (PLAN.md, 23.6): a third tab.
        app.on_key(Key::plain(KeyCode::Char('w')));
        if let Some(Dialog::Work(f)) = app.dialog.as_mut() {
            f.shares = vec![tasktrail_client::work::ShareOption { card: "TT-9".into(), code: "TT-9".into(), title: "Reports".into(), branch: "feature/dev@tt-9".into(), with: vec!["TT-8".into()] }];
            f.tab = tasktrail_client::work::WorkTab::Share;
        }
        let s = screen(&app, 120, 24);
        assert!(s.contains("Share a card's worktree") && s.contains("TT-9 Reports  feature/dev@tt-9  also TT-8") && s.contains("one agent works there at a time"), "{s}");
        app.on_key(Key::plain(KeyCode::Esc));

        let ws = tasktrail_proto::Workspace {
            branch: "fix/dev@login-page".into(),
            worktree: "D:/code/my-repo.fix-dev-login-page".into(),
            origin: tasktrail_proto::WorkspaceOrigin::NewFromSource { source: "develop".into() },
            fork_point: Some(tasktrail_proto::ForkPoint { branch: "develop".into(), commit: "0123456789abcdef".into() }),
            env: Some("dev".into()),
            port: Some(20210),
            domain: None,
            host: None,
            host_unlisted: false,
            provider: Default::default(),
            installed: false,
            in_primary: false,
            created: false,
            missing: false,
            deps: None,
        };
        let card = p.set_workspace(&c.id, Some(ws), 1).unwrap();
        app.on_daemon(DaemonMsg::CardChanged { project: "p".into(), card: card.clone() });
        app.on_key(Key::plain(KeyCode::Enter));
        app.on_daemon(DaemonMsg::CardDetail { project: "p".into(), card, story: String::new(), plan: None, timeline: vec![], reports: vec![] });
        let s = screen(&app, 100, 40);
        assert!(s.contains("fix/dev@login-page") && s.contains("develop at 0123456789") && s.contains("http://localhost:20210") && s.contains("stopped"), "{s}");
        assert!(s.contains("Agents") && s.contains("Planner") && s.contains("c n starts it") && !s.contains("(locked)"), "{s}");

        // A waiting Planner shows on the board row.
        app.on_daemon(DaemonMsg::SessionChanged {
            info: SessionInfo {
                id: "s9".into(),
                title: "p".into(),
                status: AgentStatus::WaitingForInput,
                last_event: Some("May I?".into()),
                agent_session_id: None,
                provider: None,
                card: Some(c.id.clone()),
                role: Some(AgentRole::Planner),
                project: Some("p".into()),
            },
        });
        assert!(screen(&app, 100, 40).contains("waiting for you · May I?"));
        app.on_key(Key::plain(KeyCode::Esc));
        let s = screen(&app, 180, 12);
        assert!(s.contains("◆ Planner needs you") && s.contains("needs your answer · c ↵ opens it"), "on the tile itself:\n{s}");

        // The running agent has a ■ beside it that stops it; the chip opens the agents.
        let (s, hits) = drawn(&app, 180, 12);
        let (x, y) = find(&s, "◆ Planner needs you  ■");
        let chip = hits.at(x + 3, y).map(|(_, t)| t);
        assert!(matches!(chip, Some(Target::CardKey { key, .. }) if key == Key::plain(KeyCode::Char('c'))), "{chip:?}\n{s}");
        let stop = hits.at(x + "◆ Planner needs you  ".chars().count() as u16, y).map(|(_, t)| t);
        assert!(matches!(stop, Some(Target::CardKey { key, .. }) if key == Key::plain(KeyCode::Char('Q'))), "{stop:?}\n{s}");
        app.on_key(Key::plain(KeyCode::Char('c')));
        let s = screen(&app, 140, 20);
        assert!(s.contains("▶ Planner · Claude · needs you · ↳ May I?") && s.contains("x  stop"), "{s}");
        app.on_key(Key::plain(KeyCode::Char('x')));
        assert!(screen(&app, 140, 20).contains("Stop the Planner on"), "the stop asks first");
    }

    #[test]
    fn draws_placements_and_the_progress_line() {
        let mut p = project_without_todo(ProjectMeta {
            id: "p".into(),
            name: "my-repo".into(),
            repo_path: "/r".into(),
            origin: None,
            created_at: 0,
            settings: Default::default(),
            last_prefix: None,
            last_source: None,
            last_env: None, worktree_tags: Default::default(),
        });
        p.add_destination("develop", Stage::Dev).unwrap();
        p.add_destination("main", Stage::Staging).unwrap();
        let c = p.create_card("Login page", 0).unwrap();
        let card = p.cards.get_mut(&c.id).unwrap();
        let placement = |branch: &str, state| tasktrail_proto::Placement {
            branch: branch.into(),
            state,
            at: 1,
            merge_worktree: Some("D:/merges/x".into()),
            base: None,
            newer_commits: false,
            picked: None,
        };
        card.placements.push(placement("develop", PlacementState::Pushed { commit: "abc".into() }));
        card.placements.push(placement("main", PlacementState::Conflicts { count: 2 }));
        let mut app = App::new(Some("/r".into()), None);
        app.on_daemon(DaemonMsg::ProjectOpened {
            project: ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards: p.cards.values().cloned().collect() },
        });
        let s = screen(&app, 200, 12);
        assert!(s.contains("⇡ pushed") && s.contains("⇄2 conflicts"), "{s}");
        app.on_key(Key::plain(KeyCode::Enter));
        let card = p.cards[&c.id].clone();
        app.on_daemon(DaemonMsg::CardDetail { project: "p".into(), card, story: String::new(), plan: None, timeline: vec![], reports: vec![] });
        let s = screen(&app, 120, 40);
        assert!(s.contains("dev ✓ develop → staging ⇄ main") && s.contains("conflicts (2)") && s.contains("R resolve"), "{s}");
    }

    /// An app with one card on Work in Progress, on `branch`, made from `source`
    /// (`None`: an existing branch whose fork point wasn't found).
    fn app_with_branch(branch: &str, source: Option<&str>) -> App {
        let mut p = project_without_todo(ProjectMeta {
            id: "p".into(),
            name: "my-repo".into(),
            repo_path: "/r".into(),
            origin: None,
            created_at: 0,
            settings: Default::default(),
            last_prefix: None,
            last_source: None,
            last_env: None, worktree_tags: Default::default(),
        });
        let c = p.create_card("Login", 0).unwrap();
        let ws = tasktrail_proto::Workspace {
            branch: branch.into(),
            worktree: "D:/x".into(),
            origin: match source {
                Some(s) => tasktrail_proto::WorkspaceOrigin::NewFromSource { source: s.into() },
                None => tasktrail_proto::WorkspaceOrigin::Existing,
            },
            fork_point: None,
            env: None,
            port: None,
            domain: None,
            host: None,
            host_unlisted: false,
            provider: Default::default(),
            installed: false,
            in_primary: false,
            created: true,
            missing: false,
            deps: None,
        };
        p.set_workspace(&c.id, Some(ws), 0).unwrap();
        p.move_card(&c.id, "wip", None, 1).unwrap();
        let mut app = App::new(Some("/r".into()), None);
        app.on_daemon(DaemonMsg::ProjectOpened {
            project: ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards: p.cards.values().cloned().collect() },
        });
        app
    }

    /// `app_with_branch`, with the card's VivaOS project set to `project`.
    fn app_with_project(project: &str, branch: Option<&str>) -> App {
        use tasktrail_proto::{TaskKind, Tracker};
        let mut p = project_without_todo(ProjectMeta {
            id: "p".into(),
            name: "my-repo".into(),
            repo_path: "/r".into(),
            origin: None,
            created_at: 0,
            settings: Default::default(),
            last_prefix: None,
            last_source: None,
            last_env: None, worktree_tags: Default::default(),
        });
        let t = Tracker { adapter: "vivaos".into(), code: "ST-0099".into(), project: project.into(), kind: TaskKind::Task, id: None, fetched_at: None };
        let c = p.create_card_with_id("NV-0A1B2C", "Login page", 0, Some(t)).unwrap();
        if let Some(branch) = branch {
            let ws = tasktrail_proto::Workspace {
                branch: branch.into(),
                worktree: "D:/x".into(),
                origin: tasktrail_proto::WorkspaceOrigin::NewFromSource { source: "financfy-dev".into() },
                fork_point: None,
                env: None,
                port: None,
                domain: None,
                host: None,
                host_unlisted: false,
                provider: Default::default(),
                installed: false,
                in_primary: false,
                created: true,
                missing: false,
                deps: None,
            };
            p.set_workspace(&c.id, Some(ws), 0).unwrap();
            p.move_card(&c.id, "wip", None, 1).unwrap();
        }
        let mut app = App::new(Some("/r".into()), None);
        app.on_daemon(DaemonMsg::ProjectOpened {
            project: ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards: p.cards.values().cloned().collect() },
        });
        app
    }

    #[test]
    fn the_project_line_comes_before_the_branch_lines_on_work_in_progress() {
        // PLAN-38: P:, then S:, then B:, each on its own row, also off To do and Planning.
        let app = app_with_project("Financfy", Some("feature/login"));
        let s = screen(&app, 170, 16);
        let rows: Vec<&str> = s.lines().collect();
        let title = rows.iter().position(|r| r.contains("Login page")).unwrap_or_else(|| panic!("{s}"));
        let proj = rows.iter().position(|r| r.contains("P: Financfy")).unwrap_or_else(|| panic!("no P: line\n{s}"));
        let src = rows.iter().position(|r| r.contains("S: financfy-dev")).unwrap_or_else(|| panic!("no S: line\n{s}"));
        let br = rows.iter().position(|r| r.contains("B: feature/login")).unwrap_or_else(|| panic!("no B: line\n{s}"));
        assert_eq!((proj, src, br), (title + 1, title + 2, title + 3), "{s}");
        // The B: line still opens the editor, a row lower than before.
        let (s, hits) = drawn(&app, 170, 16);
        let y = s.lines().position(|r| r.contains("B: feature/login")).unwrap() as u16;
        let x = s.lines().nth(y as usize).unwrap().chars().position(|c| c == 'B').unwrap() as u16;
        use tasktrail_client::mouse::Target;
        assert!(matches!(hits.at(x, y).map(|h| h.1), Some(Target::CardKey { key, .. }) if key == Key::plain(KeyCode::Char('v'))), "{s}");
        let yp = s.lines().position(|r| r.contains("P: Financfy")).unwrap() as u16;
        assert!(matches!(hits.at(x, yp).map(|h| h.1), Some(Target::Card { .. })), "the P: line only selects the card: {s}");
    }

    #[test]
    fn a_long_project_name_is_cut_and_keeps_its_label() {
        let app = app_with_project("Financfy Accounting and Inventory for Bangladesh 2026", None);
        let s = screen(&app, 70, 16);
        let p_row = s.lines().find(|r| r.contains("P: Financfy")).unwrap_or_else(|| panic!("{s}"));
        assert!(p_row.contains('…'), "{s}");
    }

    #[test]
    fn a_card_with_no_tracker_project_has_no_p_line() {
        let app = app_with_branch("feature/login", Some("financfy-dev"));
        let s = screen(&app, 170, 14);
        assert!(!s.contains("P: "), "{s}");
    }

    #[test]
    fn a_branch_with_no_known_source_shows_only_b() {
        let app = app_with_branch("feature/login", None);
        let s = screen(&app, 170, 14);
        assert!(s.contains("B: feature/login"), "{s}");
        assert!(!s.contains("S: "), "{s}");
        // The same name as the branch says nothing either.
        let app = app_with_branch("develop", Some("develop"));
        let s = screen(&app, 170, 14);
        assert!(s.contains("B: develop") && !s.contains("S: "), "{s}");
    }

    #[test]
    fn narrow_tiles_cut_the_branch_lines_and_keep_their_labels() {
        let app = app_with_branch("feature/a-really-long-branch-name-for-the-login-page", Some("release/financfy-dev-2026-q4"));
        let s = screen(&app, 70, 16);
        let s_row = s.lines().find(|r| r.contains("S: release")).unwrap_or_else(|| panic!("{s}"));
        let b_row = s.lines().find(|r| r.contains("B: feature/")).unwrap_or_else(|| panic!("{s}"));
        assert!(s_row.contains('…') && b_row.contains('…'), "{s}");
    }

    #[test]
    fn a_picked_card_has_one_tick_beside_its_code() {
        let mut app = app_with_branch("feature/login", Some("financfy-dev"));
        app.col = app.columns().iter().position(|c| !c.cards.is_empty()).unwrap();
        let code = app.columns()[app.col].cards[0].code.clone();
        app.on_key(Key::plain(KeyCode::Char('m')));
        let s = screen(&app, 170, 14);
        assert!(s.contains(&format!("✓ {code}")), "{s}");
        // The other tick is the column title's "✓ 1 picked", cut at this width.
        assert!(s.contains("✓ 1 pick") && s.matches('✓').count() == 2, "{s}");
    }

    #[test]
    fn a_click_on_the_b_line_opens_the_editor_on_work_in_progress() {
        let app = app_with_branch("feature/login", Some("financfy-dev"));
        let (s, hits) = drawn(&app, 170, 14);
        let y = s.lines().position(|r| r.contains("B: feature/login")).unwrap() as u16;
        let x = s.lines().nth(y as usize).unwrap().chars().position(|c| c == 'B').unwrap() as u16;
        use tasktrail_client::mouse::Target;
        assert!(matches!(hits.at(x, y).map(|h| h.1), Some(Target::CardKey { key, .. }) if key == Key::plain(KeyCode::Char('v'))), "{s}");
        let ys = s.lines().position(|r| r.contains("S: financfy-dev")).unwrap() as u16;
        assert!(matches!(hits.at(x, ys).map(|h| h.1), Some(Target::Card { .. })), "the S: line only selects the card: {s}");
    }

    #[test]
    fn a_ready_prompt_shows_on_the_tile_and_the_card() {
        let mut p = project_without_todo(ProjectMeta {
            id: "p".into(),
            name: "my-repo".into(),
            repo_path: "/r".into(),
            origin: None,
            created_at: 0,
            settings: Default::default(),
            last_prefix: None,
            last_source: None,
            last_env: None, worktree_tags: Default::default(),
        });
        let c = p.create_card("Login", 0).unwrap();
        let card = p.cards.get_mut(&c.id).unwrap();
        (card.instruction, card.template, card.prompt_ready) = (Some("Keep the API.".into()), Some("Story plan".into()), true);
        let mut app = App::new(Some("/r".into()), None);
        app.on_daemon(DaemonMsg::ProjectOpened {
            project: ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards: p.cards.values().cloned().collect() },
        });
        let settings = tasktrail_proto::GlobalSettings {
            templates: vec![tasktrail_proto::PromptTemplate { name: "Story plan".into(), text: "Plan it.".into(), kind: tasktrail_proto::TemplateKind::Story }],
            ..Default::default()
        };
        app.on_daemon(DaemonMsg::Config { settings, groups: Default::default() });
        let s = screen(&app, 110, 14);
        assert!(s.contains("● ready"), "{s}");

        app.on_key(Key::plain(KeyCode::Enter));
        app.on_daemon(DaemonMsg::CardDetail { project: "p".into(), card: p.cards[&c.id].clone(), story: "As a user I want to log in.".into(), plan: None, timeline: vec![], reports: vec![] });
        let s = screen(&app, 110, 40);
        assert!(s.contains("Prompt  ● ready") && s.contains("Keep the API.") && s.contains("Story plan") && s.contains("8 words"), "{s}");
    }

    #[test]
    fn a_queued_worker_and_the_priority_show_on_the_tile_and_the_card() {
        let mut p = project_without_todo(ProjectMeta {
            id: "p".into(),
            name: "my-repo".into(),
            repo_path: "/r".into(),
            origin: None,
            created_at: 0,
            settings: Default::default(),
            last_prefix: None,
            last_source: None,
            last_env: None, worktree_tags: Default::default(),
        });
        let c = p.create_card("Login", 0).unwrap();
        let card = p.cards.get_mut(&c.id).unwrap();
        card.stage = tasktrail_proto::CardStage::WorkInProgress;
        card.priority = tasktrail_proto::Priority::High;
        let mut app = App::new(Some("/r".into()), None);
        app.on_daemon(DaemonMsg::ProjectOpened {
            project: ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards: p.cards.values().cloned().collect() },
        });
        app.on_daemon(DaemonMsg::Queue {
            list: vec![tasktrail_proto::QueuedAgent { project: "p".into(), card: c.id.clone(), role: tasktrail_proto::AgentRole::Worker, position: 2 }],
        });
        let s = screen(&app, 140, 14);
        assert!(s.contains(&format!("{} ▲", c.id)) && s.contains("… W 2nd") && s.contains("waits for a slot · c"), "{s}");
        let s = screen(&app, 210, 14);
        assert!(s.contains("… Worker queued (2nd)") && s.contains("waits for a slot · c ↵ leaves the queue"), "{s}");

        app.on_key(Key::plain(KeyCode::Enter));
        app.on_daemon(DaemonMsg::CardDetail { project: "p".into(), card: p.cards[&c.id].clone(), story: "x".into(), plan: None, timeline: vec![], reports: vec![] });
        let s = screen(&app, 140, 40);
        assert!(s.contains("▲ high") && s.contains("queued (2nd): waits for a free slot") && s.contains("c ↵ leaves the queue"), "{s}");
        app.on_key(Key::plain(KeyCode::Char('c')));
        let s = screen(&app, 110, 40);
        assert!(s.contains(&format!("{}: agents", c.id)) && s.contains("Worker · Claude · queued (2nd)"), "{s}");
        app.on_key(Key::plain(KeyCode::Enter));
        let s = screen(&app, 110, 40);
        assert!(s.contains("2nd in the queue. Take it out?"), "{s}");
    }

    #[test]
    fn a_running_commit_and_log_shows_on_the_card() {
        let mut p = project_without_todo(ProjectMeta {
            id: "p".into(),
            name: "my-repo".into(),
            repo_path: "/r".into(),
            origin: None,
            created_at: 0,
            settings: Default::default(),
            last_prefix: None,
            last_source: None,
            last_env: None, worktree_tags: Default::default(),
        });
        let c = p.create_card("Login page", 0).unwrap();
        let mut app = App::new(Some("/r".into()), None);
        app.on_daemon(DaemonMsg::ProjectOpened {
            project: ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards: p.cards.values().cloned().collect() },
        });
        app.on_daemon(DaemonMsg::Config { settings: Default::default(), groups: Default::default() });
        let session = |id: &str, title: String, status: AgentStatus, role: Option<AgentRole>| SessionInfo {
            id: id.into(),
            title,
            status,
            last_event: None,
            agent_session_id: None,
            provider: None,
            card: Some(c.id.clone()),
            role,
            project: Some("p".into()),
        };
        // The agent is done: alone, the card says so.
        app.on_daemon(DaemonMsg::SessionChanged { info: session("s1", "p".into(), AgentStatus::Done, Some(AgentRole::Planner)) });
        let s = screen(&app, 180, 12);
        assert!(s.contains("✓ Planner done") && !s.contains("commit"), "{s}");
        // Commit & log runs: that is what the card does now, not "done".
        let title = format!("{}{} · Login page", c.id, tasktrail_proto::COMMIT_TITLE);
        app.on_daemon(DaemonMsg::SessionChanged { info: session("s2", title.clone(), AgentStatus::Working, None) });
        let s = screen(&app, 180, 12);
        // Said once, on the line below the title: no chip repeats it.
        assert!(s.matches("committing").count() == 1 && s.contains("committing (Commit & log)…") && !s.contains("Planner done"), "{s}");
        // It asks something: the card says it needs you.
        app.on_daemon(DaemonMsg::SessionChanged { info: session("s2", title.clone(), AgentStatus::WaitingForInput, None) });
        let s = screen(&app, 180, 12);
        assert!(s.matches("commit needs you").count() == 1 && s.contains("◆ commit needs you · a sessions"), "{s}");
        // The card view says it too.
        app.on_key(Key::plain(KeyCode::Enter));
        app.on_daemon(DaemonMsg::CardDetail { project: "p".into(), card: p.cards[&c.id].clone(), story: "x".into(), plan: None, timeline: vec![], reports: vec![] });
        let s = screen(&app, 140, 40);
        assert!(s.contains("Committing") && s.contains("Commit & log needs you: a opens the session list"), "{s}");
        app.on_key(Key::plain(KeyCode::Esc));
        // It ended: back to the agent's state.
        app.on_daemon(DaemonMsg::SessionChanged { info: session("s2", title, AgentStatus::Exited { code: 0 }, None) });
        let s = screen(&app, 180, 12);
        assert!(s.contains("✓ Planner done") && !s.contains("ommit"), "{s}");
    }

    #[test]
    fn tiles_show_their_own_status_and_the_run_panel() {
        use tasktrail_client::app::agents::AgentForm;
        let mut p = project_without_todo(ProjectMeta {
            id: "p".into(),
            name: "my-repo".into(),
            repo_path: "/r".into(),
            origin: None,
            created_at: 0,
            settings: tasktrail_core::settings::ProjectSettings { default_source: Some("main".into()), ..Default::default() },
            last_prefix: None,
            last_source: None,
            last_env: None, worktree_tags: Default::default(),
        });
        let c = p.create_card("Login page with a remember-me box and a forgotten password link", 0).unwrap();
        let mut app = App::new(Some("/r".into()), None);
        app.on_daemon(DaemonMsg::ProjectOpened {
            project: ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards: p.cards.values().cloned().collect() },
        });
        app.on_daemon(DaemonMsg::Config { settings: Default::default(), groups: Default::default() });

        // c: no agent has run yet, so the Planner starts at once; p opens the Run agent
        // panel to change what it runs with, with buttons that act as their keys.
        let effects = app.on_key(Key::plain(KeyCode::Char('c')));
        assert!(effects.iter().any(|e| matches!(e, tasktrail_client::app::Effect::Send(tasktrail_proto::ClientMsg::StartAgent { .. }))), "{effects:?}");
        // It has no worktree yet: the daemon makes it from the default source first.
        assert!(screen(&app, 110, 30).contains("making the worktree"));
        app.on_key(Key::plain(KeyCode::Char('p')));
        let (s, hits) = drawn(&app, 110, 30);
        assert!(s.contains("Run the Planner") && s.contains("‹ default (opus) ›") && s.contains("‹ default (its own) ›  low medium high") && s.contains("[instruction] [template] [story]"), "{s}");
        assert!(s.contains("1 Instruction") && s.contains("2 Template") && s.contains("3 Story") && s.contains("A template is optional"), "{s}");
        let (x, y) = find(&s, "▶ Run the Planner");
        assert_eq!(hits.at(x + 1, y).map(|(_, t)| t), Some(Target::Key(AgentForm::RUN)), "{s}");
        let (x, y) = find(&s, "New template");
        assert_eq!(hits.at(x, y).map(|(_, t)| t), Some(Target::Key(AgentForm::NEW_TEMPLATE)), "{s}");

        // The provider row: the choice, and which CLIs are installed.
        let found = |p: tasktrail_proto::Provider, ok: bool| tasktrail_proto::ProviderInfo {
            provider: p,
            version: None,
            problem: (!ok).then(|| "not installed: the `codex` command was not found".into()),
            models: vec![],
            labels: Default::default(),
            efforts: Default::default(),
        };
        use tasktrail_proto::Provider;
        app.on_daemon(DaemonMsg::Providers { list: vec![found(Provider::Claude, true), found(Provider::Opencode, true), found(Provider::Codex, false)] });
        let s = screen(&app, 110, 30);
        assert!(s.contains("‹ Claude ›  Claude ✓  opencode ✓  Codex ✗"), "{s}");
        // Clicking › on the provider moves to the next CLI.
        let (s, hits) = drawn(&app, 110, 30);
        let (x, y) = find(&s, "‹ Claude ›");
        app.on_mouse(tasktrail_client::mouse::Mouse::click(hits.at(x + 9, y).map(|(_, t)| t).unwrap()));
        app.on_mouse(tasktrail_client::mouse::Mouse::click(hits.at(x + 9, y).map(|(_, t)| t).unwrap()));
        let s = screen(&app, 110, 30);
        assert!(s.contains("‹ Codex ›") && s.contains("⚠ Codex is not installed"), "{s}");
        app.on_key(Key::plain(KeyCode::Right)); // back to Claude

        // Running: the tile says so; nothing in the status bar.
        app.on_key(Key::plain(KeyCode::Enter));
        let s = screen(&app, 110, 14);
        assert!(s.contains("making the worktree,") && s.contains("Login page with a"), "{s}");
        app.on_daemon(DaemonMsg::SessionChanged {
            info: SessionInfo {
                id: "s1".into(),
                title: "p".into(),
                status: AgentStatus::Working,
                last_event: Some("Read src/login.rs".into()),
                agent_session_id: None,
                provider: None,
                card: Some(c.id.clone()),
                role: Some(AgentRole::Planner),
                project: Some("p".into()),
            },
        });
        assert!(app.animating());
        let s = screen(&app, 140, 14);
        assert!(s.contains("↳ Read src/login.rs") && s.contains(" Planner") && !s.contains("starting the"), "{s}");

        // A VivaOS card being loaded is a tile of its own.
        app.fetching.push(tasktrail_client::board::PendingTile::import("ST-0050", "GRN filter"));
        let s = screen(&app, 170, 16);
        assert!(s.contains("ST-0050") && s.contains("loading") && s.contains("reading the story from VivaOS"), "{s}");
    }

    #[test]
    fn an_empty_to_do_draws_its_loading_tile() {
        // PLAN-29, 29.5: the tile shows before the first card lands.
        let p = ProjectState::new(ProjectMeta {
            id: "p".into(),
            name: "my-repo".into(),
            repo_path: "/r".into(),
            origin: None,
            created_at: 0,
            settings: Default::default(),
            last_prefix: None,
            last_source: None,
            last_env: None, worktree_tags: Default::default(),
        });
        let mut app = App::new(Some("/r".into()), None);
        app.on_daemon(DaemonMsg::ProjectOpened {
            project: tasktrail_proto::ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards: vec![] },
        });
        let s = screen(&app, 170, 16);
        assert!(s.contains("No tasks yet."), "{s}");
        app.fetching.push(tasktrail_client::board::PendingTile::import("ST-0050", "GRN filter"));
        let s = screen(&app, 170, 16);
        assert!(!s.contains("No tasks yet.") && s.contains("ST-0050") && s.contains("loading") && s.contains("0 +1"), "{s}");
        app.fetching.push(tasktrail_client::board::PendingTile {
            code: "new-1".into(),
            title: "Fix login".into(),
            kind: tasktrail_client::board::PendingKind::New,
        });
        let s = screen(&app, 170, 20);
        assert!(s.contains("new task") && s.contains("creating the task…") && s.contains("Fix login") && s.contains("0 +2"), "{s}");
    }

    #[test]
    fn a_card_sent_back_shows_its_round() {
        // PLAN-29, 29.9: the tile says which review round the card is in.
        let mut p = ProjectState::new(ProjectMeta {
            id: "p".into(),
            name: "my-repo".into(),
            repo_path: "/r".into(),
            origin: None,
            created_at: 0,
            settings: Default::default(),
            last_prefix: None,
            last_source: None,
            last_env: None, worktree_tags: Default::default(),
        });
        let c = p.create_card("Export orders", 0).unwrap();
        p.move_card(&c.id, tasktrail_core::model::WIP, None, 0).unwrap();
        p.cards.get_mut(&c.id).unwrap().review_rounds = 2;
        let mut app = App::new(Some("/r".into()), None);
        app.on_daemon(DaemonMsg::ProjectOpened {
            project: tasktrail_proto::ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards: p.cards.values().cloned().collect() },
        });
        let s = screen(&app, 170, 16);
        assert!(s.contains("↻ round 2/3"), "{s}");
    }

    #[test]
    fn a_card_open_in_vs_code_says_so_on_its_tile() {
        // PLAN-29, 29.7 C: the extension tells the daemon; the tile and card show it.
        let mut p = ProjectState::new(ProjectMeta {
            id: "p".into(),
            name: "my-repo".into(),
            repo_path: "/r".into(),
            origin: None,
            created_at: 0,
            settings: Default::default(),
            last_prefix: None,
            last_source: None,
            last_env: None, worktree_tags: Default::default(),
        });
        let c = p.create_card("Export orders", 0).unwrap();
        p.move_card(&c.id, tasktrail_core::model::WIP, None, 0).unwrap();
        p.cards.get_mut(&c.id).unwrap().editor = Some(tasktrail_core::model::EditorOpen { editor: "VS Code".into(), since: 0, focused_since: None, windows: 1 });
        let mut app = App::new(Some("/r".into()), None);
        app.on_daemon(DaemonMsg::ProjectOpened {
            project: tasktrail_proto::ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards: p.cards.values().cloned().collect() },
        });
        let s = screen(&app, 170, 16);
        assert!(s.contains("⌨ VS Code"), "{s}");
    }

    #[test]
    fn typed_instructions_wrap_at_the_box_edge() {
        let mut p = project_without_todo(ProjectMeta {
            id: "p".into(),
            name: "my-repo".into(),
            repo_path: "/r".into(),
            origin: None,
            created_at: 0,
            settings: Default::default(),
            last_prefix: None,
            last_source: None,
            last_env: None, worktree_tags: Default::default(),
        });
        p.create_card("Production stages", 0).unwrap();
        let mut app = App::new(Some("/r".into()), None);
        app.on_daemon(DaemonMsg::ProjectOpened {
            project: ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards: p.cards.values().cloned().collect() },
        });
        app.on_daemon(DaemonMsg::Config { settings: Default::default(), groups: Default::default() });
        app.on_key(Key::plain(KeyCode::Char('p')));
        let text = "Production stage is already implemented, this feature is an addition and upgrade to it. \
                    Current production stage features are inside Production operations on the sidebar.";
        for c in text.chars() {
            app.on_key(Key::plain(KeyCode::Char(c)));
        }
        let s = screen(&app, 80, 30);
        // Every word is on screen, over several rows: nothing runs past the edge.
        for word in ["Production", "upgrade", "sidebar."] {
            assert!(s.contains(word), "{word} missing:\n{s}");
        }
        let rows = s.lines().filter(|l| l.contains("stage")).count();
        assert!(rows >= 2, "the text wraps onto more rows:\n{s}");
        // ↑ moves up a row on screen, still in the same line of text.
        app.on_key(Key::plain(KeyCode::Up));
        app.on_key(Key::plain(KeyCode::Char('#')));
        let Some(tasktrail_client::app::Dialog::Agent(f)) = &app.dialog else { panic!() };
        let typed = f.instruction.text();
        assert!(!typed.contains('\n') && typed.contains('#') && !typed.ends_with('#'), "{typed}");
    }

    #[test]
    fn draws_the_project_switcher() {
        let p = project_without_todo(ProjectMeta {
            id: "p".into(),
            name: "financfy_frontend".into(),
            repo_path: "D:/financfy_frontend".into(),
            origin: None,
            created_at: 0,
            settings: Default::default(),
            last_prefix: None,
            last_source: None,
            last_env: None, worktree_tags: Default::default(),
        });
        let mut app = App::new(Some("/r".into()), None);
        app.on_daemon(DaemonMsg::ProjectOpened { project: ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards: vec![] } });
        app.on_key(Key::plain(KeyCode::Char('P')));
        assert!(screen(&app, 100, 20).contains("Reading the projects"));
        let entry = |id: &str, name: &str, running, waiting, exists| tasktrail_proto::ProjectEntry { id: id.into(), name: name.into(), repo_path: format!("D:/{name}"), exists, running, waiting };
        app.on_daemon(DaemonMsg::Projects { list: vec![entry("p", "financfy_frontend", 2, 0, true), entry("i", "inventory-frontend", 1, 1, true), entry("o", "old-app", 0, 0, false)] });
        let s = screen(&app, 120, 20);
        assert!(s.contains("1 financfy_frontend") && s.contains("open here") && s.contains("● 2 running"), "{s}");
        assert!(s.contains("2 inventory-frontend") && s.contains("? 1 waiting") && s.contains("folder gone"), "{s}");
    }

    #[test]
    fn draws_vivaos_codes_and_the_status_rule() {
        use tasktrail_proto::{Adapter, StatusRule, StatusRules, TaskKind, Tracker, Workflow};
        let mut p = project_without_todo(ProjectMeta {
            id: "p".into(),
            name: "my-repo".into(),
            repo_path: "/r".into(),
            origin: None,
            created_at: 0,
            settings: Default::default(),
            last_prefix: None,
            last_source: None,
            last_env: None, worktree_tags: Default::default(),
        });
        p.meta.settings.adapter = Adapter::Vivaos;
        p.add_destination("dev", Stage::Dev).unwrap();
        let t = Tracker { adapter: "vivaos".into(), code: "ST-0099".into(), project: "Financfy".into(), kind: TaskKind::Task, id: None, fetched_at: None };
        p.create_card_with_id("NV-0A1B2C", "Login page", 0, Some(t)).unwrap();
        let mut app = App::new(Some("/r".into()), None);
        app.on_daemon(DaemonMsg::ProjectOpened {
            project: ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards: p.cards.values().cloned().collect() },
        });
        let s = screen(&app, 120, 20);
        assert!(s.contains("ST-0099") && s.contains("Login page") && !s.contains("NV-0A1B2C"), "{s}");
        // The VivaOS project on a line of its own (PLAN-29 29.2, PLAN-38), after the title and
        // the next step the selected card shows.
        let rows: Vec<&str> = s.lines().collect();
        let title = rows.iter().position(|r| r.contains("Login page")).unwrap_or_else(|| panic!("{s}"));
        let proj = rows.iter().position(|r| r.contains("P: Financfy")).unwrap_or_else(|| panic!("no P: line\n{s}"));
        assert!(rows[title + 1].contains("c run Planner"), "{s}");
        assert_eq!(proj, title + 2, "{s}");
        assert!(!rows[title - 1].contains("Financfy"), "the code line no longer carries the project:\n{s}");

        app.col = 4;
        app.on_key(Key::plain(KeyCode::Char('S')));
        let mut rules = StatusRules { repo_key: Some("app".into()), projects: vec!["Financfy".into()], ..Default::default() };
        rules.workflow.insert("Financfy".into(), Workflow { task: vec!["Test ready-Dev".into()], issue: vec!["Closed".into()] });
        rules.rules.insert("dev".into(), StatusRule { project: "Financfy".into(), task: Some("Test ready-Dev".into()), on_push: true, ..Default::default() });
        app.on_daemon(DaemonMsg::StatusRules { project: "p".into(), rules });
        let s = screen(&app, 120, 24);
        assert!(s.contains("When work lands on dev") && s.contains("‹ Financfy ›") && s.contains("‹ Test ready-Dev ›"), "{s}");
        assert!(s.contains("‹ (leave it) ›") && s.contains("‹ yes ›") && s.contains("mainBranches.app.dev"), "{s}");

        // Finding a card: the Search button, then the headers found, each one a click.
        app.on_key(Key::plain(KeyCode::Esc));
        app.on_key(Key::plain(KeyCode::Char('i')));
        app.on_paste("login".into());
        let (s, hits) = drawn(&app, 120, 30);
        let (x, y) = find(&s, " Search ");
        assert_eq!(hits.at(x + 2, y).map(|(_, t)| t), Some(Target::Key(tasktrail_client::app::tracker::FetchForm::SEARCH)), "{s}");
        app.on_key(Key::plain(KeyCode::Enter));
        assert!(screen(&app, 120, 30).contains("Searching…"));
        let hit = |code: &str, title: &str| tasktrail_proto::CardHit { code: code.into(), title: title.into(), project: "Financfy".into(), status: "To Do".into(), missing: false, id: String::new() };
        app.on_daemon(DaemonMsg::SearchResults { project: "p".into(), query: "login".into(), result: Ok(vec![hit("ST-0099", "Login page"), hit("ST-0100", "Login form")]) });
        let (s, hits) = drawn(&app, 120, 30);
        assert!(s.contains("on the board") && s.contains("Financfy · To Do"), "{s}");
        let (x, y) = find(&s, "ST-0100");
        assert_eq!(hits.at(x, y).map(|(_, t)| t), Some(Target::Row(1)), "{s}");

        // A list of codes: a checklist, every row that can be imported ticked (PLAN-29, 29.2).
        app.on_key(Key::plain(KeyCode::Esc));
        app.on_key(Key::plain(KeyCode::Char('i')));
        app.on_paste("ST-0100, ST-0099, ST-0404".into());
        app.on_key(Key::plain(KeyCode::Enter));
        assert!(screen(&app, 120, 30).contains("Looking the codes up in VivaOS…"));
        let mut gone = hit("ST-0404", "");
        gone.missing = true;
        let codes: Vec<String> = ["ST-0100", "ST-0099", "ST-0404"].map(String::from).into();
        app.on_daemon(DaemonMsg::LookupResults { project: "p".into(), codes, result: Ok(vec![hit("ST-0100", "Login form"), hit("ST-0099", "Login page"), gone]) });
        let s = screen(&app, 120, 30);
        assert!(s.contains("[x] ST-0100") && s.contains("Login form") && s.contains("Financfy · To Do"), "{s}");
        assert!(s.contains("[ ] ST-0099") && s.contains("Financfy · on the board"), "{s}");
        assert!(s.contains("[ ] ST-0404") && s.contains("not found in VivaOS"), "{s}");
    }

    #[test]
    fn draws_the_merge_choice() {
        use tasktrail_proto::CommitLine;
        let mut p = project_without_todo(ProjectMeta {
            id: "p".into(),
            name: "my-repo".into(),
            repo_path: "/r".into(),
            origin: None,
            created_at: 0,
            settings: Default::default(),
            last_prefix: None,
            last_source: None,
            last_env: None, worktree_tags: Default::default(),
        });
        p.add_destination("main", Stage::Staging).unwrap();
        let c = p.create_card("Login page", 0).unwrap();
        let mut app = App::new(Some("/r".into()), None);
        app.on_daemon(DaemonMsg::ProjectOpened {
            project: ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards: p.cards.values().cloned().collect() },
        });
        let line = |h: &str, s: &str| CommitLine { hash: h.into(), subject: s.into() };
        app.on_daemon(DaemonMsg::MergeChoice {
            project: "p".into(),
            card: c.id.clone(),
            board: "dest:main".into(),
            branch: "main".into(),
            own: vec![line("aaaaaaaaaa", "#TT-1: login form")],
            other: vec![line("bbbbbbbbbb", "#TT-2: unapproved report")],
            sharing: vec![],
            needs: vec![],
        });
        let s = screen(&app, 120, 24);
        assert!(s.contains("would also bring 1 commit(s)") && s.contains("bbbbbbbb #TT-2: unapproved report"), "{s}");
        assert!(s.contains("1 Whole branch") && s.contains("▌2 Only the task's own 1 commit(s)"), "{s}");
        // A branch shared with another card (PLAN.md, 23.6): whole by default, and the
        // card its commits build on can come along.
        app.on_key(Key::plain(KeyCode::Esc));
        app.on_daemon(DaemonMsg::MergeChoice {
            project: "p".into(),
            card: c.id.clone(),
            board: "dest:main".into(),
            branch: "main".into(),
            own: vec![line("aaaaaaaaaa", "#TT-1: login form")],
            other: vec![line("bbbbbbbbbb", "#TT-2: report")],
            sharing: vec![tasktrail_proto::SharingCard { id: "TT-2".into(), code: "TT-2".into(), title: "Reports".into(), commits: 1 }],
            needs: vec!["TT-2".into()],
        });
        let s = screen(&app, 140, 30);
        assert!(s.contains("shares its branch with") && s.contains("TT-2 Reports (1 commit(s)) · its commits build on these"), "{s}");
        assert!(s.contains("▌1 Whole branch: 2 commit(s); TT-2 move with it"), "{s}");
        assert!(s.contains("3 The task's own commits and TT-2's"), "{s}");
    }

    #[test]
    fn draws_the_resolver_and_its_popups() {
        use tasktrail_proto::{ConflictSession, Placement};
        use tasktrail_resolver::conflict::parse;
        let mut p = project_without_todo(ProjectMeta {
            id: "p".into(),
            name: "my-repo".into(),
            repo_path: "/r".into(),
            origin: None,
            created_at: 0,
            settings: Default::default(),
            last_prefix: None,
            last_source: None,
            last_env: None, worktree_tags: Default::default(),
        });
        p.add_destination("main", Stage::Staging).unwrap();
        let c = p.create_card("Login page", 0).unwrap();
        p.cards.get_mut(&c.id).unwrap().placements.push(Placement {
            branch: "main".into(),
            state: PlacementState::Conflicts { count: 1 },
            at: 1,
            merge_worktree: Some("D:/m".into()),
            base: None,
            newer_commits: false,
            picked: None,
        });
        let mut app = App::new(Some("/r".into()), None);
        app.on_daemon(DaemonMsg::ProjectOpened {
            project: ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards: p.cards.values().cloned().collect() },
        });
        app.set_term_area(120, 30);
        let text = "fn a() {}\n<<<<<<< HEAD\nlet x = main();\n=======\nlet x = task();\nlet y = 2;\n>>>>>>> feat\n";
        let session = ConflictSession { dir: "D:/m".into(), task: "feature/login".into(), into: "main".into(), files: vec![parse("src/a.rs", text).unwrap()] };
        app.on_daemon(DaemonMsg::ResolverOpened { project: "p".into(), card: c.id.clone(), branch: "main".into(), session, saved: None });
        let s = screen(&app, 120, 32);
        assert!(s.contains("Resolve conflicts") && s.contains("merging feature/login into main") && s.contains("1 of 1 conflicts left"), "{s}");
        assert!(s.contains("Destination · main") && s.contains("Task · feature/login"), "{s}");
        assert!(s.contains("let x = main();") && s.contains("let x = task();") && s.contains("Conflict 1 ·"), "{s}");
        assert!(s.contains("not chosen yet"), "the result shows the open conflict: {s}");

        app.on_key(Key::plain(KeyCode::Char('2')));
        let s = screen(&app, 120, 32);
        assert!(s.contains("every conflict has a choice") && s.contains("✓ keeping this"), "{s}");
        assert!(!s.contains("not chosen yet"), "{s}");

        app.on_key(Key::plain(KeyCode::Char('v')));
        let s = screen(&app, 120, 32);
        assert!(s.contains("line by line (v)") && s.contains("right line (2)"), "{s}");

        app.on_key(Key::plain(KeyCode::Char('s')));
        assert!(screen(&app, 120, 32).contains("Commit the merge"));
        app.on_key(Key::plain(KeyCode::Esc));
        app.on_key(Key::plain(KeyCode::Char('c')));
        assert!(screen(&app, 120, 32).contains("Ask Claude to resolve the conflicts"));
    }

    #[test]
    fn settings_fit_narrow_windows_and_can_be_searched() {
        use tasktrail_client::mouse::Target;
        let meta = ProjectMeta { id: "p".into(), name: "Shop".into(), repo_path: "D:/shop".into(), origin: None, created_at: 0, settings: Default::default(), last_prefix: None, last_source: None, last_env: None, worktree_tags: Default::default() };
        let p = project_without_todo(meta);
        let mut app = App::new(Some("/r".into()), None);
        app.on_daemon(DaemonMsg::ProjectOpened { project: ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards: vec![] } });
        app.on_key(Key::plain(KeyCode::Char('s')));
        app.on_daemon(DaemonMsg::Config { settings: Default::default(), groups: Default::default() });
        app.settings.row = app.settings_fields(Tab::Project).iter().position(|f| f.path == "/worktree_agents").unwrap();

        let (s, hits) = drawn(&app, 80, 24);
        println!("{s}");
        for text in ["‹  This project: Shop  ›  [1/6]", "/ Search settings", "Agents and workflow", "Agents at once in one worktree", "Applies to Shop.", "0: all at once", "Related: Agents at once · All projects: 3"] {
            assert!(s.contains(text), "{text:?}:\n{s}");
        }
        // The wide window has every tab.
        assert!(screen(&app, 120, 30).contains("Board events"));

        // A click on a field, under its heading, selects that field.
        let y = s.lines().position(|l| l.contains("Review rounds")).unwrap() as u16;
        let row = hits.at(3, y).unwrap().1;
        assert_eq!(row, Target::Row(app.settings_fields(Tab::Project).iter().position(|f| f.path == "/review_rounds").unwrap()));
        // › goes to the next tab, and the search line opens search.
        let top = s.lines().position(|l| l.contains('›')).unwrap();
        let x = s.lines().nth(top).unwrap().chars().position(|c| c == '›').unwrap() as u16;
        assert_eq!(hits.at(x, top as u16).unwrap().1, Target::Tab(1));
        let find = hits.at(3, top as u16 + 1).unwrap().1;
        assert_eq!(find, Target::Key(Key::plain(KeyCode::Char('/'))));

        // A choice is a draft in its editor; a refused change says so beside the value.
        app.on_key(Key::plain(KeyCode::Enter));
        let s = screen(&app, 80, 24);
        println!("{s}");
        for text in ["Agents at once in one worktree", "Applies to Shop.", "Now: 1", "Applies at once", " Save ", " Cancel "] {
            assert!(s.contains(text), "{text:?}:\n{s}");
        }
        // The buttons are clickable.
        let (s, hits) = drawn(&app, 80, 24);
        let y = s.lines().position(|l| l.contains(" Cancel ")).unwrap();
        let x = s.lines().nth(y).unwrap().split("Cancel").next().unwrap().chars().count() as u16;
        assert_eq!(hits.at(x, y as u16).unwrap().1, Target::Key(Key::plain(KeyCode::Esc)));
        app.on_key(Key::plain(KeyCode::Backspace));
        app.on_key(Key::plain(KeyCode::Char('2')));
        app.on_key(Key::plain(KeyCode::Enter));
        assert!(screen(&app, 80, 24).contains("Saving…"));
        app.on_daemon(DaemonMsg::SettingSaved { request: app.settings.requests, error: Some("it was changed meanwhile, to 0".into()) });
        let s = screen(&app, 80, 24);
        println!("{s}");
        assert!(s.contains("✗ Not saved") && s.contains("Not saved: it was changed meanwhile, to 0."), "{s}");
        app.settings.row = app.settings_fields(Tab::Project).iter().position(|f| f.path == "/review_rounds").unwrap();
        assert!(screen(&app, 80, 24).contains("more with a"));

        app.on_key(Key::plain(KeyCode::Char('/')));
        for c in "worker limit".chars() {
            app.on_key(Key::plain(KeyCode::Char(c)));
        }
        let s = screen(&app, 80, 24);
        println!("{s}");
        for text in ["Search settings", "> worker limit", "Agents at once in one worktree", "This project · Shop", "Agents at once"] {
            assert!(s.contains(text), "{text:?}:\n{s}");
        }
        app.on_key(Key::plain(KeyCode::Char('q')));
        assert!(screen(&app, 60, 16).contains("Nothing matches \"worker limitq\""));
        app.on_key(Key::plain(KeyCode::Esc));
        println!("{}", screen(&app, 50, 16));
        // Wide: the details sit beside the list, on its first line.
        let s = screen(&app, 130, 30);
        println!("{s}");
        assert!(s.lines().any(|l| l.contains("Agents and workflow") && l.contains("Applies to Shop.")), "{s}");
        // Every tab, narrow or not, keeps search and says what it applies to.
        app.on_daemon(DaemonMsg::Rules(Box::default()));
        for tab in Tab::ALL {
            app.settings.tab = tab;
            app.settings.row = 0;
            for (w, h) in [(80, 24), (50, 16)] {
                let s = screen(&app, w, h);
                assert!(s.contains("Search settings") && s.contains("Applies to"), "{tab:?} {w}x{h}:\n{s}");
            }
        }
    }

    #[test]
    fn draws_settings_and_groups() {
        use tasktrail_proto::{GlobalSettings, Groups};
        let p = project_without_todo(ProjectMeta {
            id: "p".into(),
            name: "my-repo".into(),
            repo_path: "D:/my-repo".into(),
            origin: None,
            created_at: 0,
            settings: Default::default(),
            last_prefix: None,
            last_source: None,
            last_env: None, worktree_tags: Default::default(),
        });
        let mut app = App::new(Some("/r".into()), None);
        app.on_daemon(DaemonMsg::ProjectOpened {
            project: ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards: vec![] },
        });
        app.on_key(Key::plain(KeyCode::Char('s')));
        let s = screen(&app, 100, 30);
        assert!(s.contains("This project") && s.contains("Default source branch") && s.contains("show all settings"), "{s}");
        assert!(!s.contains("Branch pattern"), "rarely used settings stay hidden: {s}");
        app.on_key(Key::plain(KeyCode::Char('a')));
        let s = screen(&app, 100, 30);
        assert!(s.contains("Branch pattern") && s.contains("{prefix}/{env}@{feature}") && s.contains("show fewer settings"), "{s}");
        app.on_key(Key::plain(KeyCode::Char('a')));

        let mut groups: Groups = serde_json::from_str(
            r#"{"shop":{"parent":"web","repos":{"web":{"slot":0,"remote":"w","paths":["D:/my-repo"],"selfKeys":[],"links":{}}}}}"#,
        )
        .unwrap();
        groups.add_group("empty").unwrap();
        app.on_daemon(DaemonMsg::Config {
            settings: GlobalSettings::default(),
            groups,
        });
        app.on_key(Key::plain(KeyCode::Right));
        assert!(screen(&app, 100, 30).contains("Worker model"));

        // A model setting is picked from what the provider lists, with its description.
        let mut labels = std::collections::BTreeMap::new();
        labels.insert("opus".to_string(), "Opus 5.5 · claude-opus-5-5 · For complex work".to_string());
        let claude = tasktrail_proto::ProviderInfo {
            provider: tasktrail_proto::Provider::Claude,
            version: Some("2".into()),
            problem: None,
            models: vec!["default".into(), "opus".into(), "claude-opus-4-8".into()],
            labels,
            efforts: [("opus".to_string(), vec!["low".to_string(), "max".to_string()])].into(),
        };
        app.on_daemon(DaemonMsg::Providers { list: vec![claude] });
        app.settings.row = app.settings_fields(Tab::Global).iter().position(|f| f.path == "/models/planner").unwrap();
        app.on_key(Key::plain(KeyCode::Enter));
        let s = screen(&app, 100, 30);
        for text in ["Planner model · Claude", "3 models, as Claude lists them", "✓ opus", "Opus 5.5 · claude-opus-5-5 · For complex work", "claude-opus-4-8", "ask the provider again", "Effort ‹ default ›  low max"] {
            assert!(s.contains(text), "{text:?}:\n{s}");
        }
        app.on_key(Key::plain(KeyCode::Esc));
        app.on_key(Key::plain(KeyCode::Right));
        let s = screen(&app, 100, 30);
        assert!(s.contains("ports 20000–29999 in 1000 blocks of 10") && s.contains("◀ this repo"), "{s}");
    }

    #[test]
    fn draws_the_session_list_and_a_live_window() {
        let mut app = App::new(None, None);
        let info = SessionInfo {
            id: "s1".into(),
            title: "Claude 1".into(),
            status: AgentStatus::WaitingForInput,
            last_event: Some("Bash: cargo test".into()),
            agent_session_id: None,
                provider: None,
            card: None,
            role: None,
            project: Some("p".into()),
        };
        app.on_daemon(DaemonMsg::Sessions { list: vec![info] });
        app.on_key(Key::plain(KeyCode::Char('a')));
        let text = screen(&app, 80, 6);
        assert!(text.contains("Claude 1") && text.contains("waiting for you"));

        app.open_session("s1".into());
        app.on_daemon(DaemonMsg::TermGrid {
            session: "s1".into(),
            cols: 80,
            rows: 4,
            lines: vec![vec![proto::Span { text: "hello agent".into(), ..proto::Span::default() }]],
            cursor: proto::Cursor { row: 0, col: 11, visible: true, ..Default::default() },
        });
        let text = screen(&app, 80, 6);
        assert!(text.contains("hello agent") && text.contains("Ctrl+]"));

        // A letter that took three cells in the agent's terminal keeps them: the bar after
        // it is at the agent's column 3, not where the letter's own width would put it.
        let span = |text: &str, cells| proto::Span { text: text.into(), cells, ..proto::Span::default() };
        app.on_daemon(DaemonMsg::TermGrid {
            session: "s1".into(),
            cols: 80,
            rows: 4,
            lines: vec![vec![span("কি", 3), span("|", 0)], vec![span("কি|", 0)]],
            cursor: proto::Cursor { row: 0, col: 4, visible: true, ..Default::default() },
        });
        let text = screen(&app, 80, 6);
        assert!(text.contains("কি  |"), "{text}");
        assert!(text.contains("কি |"), "{text}");
    }

    #[test]
    fn a_narrow_terminal_keeps_help_and_quit_and_says_columns_are_hidden() {
        let p = ProjectState::new(ProjectMeta { id: "p".into(), name: "my-repo".into(), repo_path: "/r".into(), origin: None, created_at: 0, settings: Default::default(), last_prefix: None, last_source: None, last_env: None, worktree_tags: Default::default() });
        let mut app = App::new(Some("/r".into()), None);
        app.on_daemon(DaemonMsg::ProjectOpened { project: ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards: vec![] } });
        let s = screen(&app, 80, 24);
        let last = s.lines().last().unwrap();
        assert!(last.contains("all keys") && last.contains("quit") && last.contains("new task"), "{s}");
        assert!(s.lines().next().unwrap().contains("more column"), "{s}");
        // Wide enough for every column: nothing is hidden.
        let s = screen(&app, 200, 24);
        assert!(!s.lines().next().unwrap().contains("more column"), "{s}");
    }

    #[test]
    fn the_help_starts_with_the_usual_order_and_is_easy_to_move_around_in() {
        let p = ProjectState::new(ProjectMeta { id: "p".into(), name: "my-repo".into(), repo_path: "/r".into(), origin: None, created_at: 0, settings: Default::default(), last_prefix: None, last_source: None, last_env: None, worktree_tags: Default::default() });
        let mut app = App::new(Some("/r".into()), None);
        app.on_daemon(DaemonMsg::ProjectOpened { project: ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards: vec![] } });
        app.on_key(Key::plain(KeyCode::Char('?')));
        let s = screen(&app, 80, 24);
        assert!(s.contains("The usual order") && s.contains("approve the plan"), "the first thing is the order of work:\n{s}");
        assert!(s.contains("Tab next section"), "{s}");
        // A key the help doesn't use leaves it open.
        app.on_key(Key::plain(KeyCode::Char('x')));
        assert!(app.dialog.is_some());
        // Tab jumps to the next section.
        app.on_key(Key::plain(KeyCode::Tab));
        let s = screen(&app, 80, 24);
        assert!(s.lines().nth(3).is_some_and(|l| l.contains("Getting around")), "the section is at the top:\n{s}");
        // G is the end, with the last section in view; Shift+Tab goes back a section.
        app.on_key(Key::plain(KeyCode::Char('G')));
        assert!(screen(&app, 80, 24).contains("Shift+drag"));
        app.on_key(Key::plain(KeyCode::BackTab));
        let s = screen(&app, 80, 24);
        assert!(s.lines().nth(3).is_some_and(|l| l.contains("VivaOS")), "{s}");
        app.on_key(Key::plain(KeyCode::Esc));
        assert!(app.dialog.is_none());
    }

    #[test]
    fn the_dev_server_window_scrolls_and_highlights_like_a_terminal() {
        let mut app = app_with_branch("feature/login", None);
        app.set_term_area(60, 8);
        app.on_daemon(DaemonMsg::SessionChanged {
            info: SessionInfo {
                id: "d".into(),
                title: format!("{}TT-1", proto::DEV_TITLE),
                status: AgentStatus::Working,
                last_event: None,
                agent_session_id: None,
                provider: None,
                card: None,
                role: None,
                project: Some("p".into()),
            },
        });
        app.open_session("d".into());
        let lines = |from: usize, to: usize| -> Vec<proto::Line> { (from..to).map(|i| vec![proto::Span { text: format!("GET /page/{i} 200"), ..Default::default() }]).collect() };
        app.on_daemon(DaemonMsg::TermGrid { session: "d".into(), cols: 60, rows: 8, lines: lines(12, 20), cursor: proto::Cursor { visible: true, ..Default::default() } });
        let s = screen(&app, 60, 10);
        assert!(s.contains("/page/19") && !s.contains("more · End") && s.contains("Esc  back"), "{s}");

        use tasktrail_client::mouse::{Mouse, MouseKind};
        app.on_mouse(Mouse::new(MouseKind::ScrollUp, Target::Text { row: 0, col: 0 }));
        app.on_daemon(DaemonMsg::TermHistory { session: "d".into(), lines: lines(0, 20), soft: vec![] });
        let (s, hits) = drawn(&app, 60, 10);
        assert!(s.contains("/page/9 ") && !s.contains("/page/19") && s.contains("↓ 3 more · End"), "{s}");
        let (x, y) = find(&s, "3 more");
        assert_eq!(hits.at(x, y).map(|h| h.1), Some(Target::Key(Key::plain(KeyCode::End))));

        // A double click highlights the word under the pointer, where it is drawn.
        let (x, y) = find(&s, "/page/10");
        let Some((area, Target::Text { .. })) = hits.at(x, y) else { panic!("the output is text:\n{s}") };
        app.on_mouse(Mouse::double_click(Target::Text { row: (y - area.y) as i16, col: x - area.x }));
        let mut term = Terminal::new(TestBackend::new(60, 10)).unwrap();
        term.draw(|f| {
            draw(f, &app);
        })
        .unwrap();
        let buf = term.backend().buffer();
        let on: String = (0..60).filter(|x| buf[(*x, y)].modifier.contains(Modifier::REVERSED)).map(|x| buf[(x, y)].symbol()).collect();
        assert_eq!(on, "/page/10", "{s}");
    }

    #[test]
    fn a_selected_card_that_needs_you_keeps_its_badge_and_its_key() {
        let mut app = app_with_project("Financfy", Some("feature/login"));
        app.col = app.columns().iter().position(|c| !c.cards.is_empty()).unwrap();
        let card = app.columns()[app.col].cards[0].id.clone();
        app.on_daemon(DaemonMsg::SessionChanged {
            info: SessionInfo {
                id: "s1".into(),
                title: "p".into(),
                status: AgentStatus::WaitingForInput,
                last_event: None,
                agent_session_id: None,
                provider: None,
                card: Some(card),
                role: Some(AgentRole::Worker),
                project: Some("p".into()),
            },
        });
        // The narrowest a column gets, and a wide one: the key to press is never cut.
        for w in [24, 48, 72, 100, 170] {
            let mut term = Terminal::new(TestBackend::new(w, 16)).unwrap();
            term.draw(|f| {
                draw(f, &app);
            })
            .unwrap();
            let buf = term.backend().buffer();
            let s: String = (0..16).map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>() + "\n").collect();
            assert!(s.contains("· c ↵"), "{w}:\n{s}");
            // The highlight doesn't paint over the badge.
            let (x, y) = find(&s, if s.contains("◆ Worker") { "◆ Worker" } else { "◆ W" });
            assert_eq!((buf[(x, y)].fg, buf[(x, y)].bg), (Color::Black, Color::Yellow), "{w}:\n{s}");
            // What waits for the user comes before the project and the branches.
            assert!(find(&s, "· c ↵").1 < find(&s, "P: ").1, "{w}:\n{s}");
        }
    }

    /// PLAN.md, 45: giving a card to an agent, and looking at what it proposes.
    #[test]
    fn the_agent_window_and_its_proposed_changes_draw() {
        use tasktrail_core::rules::RulesFile;
        let meta = ProjectMeta { id: "p".into(), name: "my-repo".into(), repo_path: "/r".into(), origin: None, created_at: 0, settings: Default::default(), last_prefix: None, last_source: None, last_env: None, worktree_tags: Default::default() };
        let mut p = ProjectState::new(meta);
        let c = p.create_card("Invoice export", 0).unwrap();
        let other = p.create_card("Old title", 0).unwrap();
        let mut app = App::new(Some("/r".into()), None);
        {
            let card = p.cards.get_mut(&c.id).unwrap();
            card.parts = vec![other.id.clone()];
            card.needs = vec![other.id.clone()];
        }
        app.on_daemon(DaemonMsg::ProjectOpened { project: ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards: p.cards.values().cloned().collect() } });
        app.on_daemon(DaemonMsg::Rules(Box::new(tasktrail_proto::RulesView { global: RulesFile::defaults(), project: Some("p".into()), ..Default::default() })));
        while app.selected_card().as_ref() != Some(&c.id) {
            app.on_key(Key::plain(KeyCode::Down));
        }
        let s = screen(&app, 200, 30);
        assert!(s.contains("0/1 parts done"), "{s}");

        app.on_key(Key::plain(KeyCode::Char('@')));
        for (w, h) in [(80, 24), (120, 40), (40, 14)] {
            let s = screen(&app, w, h);
            assert!(s.contains("Splitter") && (w < 80 || s.contains("+ a new agent…") && s.contains("you approve them")), "{s}");
        }
        app.on_key(Key::plain(KeyCode::Esc));

        let card = {
            let card = p.cards.get_mut(&c.id).unwrap();
            card.changes = 2;
            card.clone()
        };
        app.on_daemon(DaemonMsg::CardChanged { project: "p".into(), card });
        let s = screen(&app, 200, 30);
        assert!(s.contains("2 changes to look") || s.contains("2 to look at"), "{s}");
        app.on_key(Key::plain(KeyCode::Char('@')));
        let msg = |story: &str| proto::ClientMsg::CreateCard { project: "p".into(), title: "CSV writer".into(), story: story.into(), request: None, id: None };
        let first = proto::Change { id: 1, from: "Splitter".into(), name: Some("new-1".into()), text: "New card: CSV writer".into(), msg: msg("Writes the rows."), base: None, problem: None };
        let edit = proto::ClientMsg::UpdateCard { project: "p".into(), card: other.id.clone(), title: None, story: Some("one\nthree".into()) };
        let second = proto::Change { id: 2, name: None, text: "Change the story".into(), msg: edit, base: Some("one\ntwo".into()), problem: Some("the story was changed since".into()), ..first.clone() };
        app.on_daemon(DaemonMsg::Changes { project: "p".into(), card: c.id.clone(), list: vec![first, second] });
        let s = screen(&app, 110, 30);
        for text in ["by the Splitter", "[x] new-1  New card: CSV writer", "Writes the rows.", "Enter applies 2 of 2"] {
            assert!(s.contains(text), "{text}: {s}");
        }
        app.on_key(Key::plain(KeyCode::Down));
        app.on_key(Key::plain(KeyCode::Char(' ')));
        let s = screen(&app, 110, 30);
        for text in ["[ ] ⚠ Change the story", "It didn't fit", "- two", "+ three", "Enter applies 1 of 2"] {
            assert!(s.contains(text), "{text}: {s}");
        }
        // Small screens, and each of its other states, draw too.
        for k in ['e', 'r'] {
            app.on_key(Key::plain(KeyCode::Char(k)));
            for (w, h) in [(110, 30), (40, 12), (20, 5)] {
                screen(&app, w, h);
            }
            app.on_key(Key::plain(KeyCode::Esc));
        }
    }
}

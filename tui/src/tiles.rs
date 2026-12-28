//! Card tiles on the board: a few lines per card, each saying what the card is and what
//! is happening to it right now (loading, an agent at work, waiting for you, merged),
//! so nothing about one card has to be read from the status bar.

use std::time::{SystemTime, UNIX_EPOCH};

use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use tasktrail_client::app::App;
use tasktrail_client::board::{CardRow, Column, ColumnKind, PendingKind, PendingTile};
use tasktrail_client::keys::{Key, KeyCode};
use tasktrail_client::mouse::Target;
use tasktrail_client::width as tw;
use tasktrail_proto::{AgentRole, AgentStatus, CheckState, Placement, PlacementState, Provider};

use crate::hits::Hits;
use crate::ui::{clip, ACCENT};

/// Braille spinner, one frame per 100 ms.
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
/// Title lines a tile shows before it clips.
const TITLE_LINES: usize = 2;

// A tile's colours. State has a colour (green goes well, yellow waits for you, red failed,
// cyan is done); everything else is grey, so what needs you stands out.
/// The selected tile: lighter than the board, dark enough that every colour reads on it.
const TILE_BG: Color = Color::Indexed(236);
const GOOD: Color = Color::Indexed(114);
const BAD: Color = Color::Indexed(210);
const DONE: Color = Color::Indexed(80);
const KEY: Color = Color::Indexed(117);

/// A tile's greys, a step lighter on the selected tile's background.
#[derive(Clone, Copy)]
struct Tones {
    /// The project, the branches, the agent's latest step.
    text: Color,
    /// Labels, separators and key hints.
    label: Color,
}

impl Tones {
    fn new(selected: bool) -> Tones {
        let (text, label) = if selected { (250, 248) } else { (247, 245) };
        Tones { text: Color::Indexed(text), label: Color::Indexed(label) }
    }
}

pub fn spinner() -> &'static str {
    let ms = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    SPINNER[(ms / 100) as usize % SPINNER.len()]
}

/// What the tiles of a column need from the board.
pub struct TileCtx<'a> {
    pub app: &'a App,
    pub col: &'a Column,
    pub index: usize,
    /// The column has the keyboard (its selected tile is highlighted).
    pub focused: bool,
    pub color: Color,
}

/// Draws the column's tiles in `inner`, keeping the selected one in view. Returns how many
/// tiles are hidden above and below.
///
/// Only the tiles that fit are built (PLAN-34 34.3.1 step 4): the column keeps its scroll
/// offset in the app, moved only when the selection leaves what is shown, so a column of
/// 6,000 cards builds the 10 to 20 on screen, not 6,000.
pub fn draw_tiles(frame: &mut Frame, ctx: &TileCtx, inner: Rect, hits: &mut Hits) -> (usize, usize) {
    let width = inner.width as usize;
    let cards = ctx.col.cards.len();
    let total = cards + ctx.col.pending.len();
    if total == 0 {
        return (0, 0);
    }
    let selected = ctx.app.row(ctx.index).min(cards.saturating_sub(1));
    // Tiles built in this frame, by index: each at most once.
    let mut built: std::collections::HashMap<usize, (Vec<Line<'static>>, Right)> = std::collections::HashMap::new();
    let build = |built: &mut std::collections::HashMap<usize, (Vec<Line<'static>>, Right)>, i: usize| -> (usize, Right) {
        let (lines, right) = built.entry(i).or_insert_with(|| {
            if i < cards {
                card_tile(ctx, &ctx.col.cards[i], width, ctx.focused && i == selected)
            } else {
                (pending_tile(&ctx.col.pending[i - cards], width), Right::default())
            }
        });
        (lines.len(), *right)
    };
    // Each tile, then a blank line between tiles.
    let gap = |i: usize| usize::from(i + 1 < total);
    let room = inner.height as usize;
    let first = {
        let mut scroll = ctx.app.tile_scroll.borrow_mut();
        let prev = scroll.get(&ctx.col.board_id).copied().unwrap_or(0).min(total - 1);
        // From the selected tile upwards, as many as fit, stopping at the kept offset: if
        // everything from the offset to the selection fits, the offset stays. Walking up
        // from the selection builds only tiles that will be shown (PLAN-34 34.3.9).
        let first = if selected < prev {
            selected
        } else {
            let mut first = selected;
            let mut used = build(&mut built, selected).0;
            while first > prev {
                let h = build(&mut built, first - 1).0 + 1;
                if used + h > room {
                    break;
                }
                used += h;
                first -= 1;
            }
            first
        };
        scroll.insert(ctx.col.board_id.clone(), first);
        first
    };
    let mut y = 0usize;
    let mut last = first;
    let mut shown_tiles = 0usize;
    for i in first..total {
        if y >= room {
            break;
        }
        let (len, r) = build(&mut built, i);
        let lines = &built[&i].0;
        let shown = len.min(room - y);
        let rect = Rect { x: inner.x, y: inner.y + y as u16, width: inner.width, height: shown as u16 };
        frame.render_widget(Paragraph::new(lines[..shown].to_vec()), rect);
        shown_tiles += 1;
        if i < cards {
            hits.add(rect, Target::Card { col: ctx.index, row: i });
            // The shared-worktree strip, the row above the code, opens the group's list;
            // not while cards are picked, where a click picks.
            let top = u16::from(r.strip);
            if r.strip && ctx.app.moving.is_none() && ctx.app.archiving.is_none() {
                hits.add(Rect { height: 1, ..rect }, Target::CardKey { col: ctx.index, row: i, key: Key::plain(KeyCode::Char('=')) });
            }
            // The agent on the code's line opens the card's agents; ■ beside it stops it.
            let end = rect.right().saturating_sub(1);
            let code_row = usize::from(top) < shown;
            if r.chip > 0 && code_row {
                let x = end.saturating_sub(r.chip + r.stop);
                hits.add(Rect { x, y: rect.y + top, width: r.chip, height: 1 }, Target::CardKey { col: ctx.index, row: i, key: Key::plain(KeyCode::Char('c')) });
            }
            if r.stop > 0 && code_row {
                hits.add(Rect { x: end - 1, y: rect.y + top, width: 1, height: 1 }, Target::CardKey { col: ctx.index, row: i, key: Key::plain(KeyCode::Char('Q')) });
            }
            // The link to the card it is a part of opens it; the line of its parts lists them.
            for y in [r.up_row, r.parts_row].into_iter().flatten().filter(|y| (*y as usize) < shown) {
                hits.add(Rect { y: rect.y + y, height: 1, ..rect }, Target::CardKey { col: ctx.index, row: i, key: Key::plain(KeyCode::Char('^')) });
            }
            // On Work in Progress and Review the B: line opens the worktree in the editor.
            if let Some(b) = r.branch_row.filter(|b| (*b as usize) < shown) {
                let editor = KeyCode::Char('v');
                hits.add(Rect { y: rect.y + b, height: 1, ..rect }, Target::CardKey { col: ctx.index, row: i, key: Key::plain(editor) });
            }
        }
        y += len + gap(i);
        last = i + 1;
    }
    ctx.app.tiles_built.set(ctx.app.tiles_built.get() + built.len());
    ctx.app.tiles_shown.set(ctx.app.tiles_shown.get() + shown_tiles);
    (first, total - last)
}

/// How wide a tile's first line is on the right: the agent chip, then the stop button;
/// and the row of the `B:` line when a click there opens the editor.
#[derive(Debug, Clone, Copy, Default)]
struct Right {
    chip: u16,
    stop: u16,
    branch_row: Option<u16>,
    /// The first line is the shared-worktree strip.
    strip: bool,
    /// The rows of the link to the card it is a part of, and of its own parts.
    up_row: Option<u16>,
    parts_row: Option<u16>,
}

/// The stop button after the agent chip on a tile whose agent runs.
const STOP: &str = " ■";

fn card_tile(ctx: &TileCtx, card: &CardRow, width: usize, selected: bool) -> (Vec<Line<'static>>, Right) {
    let moving = ctx.app.moving.as_ref().is_some_and(|m| m.has(&card.id));
    // Picked to move with others (PLAN-37 37.2): one ✓ beside the code, in place of the bar there.
    let picked = moving && ctx.app.moving.as_ref().is_some_and(|m| m.from.is_some());
    // Picking cards to archive (PLAN-39): ✓ on the picked, ⊘ on those that can't be.
    let archiving = ctx.app.archiving.as_ref().filter(|a| a.board == ctx.col.board_id);
    let chosen = archiving.is_some_and(|a| a.has(&card.id));
    let barred = archiving.is_some() && ctx.app.archive_reason(&card.id).is_some();
    let (moving, picked) = (moving || chosen, picked || chosen);
    let bg = if selected { Style::default().bg(TILE_BG) } else { Style::default() };
    let tones = Tones::new(selected);
    let bar = Span::styled(if selected { "▌" } else { " " }, bg.fg(ctx.color));
    let mark = if picked {
        Span::styled("✓", bg.fg(Color::Yellow).add_modifier(Modifier::BOLD))
    } else if barred {
        Span::styled("⊘", bg.fg(tones.label))
    } else {
        bar.clone()
    };
    // The bar and a space on the left, a margin on the right.
    let inner = width.saturating_sub(3);

    // 1: the code (and issue), the status on the right.
    let marker = if card.priority == tasktrail_proto::Priority::Normal { 0 } else { 2 };
    let stop_w = if card.live { tw::width(STOP) } else { 0 };
    let (status, status_style) = status_chip(card, inner.saturating_sub(tw::width(&card.code) + marker + 2 + stop_w), tones);
    let code_style = if card.placed_only { bg.fg(tones.label) } else { bg.fg(ACCENT) };
    let mut left = vec![Span::styled(card.code.clone(), code_style)];
    // Priority, when it isn't normal: which waiting Worker starts first.
    match card.priority {
        tasktrail_proto::Priority::High => left.push(Span::styled(" ▲", bg.fg(BAD).add_modifier(Modifier::BOLD))),
        tasktrail_proto::Priority::Low => left.push(Span::styled(" ▼", bg.fg(tones.label))),
        tasktrail_proto::Priority::Normal => {}
    }
    if card.issue {
        left.push(Span::styled(" issue", bg.fg(BAD)));
    }
    // A clone: the card it was cloned from.
    if let Some(from) = &card.clone_of {
        left.push(Span::styled(format!(" ⧉ {from}"), bg.fg(tones.text)));
    }
    let mut right = Right { chip: tw::width(&status) as u16, stop: stop_w as u16, branch_row: None, strip: false, up_row: None, parts_row: None };
    let mut chip = vec![Span::styled(status, bg.patch(status_style))];
    if card.live {
        // Grey: red on every card at work would hide the one that failed.
        chip.push(Span::styled(STOP, bg.fg(tones.text)));
    }
    let mut lines = Vec::new();
    // First, so it stays when the bottom of a tile is clipped.
    if let Some(strip) = strip(ctx.app, &card.id, width, selected, bar.clone()) {
        right.strip = true;
        lines.push(strip);
    }
    lines.push(row(mark, left, chip, inner, bg));

    // 2-3: the title, wrapped.
    let title_style = if moving {
        bg.fg(Color::Yellow).add_modifier(Modifier::BOLD)
    } else if card.placed_only {
        bg.fg(tones.label)
    } else if selected {
        bg.fg(Color::White).add_modifier(Modifier::BOLD)
    } else {
        bg.fg(Color::Indexed(252)).add_modifier(Modifier::BOLD)
    };
    for text in wrap(&card.title, inner, TITLE_LINES) {
        lines.push(row(bar.clone(), vec![Span::styled(text, title_style)], vec![], inner, bg));
    }

    // The card it is a part of, as a link (the strip above is about the worktree).
    if let Some((code, title)) = &card.part_of {
        // With parts of its own, the link lists both.
        right.up_row = Some(lines.len() as u16);
        let link = bg.fg(KEY).add_modifier(Modifier::UNDERLINED);
        let room = inner.saturating_sub(tw::width(code) + 3);
        let mut spans = vec![Span::styled("↳ ", bg.fg(tones.label)), Span::styled(code.clone(), link)];
        if room > 6 && !title.is_empty() {
            spans.push(Span::styled(format!(" {}", clip(title, room)), bg.fg(tones.text)));
        }
        lines.push(row(bar.clone(), spans, vec![], inner, bg));
    }

    // Then what is going on: read before the lines that never change.
    if let Some(context) = context_line(ctx, card, selected, bg, inner) {
        lines.push(row(bar.clone(), context, vec![], inner, bg));
    }

    // Its parts and what it needs first, with the changes that wait behind another line.
    let waiting = (card.changes > 0 && card.waits.is_some()).then(|| format!("{} to look at", card.changes));
    let links: Vec<String> = waiting.into_iter().chain(card.links.clone()).collect();
    if !links.is_empty() {
        let style = if card.has_parts {
            right.parts_row = Some(lines.len() as u16);
            bg.fg(KEY).add_modifier(Modifier::UNDERLINED)
        } else {
            bg.fg(tones.text)
        };
        lines.push(row(bar.clone(), vec![Span::styled(links.join(" · "), style)], vec![], inner, bg));
    }

    // Its VivaOS project (PLAN-38), on a line of its own on every column, so a mixed
    // batch can be told apart (PLAN-29, 29.2) and the name is never dropped for the status.
    let (label, dim) = (bg.fg(tones.label), bg.fg(tones.text));
    if let Some(p) = &card.tracker_project {
        lines.push(row(bar.clone(), vec![Span::styled("P: ", label), Span::styled(p.clone(), dim)], vec![], inner, bg));
    }

    // Last: where the branch came from and the worktree's branch (PLAN-37 37.1), whatever
    // is in flight.
    if let Some(b) = &card.branch {
        if let Some(src) = card.source.as_ref().filter(|s| *s != b) {
            lines.push(row(bar.clone(), vec![Span::styled("S: ", label), Span::styled(src.clone(), dim)], vec![], inner, bg));
        }
        // On Work in Progress and Review a click on it opens the worktree in the editor.
        let opens = ctx.col.kind.is_work() && !card.missing;
        if opens {
            right.branch_row = Some(lines.len() as u16);
        }
        let style = if opens { dim.add_modifier(Modifier::UNDERLINED) } else { dim };
        lines.push(row(bar, vec![Span::styled("B: ", label), Span::styled(b.clone(), style)], vec![], inner, bg));
    }
    (lines, right)
}

/// The strips' muted backgrounds; white reads on each.
const STRIPS: [u8; 8] = [24, 58, 95, 54, 88, 60, 23, 22];

pub(crate) fn group_color(number: u32) -> Color {
    Color::Indexed(STRIPS[number.saturating_sub(1) as usize % STRIPS.len()])
}

/// `:+ WT-01 · checkout · 3 cards` across the tile, shorter where that doesn't fit.
fn strip(app: &App, card: &str, width: usize, selected: bool, bar: Span<'static>) -> Option<Line<'static>> {
    let group = app.model()?.group_of(card)?;
    let folder = group.key.rsplit('/').next().unwrap_or_default();
    let head = format!(" {} {}", group.pattern(), group.label());
    let n = group.cards.len();
    let room = width.saturating_sub(1);
    let text = [format!("{head} · {folder} · {n} cards "), format!("{head} x{n} ")].into_iter().find(|t| tw::width(t) <= room).unwrap_or(head);
    let text = clip(&text, room);
    let pad = " ".repeat(room.saturating_sub(tw::width(&text)));
    let mut style = Style::default().bg(group_color(group.number)).fg(Color::Indexed(if selected { 231 } else { 252 }));
    if selected {
        style = style.add_modifier(Modifier::BOLD);
    }
    Some(Line::from(vec![bar, Span::styled(format!("{text}{pad}"), style)]))
}

/// The line under the title: work in flight, the agent's latest step, or the workspace.
fn context_line(ctx: &TileCtx, card: &CardRow, selected: bool, bg: Style, inner: usize) -> Option<Vec<Span<'static>>> {
    let tones = Tones::new(selected);
    let (dim, faint) = (bg.fg(tones.text), bg.fg(tones.label));
    if let Some(busy) = &card.busy {
        return Some(vec![Span::styled(format!("{} ", spinner()), bg.fg(Color::Yellow)), Span::styled(busy.clone(), bg.fg(Color::Yellow))]);
    }
    // Commit & log commits the agent's changes: the card isn't idle (the Reviewer waits).
    if let Some(status) = &card.committing {
        let warn = bg.fg(Color::Yellow);
        return Some(match status {
            AgentStatus::WaitingForInput | AgentStatus::Stalled => {
                // The session list (a) is where it is answered.
                let mut line = vec![Span::styled("◆ commit needs you", warn)];
                if inner >= 31 {
                    line.extend([Span::styled(" · ", warn), Span::styled("a", warn.add_modifier(Modifier::BOLD)), Span::styled(" sessions", warn)]);
                }
                line
            }
            _ => {
                let what = if inner >= 30 { "committing (Commit & log)…" } else { "committing…" };
                vec![Span::styled(format!("{} ", spinner()), warn), Span::styled(what, warn)]
            }
        });
    }
    match &card.agent {
        Some((_, AgentStatus::WaitingForInput)) => {
            let head = if inner >= 23 { "needs your answer" } else { "needs you" };
            return Some(with_key(head.into(), "c ↵", " opens it", inner, bg.fg(Color::Yellow)));
        }
        Some((_, AgentStatus::Stalled)) => {
            let why = card.activity.clone().unwrap_or_else(|| "no sign of work for a while".into());
            return Some(with_key(why, "c ↵", " opens it", inner, bg.fg(Color::Yellow)));
        }
        Some((_, AgentStatus::Starting)) => {
            return Some(vec![Span::styled(format!("{} ", spinner()), bg.fg(Color::Yellow)), Span::styled("starting the agent…", bg.fg(Color::Yellow))]);
        }
        _ if card.queued.is_some() => {
            let head = if inner >= 22 { "waits for a slot" } else { "in the queue" };
            return Some(with_key(head.into(), "c ↵", " leaves the queue", inner, bg.fg(Color::Yellow)));
        }
        Some((_, AgentStatus::Working)) => {
            if let Some(a) = &card.activity {
                return Some(vec![Span::styled("↳ ", dim), Span::styled(a.clone(), dim)]);
            }
        }
        _ => {}
    }
    // An agent asked for the user, or may not move the card on (PLAN.md, 23.4).
    if let Some(why) = &card.waits {
        // A finished plan says its one next step in the room a tile has.
        if why.starts_with(tasktrail_core::model::PLAN_READY) {
            let warn = bg.fg(Color::Yellow);
            // "approves" goes first when the tile is narrow.
            let end = if inner >= 25 { " approves" } else { "" };
            return Some(vec![Span::styled("plan ready · ", warn), Span::styled("W", warn.add_modifier(Modifier::BOLD)), Span::styled(end, warn)]);
        }
        return Some(vec![Span::styled(format!("⏸ {why}"), bg.fg(Color::Yellow))]);
    }
    if card.changes > 0 {
        let head = if inner >= 27 { format!("{} change{} to look at", card.changes, if card.changes == 1 { "" } else { "s" }) } else { format!("{} to look at", card.changes) };
        return Some(with_key(head, "↵", "", inner, bg.fg(Color::Yellow)));
    }
    if card.report {
        return Some(with_key("report ready".into(), "↵", " reads it", inner, bg.fg(GOOD)));
    }
    if card.missing {
        let warn = bg.fg(Color::Yellow);
        // Shorter words on a narrow tile, so the key that fixes it always shows.
        let (head, end) = match inner {
            41.. => ("⚠ worktree folder gone · ", " makes it again"),
            27.. => ("⚠ worktree gone · ", " remakes it"),
            17.. => ("⚠ folder gone · ", ""),
            _ => ("⚠ gone · ", ""),
        };
        return Some(vec![Span::styled(head, warn), Span::styled("w", warn.add_modifier(Modifier::BOLD)), Span::styled(end, warn)]);
    }
    let mut parts: Vec<Span> = Vec::new();
    let mut push_all = |s: Vec<Span<'static>>| {
        if !parts.is_empty() {
            parts.push(Span::styled(" · ", faint));
        }
        parts.extend(s);
    };
    // A running dev server first. The branch has lines of its own above (PLAN-37 37.1).
    if card.running {
        push_all(vec![Span::styled(card.port.map(|p| format!("▶ :{p}")).unwrap_or_else(|| "▶ running".into()), bg.fg(GOOD))]);
    }
    let mut push = |s: Span<'static>| push_all(vec![s]);
    if let Some(c) = card.checks.as_ref().filter(|_| ctx.col.kind.is_work()) {
        let size = format!("{}f +{} −{}", c.files, c.added, c.removed);
        let (text, style) = match c.state {
            CheckState::Running => (format!("{} checking", spinner()), bg.fg(Color::Yellow)),
            CheckState::Passed => (format!("✓ {size}"), bg.fg(GOOD)),
            CheckState::Failed => (format!("✗ checks · {size}"), bg.fg(BAD)),
            CheckState::None => (size, dim),
        };
        push(Span::styled(text, style));
    }
    // Sent back by the Reviewer: which round (PLAN-29, 29.9).
    if let Some((round, max)) = card.round.filter(|_| ctx.col.kind.is_work()) {
        push(Span::styled(format!("↻ round {round}/{max}"), dim));
    }
    if let Some(w) = card.unreviewed {
        push(Span::styled(format!("⚠ {w}"), bg.fg(Color::Yellow)));
    }
    // Its worktree is open in VS Code (PLAN-29, 29.7 C).
    if let Some(e) = &card.editor {
        push(Span::styled(format!("⌨ {e}"), dim));
    }
    if card.prompt && !card.ready && card.agent.is_none() {
        push(Span::styled("✎ prompt", dim));
    }
    // In Work in Progress the Worker waits for the user: say how to start it.
    let no_worker = !matches!(card.agent, Some((AgentRole::Worker, _)));
    if selected && no_worker && ctx.col.kind == ColumnKind::WorkInProgress && card.busy.is_none() {
        let key = bg.fg(KEY).add_modifier(Modifier::BOLD);
        push_all(vec![Span::styled("c", key), Span::styled(" run Worker", faint)]);
    }
    // The next step, on the selected card that has no agent yet.
    if parts.is_empty() && selected && card.agent.is_none() && matches!(ctx.col.kind, ColumnKind::Todo | ColumnKind::Planning) {
        let key = bg.fg(KEY).add_modifier(Modifier::BOLD);
        let step = if ctx.col.kind == ColumnKind::Todo { " plan it · " } else { " run Planner · " };
        return Some(vec![Span::styled("c", key), Span::styled(step, faint), Span::styled("p", key), Span::styled(" prompt", faint)]);
    }
    // Where the task is heading, and (before it is planned) that it has no story.
    let sep = |parts: &mut Vec<Span<'static>>| {
        if !parts.is_empty() {
            parts.push(Span::styled(" · ", faint));
        }
    };
    if let Some(t) = card.target.as_ref().filter(|_| ctx.col.kind != ColumnKind::Destination) {
        sep(&mut parts);
        parts.push(Span::styled(format!("→ {t}"), dim));
    }
    if card.no_story && card.agent.is_none() && matches!(ctx.col.kind, ColumnKind::Todo | ColumnKind::Planning) {
        sep(&mut parts);
        parts.push(Span::styled("no story", dim));
    }
    (!parts.is_empty()).then_some(parts)
}

/// What waits for the user, and the key for it. On a narrow tile the words are cut, never
/// the key.
fn with_key(head: String, key: &'static str, end: &'static str, inner: usize, style: Style) -> Vec<Span<'static>> {
    let fixed = 3 + tw::width(key);
    let end = if tw::width(&head) + fixed + tw::width(end) <= inner { end } else { "" };
    let head = clip(&head, inner.saturating_sub(fixed));
    vec![Span::styled(format!("{head} · "), style), Span::styled(key, style.add_modifier(Modifier::BOLD)), Span::styled(end, style)]
}

/// The status at the right of the first line: a merge, else work in flight, else the agent.
/// `room` is what the line has left after the code; short forms when the words don't fit.
fn status_chip(card: &CardRow, room: usize, tones: Tones) -> (String, Style) {
    let full = chip(card, false, tones);
    if tw::width(&full.0) <= room {
        full
    } else {
        chip(card, true, tones)
    }
}

fn chip(card: &CardRow, short: bool, tones: Tones) -> (String, Style) {
    if let Some(p) = &card.placement {
        return placement_chip(p, short);
    }
    if card.busy.is_some() {
        return (spinner().to_string(), Style::default().fg(Color::Yellow));
    }
    // Commit & log runs, and no agent works on the card meanwhile: the context line below
    // says so, and the chip stays empty rather than say it twice.
    let agent_works = card.live && matches!(&card.agent, Some((_, AgentStatus::Working | AgentStatus::WaitingForInput | AgentStatus::Starting | AgentStatus::Stalled)));
    if card.committing.is_some() && !agent_works {
        return (String::new(), Style::default());
    }
    // Its agent waits for a free slot: its place in the queue.
    if let Some(pos) = card.queued {
        let place = tasktrail_core::model::ordinal(pos);
        let role = card.queued_role.unwrap_or(tasktrail_proto::AgentRole::Worker);
        let text = if short { format!("… {} {place}", role.letter()) } else { format!("… {} queued ({place})", role.name()) };
        return (text, Style::default().fg(Color::Yellow));
    }
    let Some((role, status)) = &card.agent else {
        // No agent yet: the prompt is ready (PLAN.md, section 20).
        if card.ready {
            return (if short { "●" } else { "● ready" }.to_string(), Style::default().fg(GOOD).add_modifier(Modifier::BOLD));
        }
        return (String::new(), Style::default());
    };
    let letter = role.letter();
    let who = if short { letter.as_str() } else { role.name() };
    let (symbol, what, style) = match status {
        AgentStatus::Working => (spinner(), "", Style::default().fg(GOOD)),
        AgentStatus::WaitingForInput => ("◆", "needs you", Style::default().fg(Color::Black).bg(Color::Yellow).add_modifier(Modifier::BOLD)),
        AgentStatus::Idle => ("○", "idle", Style::default().fg(tones.label)),
        AgentStatus::Done | AgentStatus::Exited { code: 0 } => ("✓", "done", Style::default().fg(DONE)),
        AgentStatus::Failed | AgentStatus::Exited { .. } => ("✗", "failed", Style::default().fg(BAD)),
        AgentStatus::Interrupted => ("⏸", "stopped", Style::default().fg(BAD)),
        AgentStatus::Queued => ("…", "queued", Style::default().fg(tones.label)),
        AgentStatus::Starting => ("◌", "starting", Style::default().fg(Color::Yellow)),
        AgentStatus::Stalled => ("⚠", "no activity", Style::default().fg(Color::Black).bg(Color::Yellow).add_modifier(Modifier::BOLD)),
        // At its CLI's usage limit (PLAN-30.md, 30.17b).
        AgentStatus::Limited { .. } => ("⏳", "at its limit", Style::default().fg(Color::Black).bg(Color::Yellow).add_modifier(Modifier::BOLD)),
    };
    // The CLI, when it isn't Claude: cards on different providers tell apart at a glance.
    let who = match card.provider {
        Some(p) if p != Provider::Claude && !short => format!("{who} · {}", p.name()),
        _ => who.to_string(),
    };
    let text = if short || what.is_empty() { format!("{symbol} {who}") } else { format!("{symbol} {who} {what}") };
    let text = if style.bg.is_some() { format!(" {text} ") } else { text };
    (text, style)
}

fn placement_chip(p: &Placement, short: bool) -> (String, Style) {
    let (symbol, what, color) = match &p.state {
        PlacementState::Merging => ("⋯".to_string(), "merging".to_string(), Color::Yellow),
        PlacementState::Conflicts { count } => (format!("⇄{count}"), "conflicts".into(), BAD),
        PlacementState::HookFailed { .. } => ("✗".into(), "hook failed".into(), BAD),
        PlacementState::Blocked { .. } => ("⏸".into(), "blocked".into(), Color::Yellow),
        PlacementState::Merged { .. } => ("✓".into(), "merged".into(), DONE),
        PlacementState::Pushed { .. } => ("⇡".into(), "pushed".into(), GOOD),
        PlacementState::Found => ("≈".into(), "found".into(), GOOD),
    };
    let newer = if p.newer_commits { " +new" } else { "" };
    let text = if short { format!("{symbol}{}", if p.newer_commits { "+" } else { "" }) } else { format!("{symbol} {what}{newer}") };
    (text, Style::default().fg(color))
}

/// A VivaOS card on its way, or a new task waiting for its id: its header, and a spinner.
fn pending_tile(p: &PendingTile, width: usize) -> Vec<Line<'static>> {
    let inner = width.saturating_sub(3);
    let bar = Span::raw(" ");
    let grey = Style::default().fg(Tones::new(false).label);
    let (head, what, note) = match p.kind {
        PendingKind::Import => (p.code.clone(), "loading", "reading the story from VivaOS…"),
        PendingKind::New => ("new task".to_string(), "creating", "creating the task…"),
    };
    let chip = vec![Span::styled(format!("{} {what}", spinner()), Style::default().fg(Color::Yellow))];
    let mut lines = vec![row(bar.clone(), vec![Span::styled(head, grey.add_modifier(Modifier::BOLD))], chip, inner, Style::default())];
    for text in wrap(&p.title, inner, TITLE_LINES) {
        lines.push(row(bar.clone(), vec![Span::styled(text, grey.add_modifier(Modifier::ITALIC))], vec![], inner, Style::default()));
    }
    lines.push(row(bar, vec![Span::styled(note, grey)], vec![], inner, Style::default()));
    lines
}

/// One tile line: the bar, the left spans clipped to fit, the right spans, padded so the
/// highlight spans the whole tile.
fn row(bar: Span<'static>, left: Vec<Span<'static>>, right: Vec<Span<'static>>, inner: usize, bg: Style) -> Line<'static> {
    let right_w: usize = right.iter().map(|s| tw::width(&s.content)).sum();
    let mut room = inner.saturating_sub(if right_w > 0 { right_w + 1 } else { 0 });
    let mut spans = vec![bar, Span::styled(" ", bg)];
    let mut used = 0;
    for s in left {
        if room == 0 {
            break;
        }
        let text = clip(&s.content, room);
        let n = tw::width(&text);
        room -= n;
        used += n;
        spans.push(Span::styled(text, s.style));
    }
    let pad = inner.saturating_sub(used + right_w);
    spans.push(Span::styled(" ".repeat(pad), bg));
    spans.extend(right);
    spans.push(Span::styled(" ", bg));
    Line::from(spans)
}

/// Word-wraps `text` into at most `max` lines of `width` cells, the last clipped with "…".
pub(crate) fn wrap(text: &str, width: usize, max: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines: Vec<String> = Vec::new();
    let mut cur = String::new();
    for word in text.split_whitespace() {
        let need = if cur.is_empty() { tw::width(word) } else { tw::width(&cur) + 1 + tw::width(word) };
        if need <= width {
            if !cur.is_empty() {
                cur.push(' ');
            }
            cur.push_str(word);
            continue;
        }
        if !cur.is_empty() {
            lines.push(std::mem::take(&mut cur));
        }
        cur = word.to_string();
    }
    if !cur.is_empty() || lines.is_empty() {
        lines.push(cur);
    }
    if lines.len() > max {
        let rest = lines[max - 1..].join(" ");
        lines.truncate(max - 1);
        lines.push(clip(&rest, width));
    }
    lines.into_iter().map(|l| clip(&l, width)).collect()
}

#[cfg(test)]
mod tests {
    use super::{row, wrap};
    use ratatui::style::Style;
    use ratatui::text::Span;

    #[test]
    fn a_bangla_row_fills_the_tile() {
        // The padding counts cells, so the highlight and the chip end at the tile's edge.
        for title in ["আমার সোনার বাংলা", "কাজ শেষ করো আজ রাতেই সবটা", "plain"] {
            let line = row(Span::raw(" "), vec![Span::raw(title.to_string())], vec![Span::raw("● ready")], 30, Style::default());
            assert_eq!(line.width(), 33, "{title}");
        }
    }

    #[test]
    fn titles_wrap_on_words_and_clip() {
        assert_eq!(wrap("GRN filter on the purchase list", 12, 2), ["GRN filter", "on the purc…"]);
        assert_eq!(wrap("short", 12, 2), ["short"]);
        assert_eq!(wrap("", 12, 2), [""]);
        assert_eq!(wrap("averyveryverylongword", 8, 2), ["averyve…"]);
        // Bangla wraps by the cells it takes (12 for 16 characters), and is cut between
        // letters: শে is never split from its vowel sign.
        assert_eq!(wrap("আমার সোনার বাংলা", 12, 2), ["আমার সোনার বাংলা"]);
        assert_eq!(wrap("কাজ শেষ করো আজ", 7, 2), ["কাজ শেষ", "করো আজ"]);
        assert_eq!(wrap("কাজ শেষ করো আজ রাতে", 7, 2), ["কাজ শেষ", "করো আজ…"]);
    }
}

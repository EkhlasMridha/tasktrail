//! Drawing the built-in conflict resolver (copied from prdigger's `draw_resolver`): the
//! two sides of each conflict, the result as it will be saved, and the resolver's
//! popups. The state and the layout come from `tasktrail-client`.

use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, BorderType, Clear, List, ListItem, ListState, Paragraph, Wrap};
use ratatui::Frame;
use tasktrail_client::app::{gutter_w, is_current, layout, pending_text, App, Area, ResPopup, ResolverView};
use tasktrail_resolver::conflict::{Choice, From as ResFrom, RRow, ResLine};
use tasktrail_resolver::highlight::Segs;
use tasktrail_resolver::{Pane, Resolver};
use tasktrail_client::keys::{Key, KeyCode};
use tasktrail_client::mouse::{parse_key, Target};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::hits::Hits;

const DIM: Color = Color::DarkGray;
const ACCENT: Color = Color::Rgb(130, 170, 255);
const EMPTY_BG: Color = Color::Rgb(30, 30, 36);
const LEFT_BG: Color = Color::Rgb(22, 40, 68);
const LEFT_HI: Color = Color::Rgb(32, 58, 98);
const RIGHT_BG: Color = Color::Rgb(46, 30, 62);
const RIGHT_HI: Color = Color::Rgb(68, 42, 92);
const LEFT_FG: Color = Color::Rgb(120, 175, 255);
const RIGHT_FG: Color = Color::Rgb(200, 150, 255);
const EDIT_BG: Color = Color::Rgb(22, 54, 48);
const EDIT_HI: Color = Color::Rgb(30, 78, 68);
const WARN_BG: Color = Color::Rgb(70, 58, 18);

fn rect(origin: Rect, a: Area) -> Rect {
    Rect { x: origin.x + a.x, y: origin.y + a.y, width: a.w, height: a.h }.intersection(origin)
}

fn panel() -> Block<'static> {
    Block::bordered().border_type(BorderType::Rounded)
}

fn dim() -> Style {
    Style::new().fg(DIM)
}

fn trunc(s: &str, w: usize) -> String {
    if s.width() <= w {
        return s.to_string();
    }
    if w == 0 {
        return String::new();
    }
    let mut t = String::new();
    let mut used = 0;
    for c in s.chars() {
        let cw = c.width().unwrap_or(0);
        if used + cw + 1 > w {
            break;
        }
        used += cw;
        t.push(c);
    }
    t.push('…');
    t
}

fn pad(s: &str, w: usize) -> String {
    let t = trunc(s, w);
    let used = t.width();
    format!("{t}{}", " ".repeat(w.saturating_sub(used)))
}

fn rgb((r, g, b): (u8, u8, u8)) -> Color {
    Color::Rgb(r, g, b)
}

/// A code line cut to `width` after skipping `skip` columns, in its syntax colors.
fn code_spans(text: &str, segs: &Segs, bg: Option<Color>, skip: usize, width: usize, fg_override: Option<Color>) -> Vec<Span<'static>> {
    let plain = [(None, text)];
    let colored: Vec<(Option<Color>, &str)> = segs.iter().map(|(c, t)| (Some(rgb(*c)), t.as_str())).collect();
    let pieces: &[(Option<Color>, &str)] = if segs.is_empty() { &plain } else { &colored };
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut cur_style: Option<Style> = None;
    let (mut col, mut used) = (0usize, 0usize);
    'outer: for (fg, t) in pieces {
        for ch in t.chars() {
            let cw = ch.width().unwrap_or(0);
            if col < skip {
                col += cw;
                continue;
            }
            col += cw;
            if used + cw > width {
                break 'outer;
            }
            let mut st = Style::new();
            if let Some(c) = fg_override.or(*fg) {
                st = st.fg(c);
            }
            if let Some(b) = bg {
                st = st.bg(b);
            }
            if cur_style != Some(st) {
                if let Some(prev) = cur_style {
                    out.push(Span::styled(std::mem::take(&mut cur), prev));
                }
                cur_style = Some(st);
            }
            // A tab would move the terminal's cursor past the panel.
            cur.push(if ch == '\t' { ' ' } else { ch });
            used += cw;
        }
    }
    if let Some(prev) = cur_style {
        out.push(Span::styled(cur, prev));
    }
    if used < width {
        out.push(Span::styled(" ".repeat(width - used), bg.map_or(Style::new(), |b| Style::new().bg(b))));
    }
    out
}

pub fn draw_resolver(frame: &mut Frame, app: &App, area: Rect, hits: &mut Hits) {
    let Some(v) = app.resolver.as_deref() else { return };
    let r = &v.r;
    let s = &r.session;
    let lay = layout(area.width, area.height);

    // title bar
    let left = s.unresolved();
    let progress = if left == 0 {
        Span::styled(" ✔ every conflict has a choice ", Style::new().fg(Color::Green).bold())
    } else {
        Span::styled(format!(" {left} of {} conflicts left ", s.total()), Style::new().fg(Color::Yellow).bold())
    };
    let model = r.claude.model.clone().unwrap_or_else(|| "default".into());
    let claude_key = Key::plain(KeyCode::Char(if r.claude.running.is_some() { 'K' } else { 'c' }));
    let claude = match r.claude.running {
        Some(start) => Span::styled(format!("  Claude ({model}) working {}s · K stops ", tasktrail_core::model::now().saturating_sub(start)), Style::new().fg(Color::Yellow).bold()),
        None => Span::styled(format!("  c Claude ({model}) "), dim()),
    };
    let title = Line::from(vec![
        Span::styled(" Resolve conflicts ", Style::new().fg(Color::Black).bg(Color::Red).bold()),
        Span::styled(format!(" {} ", v.card), Style::new().fg(ACCENT).bold()),
        Span::styled("merging ", dim()),
        Span::styled(s.task.clone(), Style::new().fg(RIGHT_FG)),
        Span::styled(" into ", dim()),
        Span::styled(s.into.clone(), Style::new().fg(LEFT_FG)),
        Span::raw("  "),
        progress,
        claude,
    ]);
    let n = title.spans.len();
    hits.spans(rect(area, lay.title), title.spans.iter().enumerate().map(|(i, s)| (s.width() as u16, (i == n - 1).then_some(Target::Key(claude_key)))));
    frame.render_widget(Paragraph::new(title), rect(area, lay.title));

    // files
    let mut files = vec![Span::styled(" Files ([ ]): ", dim())];
    let mut file_hits = vec![(files[0].width() as u16, None)];
    for (i, f) in s.files.iter().enumerate() {
        let n = f.unresolved();
        let name = f.path.rsplit('/').next().unwrap_or(&f.path);
        let label = if n == 0 { format!(" ✓ {name} ") } else { format!(" ● {name} ({n}) ") };
        let st = if i == r.file { Style::new().fg(Color::White).bg(Color::Rgb(44, 48, 70)).bold() } else if n == 0 { Style::new().fg(Color::Green) } else { Style::new().fg(Color::Yellow) };
        file_hits.extend([(label.width() as u16, Some(Target::ResolverFile(i))), (1, None)]);
        files.push(Span::styled(label, st));
        files.push(Span::raw(" "));
    }
    hits.spans(rect(area, lay.files), file_hits);
    frame.render_widget(Paragraph::new(Line::from(files)), rect(area, lay.files));

    let g = gutter_w(r);
    hits.add(rect(area, lay.left), Target::ResolverPane(Pane::Left));
    hits.add(rect(area, lay.right), Target::ResolverPane(Pane::Right));
    hits.add(rect(area, lay.result), Target::ResolverPane(Pane::Result));
    draw_side(frame, v, Pane::Left, rect(area, lay.left), g);
    draw_side(frame, v, Pane::Right, rect(area, lay.right), g);
    draw_result(frame, r, rect(area, lay.result), g);

    // the current conflict's state and keys
    let cf = r.current();
    let n = cf.conflicts();
    let ch = cf.choice(r.conflict);
    let on = |yes: bool, text: String| Span::styled(text, if yes { Style::new().fg(Color::Black).bg(Color::Green).bold() } else { Style::new().fg(Color::Gray) });
    let mut acts = vec![Span::styled(format!(" Conflict {} of {n} ", (r.conflict + 1).min(n)), Style::new().fg(Color::Yellow).bold()), Span::raw(" ")];
    if r.by_line {
        let (has_l, has_r) = v.cursor_row();
        let kept = |left: bool| cf.line_kept(r.conflict, r.line, left) == Some(true);
        acts.push(on(true, " ✂ line by line (v) ".into()));
        acts.push(Span::raw(" "));
        if has_l {
            acts.push(on(kept(true), if kept(true) { " ✓ left line (1) ".into() } else { " keep left line (1) ".into() }));
            acts.push(Span::raw(" "));
        }
        if has_r {
            acts.push(on(kept(false), if kept(false) { " ✓ right line (2) ".into() } else { " keep right line (2) ".into() }));
            acts.push(Span::raw(" "));
        }
    } else {
        let both = cf.can_keep_both();
        acts.push(on(ch == Choice::Left, " keep left (1) ".into()));
        acts.push(Span::raw(" "));
        acts.push(on(ch == Choice::Right, " keep right (2) ".into()));
        if both {
            acts.push(Span::raw(" "));
            acts.push(on(ch == Choice::LeftThenRight, " both, left first (3) ".into()));
            acts.push(Span::raw(" "));
            acts.push(on(ch == Choice::RightThenLeft, " both, right first (4) ".into()));
        }
        acts.push(Span::raw(" "));
    }
    if cf.can_edit() {
        acts.push(on(ch == Choice::Edited, if ch == Choice::Edited { " edited ✎ (e) ".into() } else { " edit (e) ".into() }));
    }
    // Each action names its key in brackets: "keep left (1)" is a button for 1.
    hits.spans(rect(area, lay.actions), acts.iter().map(|s| (s.width() as u16, bracket_key(&s.content))));
    frame.render_widget(Paragraph::new(Line::from(acts)), rect(area, lay.actions));
    let foot = match r.note() {
        Some(note) => Line::from(vec![Span::styled(" ✨ Claude: ", Style::new().fg(RIGHT_FG).bold()), Span::raw(note.to_string())]),
        None if !r.claude.reply.is_empty() => Line::from(vec![Span::styled(" Claude: ", Style::new().fg(RIGHT_FG).bold()), Span::styled(r.claude.reply.clone(), dim())]),
        None => Line::styled(
            if r.by_line {
                " Line by line: ↑ ↓ line · ← → side · Space keeps or drops it · 1 / 2 left / right line · v whole blocks"
            } else {
                " 1–4 keep a whole side · v picks line by line · e edits by hand · c asks Claude · s commits the merge"
            },
            dim(),
        ),
    };
    frame.render_widget(Paragraph::new(foot), rect(area, lay.foot));

    if let Some(p) = &v.popup {
        hits.add(area, Target::Outside);
        draw_popup(frame, app, v, p, area, hits);
    }
}

/// The key a button's text ends with, in brackets: `" keep left (1) "` → 1.
fn bracket_key(text: &str) -> Option<Target> {
    let inner = text.trim().strip_suffix(')')?;
    let key = &inner[inner.rfind('(')? + 1..];
    parse_key(key).map(Target::Key)
}

fn draw_side(frame: &mut Frame, v: &ResolverView, pane: Pane, area: Rect, g: usize) {
    let r = &v.r;
    let left = pane == Pane::Left;
    let s = &r.session;
    let (title, color) = if left { (format!(" ◀ Destination · {} ", s.into), LEFT_FG) } else { (format!(" Task · {} ▶ ", s.task), RIGHT_FG) };
    let focused = r.focus == pane;
    let block = panel().border_style(if focused { Style::new().fg(color) } else { dim() }).title(Span::styled(title, Style::new().fg(color).bold()));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let w = inner.width as usize;
    let tw = w.saturating_sub(g);
    let hs = r.hscroll[pane as usize];
    let cf = r.current();
    let (bg, hi) = if left { (LEFT_BG, LEFT_HI) } else { (RIGHT_BG, RIGHT_HI) };
    let mut lines = Vec::new();
    for row in r.rows.iter().skip(r.scroll).take(inner.height as usize) {
        let line = match row {
            RRow::Same(l, rr) => {
                let ln = if left { l } else { rr };
                let mut sp = vec![Span::styled(format!("{:>w$} ", ln.no, w = g - 1), dim())];
                sp.extend(code_spans(&ln.text, &ln.segs, None, hs, tw, None));
                Line::from(sp)
            }
            RRow::Head(ci) => {
                let ch = cf.choice(*ci);
                let current = *ci == r.conflict;
                let kept = if left { ch.keeps_left() } else { ch.keeps_right() };
                let (state, st) = match ch {
                    Choice::None => ("choose a version or single lines", Style::new().fg(Color::Rgb(240, 200, 90)).bg(WARN_BG)),
                    Choice::Lines => ("✂ picked line by line", Style::new().fg(Color::Rgb(200, 170, 255)).bg(Color::Rgb(44, 32, 66))),
                    Choice::Edited => ("✎ edited by hand", Style::new().fg(Color::Rgb(140, 230, 210)).bg(EDIT_BG)),
                    _ if kept => ("✓ keeping this", Style::new().fg(Color::Rgb(150, 230, 160)).bg(Color::Rgb(26, 60, 36))),
                    _ => ("not kept", Style::new().fg(Color::Gray).bg(Color::Rgb(36, 38, 46))),
                };
                let st = if current { st.bold() } else { st };
                let mark = if current { "▶" } else { " " };
                let by = if r.claude.notes.contains_key(&(r.file, *ci)) {
                    " (Claude)"
                } else if r.spaces.contains(&(r.file, *ci)) {
                    " (only spaces differ)"
                } else {
                    ""
                };
                Line::from(Span::styled(pad(&format!("{mark} Conflict {} · {state}{by} ", ci + 1), w), st))
            }
            RRow::Pair { ci, k, left: l, right: rr } => {
                let ln = if left { l } else { rr };
                let kept = cf.line_kept(*ci, *k, left);
                let dropped = kept == Some(false);
                let bgc = if *ci == r.conflict { hi } else { bg };
                let cursor = focused && r.by_line && *ci == r.conflict && *k == r.line && cf.can_pick_lines();
                match ln {
                    Some(ln) => {
                        let fg = dropped.then_some(Color::Rgb(90, 94, 108));
                        let b = if dropped { Color::Rgb(30, 31, 38) } else { bgc };
                        let (mark, mst) = match kept {
                            Some(true) => ("✓", Style::new().fg(Color::Rgb(120, 230, 140)).bg(b).bold()),
                            Some(false) => ("·", Style::new().fg(Color::Rgb(90, 94, 108)).bg(b)),
                            None => (" ", Style::new().bg(b)),
                        };
                        let num = if cursor { Style::new().fg(Color::Black).bg(color).bold() } else { Style::new().fg(Color::Gray).bg(b) };
                        let mut sp = vec![Span::styled(mark, mst), Span::styled(format!("{:>w$} ", ln.no, w = g - 2), num)];
                        sp.extend(code_spans(&ln.text, &ln.segs, Some(b), hs, tw, fg));
                        Line::from(sp)
                    }
                    None => {
                        let st = if cursor { Style::new().bg(color) } else { Style::new().bg(EMPTY_BG) };
                        Line::from(vec![Span::styled(" ".repeat(g.min(w)), st), Span::styled(" ".repeat(w.saturating_sub(g)), Style::new().bg(EMPTY_BG))])
                    }
                }
            }
        };
        lines.push(line);
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn draw_result(frame: &mut Frame, r: &Resolver, area: Rect, g: usize) {
    let focused = r.focus == Pane::Result;
    let block = panel()
        .border_style(if focused { Style::new().fg(Color::Green) } else { dim() })
        .title(Span::styled(format!(" Result · {} as it will be saved ", r.current().path), Style::new().fg(Color::Green).bold()));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let w = inner.width as usize;
    let tw = w.saturating_sub(g);
    let hs = r.hscroll[2];
    let lines: Vec<Line> = r
        .current()
        .result()
        .iter()
        .skip(r.res_scroll)
        .take(inner.height as usize)
        .map(|l| {
            let cur = is_current(r, l);
            match l {
                ResLine::Pending(ci) => {
                    let st = Style::new().fg(Color::Rgb(240, 200, 90)).bg(WARN_BG);
                    let st = if cur { st.bold() } else { st };
                    Line::from(Span::styled(pad(&format!("{:>w$} {}", "", pending_text(*ci), w = g - 1), w), st))
                }
                ResLine::Text { no, text, from, .. } => {
                    let bg = match from {
                        ResFrom::Both => None,
                        ResFrom::Left => Some(if cur { LEFT_HI } else { LEFT_BG }),
                        ResFrom::Right => Some(if cur { RIGHT_HI } else { RIGHT_BG }),
                        ResFrom::Edited => Some(if cur { EDIT_HI } else { EDIT_BG }),
                    };
                    let gst = bg.map_or(dim(), |b| Style::new().fg(Color::Gray).bg(b));
                    let mut sp = vec![Span::styled(format!("{no:>w$} ", w = g - 1), gst)];
                    sp.extend(code_spans(text, &Vec::new(), bg, hs, tw, None));
                    Line::from(sp)
                }
            }
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);
}

fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let (w, h) = (w.min(area.width), h.min(area.height));
    Rect { x: area.x + (area.width - w) / 2, y: area.y + (area.height - h) / 2, width: w, height: h }
}

fn popup_block(title: &str, color: Color) -> Block<'static> {
    panel().border_style(Style::new().fg(color)).title(Span::styled(format!(" {title} "), Style::new().bold()))
}

fn draw_popup(frame: &mut Frame, app: &App, v: &ResolverView, p: &ResPopup, area: Rect, hits: &mut Hits) {
    let r = &v.r;
    match p {
        ResPopup::Edit { area: text, .. } | ResPopup::Ask(text) => {
            let title = match p {
                ResPopup::Edit { ci, .. } => format!("Edit conflict {} of {} · {} · Ctrl+S uses it", ci + 1, r.current().conflicts(), r.current().path),
                _ => {
                    let again = if r.claude.session.is_some() { " (it remembers this merge)" } else { "" };
                    format!("Ask Claude to resolve the conflicts{again} · {} · Ctrl+S sends", r.claude.model.as_deref().unwrap_or("default model"))
                }
            };
            let rect = centered(area, area.width.saturating_sub(8).clamp(30, 110), area.height.saturating_sub(6).clamp(6, 24));
            hits.add(rect, Target::Dialog);
            frame.render_widget(Clear, rect);
            let block = popup_block(&title, ACCENT);
            let inner = block.inner(rect);
            frame.render_widget(block, rect);
            let width = crate::ui::wrap_width(inner);
            text.set_width(width);
            let (rows, (row, col)) = text.layout(width);
            let skip = row.saturating_sub(inner.height.saturating_sub(1) as usize);
            let shown: Vec<Line> = rows.into_iter().skip(skip).map(|r| Line::raw(format!(" {}", r.text))).collect();
            frame.render_widget(Paragraph::new(Text::from(shown)).bg(Color::Indexed(235)), inner);
            let (x, y) = (1 + col as u16, (row - skip) as u16);
            if x < inner.width && y < inner.height {
                frame.set_cursor_position(Position { x: inner.x + x, y: inner.y + y });
            }
        }
        ResPopup::Model { index } => {
            let mut options = vec!["Default (Claude Code's own)".to_string()];
            options.extend(app.model_choices(tasktrail_proto::Provider::Claude));
            let rect = centered(area, 44, options.len() as u16 + 2);
            hits.add(rect, Target::Dialog);
            frame.render_widget(Clear, rect);
            let len = options.len();
            let items: Vec<ListItem> = options.into_iter().map(|o| ListItem::new(format!(" {o}"))).collect();
            let list = List::new(items).block(popup_block("Resolver model", ACCENT)).highlight_style(Style::new().bg(Color::Indexed(238))).highlight_symbol("▌");
            let mut state = ListState::default().with_selected(Some(*index));
            frame.render_stateful_widget(list, rect, &mut state);
            let inner = Rect { x: rect.x + 1, y: rect.y + 1, width: rect.width.saturating_sub(2), height: rect.height.saturating_sub(2) };
            hits.rows(inner, state.offset(), len, Target::Row);
        }
        ResPopup::ConfirmCommit => {
            let text = format!(
                "\nEvery conflict has a choice. Write the files, stage them and\ncommit the merge of {} into {}? Hooks run; nothing is pushed.\n\nEnter commit · Esc back",
                r.session.task, r.session.into
            );
            confirm(frame, area, "Commit the merge", &text, Color::Green, hits);
        }
        ResPopup::ConfirmClose => {
            let text = "\nKeep your choices to continue later (R on the card picks up\nwhere you left off)? Nothing has been committed.\n\nEnter keep for later · d discard · Esc back";
            confirm(frame, area, "Close the resolver", text, Color::Yellow, hits);
        }
    }
}

fn confirm(frame: &mut Frame, area: Rect, title: &str, text: &str, color: Color, hits: &mut Hits) {
    let rect = centered(area, 70, 8);
    hits.add(rect, Target::Dialog);
    frame.render_widget(Clear, rect);
    let p = Paragraph::new(text.to_string()).alignment(ratatui::layout::Alignment::Center).wrap(Wrap { trim: false }).block(popup_block(title, color));
    frame.render_widget(p.add_modifier(Modifier::empty()), rect);
}

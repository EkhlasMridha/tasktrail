//! Drawing only: turns `tasktrail-client` state into Ratatui widgets.

use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, ListState, Paragraph};
use ratatui::Frame;
use tasktrail_client::app::App;
use tasktrail_proto::{self as proto, AgentStatus, CellStyle};

pub fn main_area(size: Rect) -> Rect {
    let [_, main, _] = layout(size);
    main
}

fn layout(area: Rect) -> [Rect; 3] {
    Layout::vertical([Constraint::Length(1), Constraint::Min(0), Constraint::Length(1)]).areas(area)
}

pub fn draw(frame: &mut Frame, app: &App) {
    let [top, main, bottom] = layout(frame.area());
    let bar = Style::default().bg(Color::Indexed(236)).fg(Color::Indexed(252));

    let title = match app.attached_info() {
        Some(s) => format!(" TaskTrail ▸ {} · {}", s.title, s.status.label()),
        None => " TaskTrail · agent sessions".to_string(),
    };
    frame.render_widget(Paragraph::new(title).style(bar.add_modifier(Modifier::BOLD)), top);

    if app.attached.is_some() {
        draw_terminal(frame, app, main);
    } else {
        draw_sessions(frame, app, main);
    }

    let help = if let Some(msg) = &app.message {
        format!(" {msg}")
    } else if app.attached.is_some() {
        " Ctrl+] back to the list · every other key goes to the agent".to_string()
    } else {
        " ↑↓ select · Enter open · n new Claude · t new shell · x stop · q quit (agents keep running)"
            .to_string()
    };
    frame.render_widget(Paragraph::new(help).style(bar), bottom);
}

fn draw_sessions(frame: &mut Frame, app: &App, area: Rect) {
    if app.sessions.is_empty() {
        let text = "\n  No sessions yet. Press n to start Claude, or t for a shell.";
        frame.render_widget(Paragraph::new(text), area);
        return;
    }
    let items: Vec<ListItem> = app
        .sessions
        .iter()
        .map(|s| {
            let badge = status_style(&s.status);
            let mut spans = vec![
                Span::raw(format!(" {:<14}", s.title)),
                Span::styled(format!(" {:<16}", s.status.label()), badge),
            ];
            if let Some(ev) = &s.last_event {
                spans.push(Span::styled(format!(" {ev}"), Style::default().fg(Color::Indexed(245))));
            }
            ListItem::new(Line::from(spans))
        })
        .collect();
    let list = List::new(items)
        .highlight_style(Style::default().bg(Color::Indexed(238)).add_modifier(Modifier::BOLD))
        .highlight_symbol("▶");
    let mut state = ListState::default().with_selected(Some(app.selected));
    frame.render_stateful_widget(list, area, &mut state);
}

fn status_style(status: &AgentStatus) -> Style {
    let color = match status {
        AgentStatus::WaitingForInput => Color::Yellow,
        AgentStatus::Working => Color::Green,
        AgentStatus::Failed | AgentStatus::Interrupted => Color::Red,
        AgentStatus::Exited { .. } => Color::Indexed(244),
        _ => Color::Cyan,
    };
    Style::default().fg(color)
}

fn draw_terminal(frame: &mut Frame, app: &App, area: Rect) {
    let lines: Vec<Line> = app
        .term
        .lines
        .iter()
        .take(area.height as usize)
        .map(|row| Line::from(row.iter().map(|s| Span::styled(s.text.as_str(), style(&s.style))).collect::<Vec<_>>()))
        .collect();
    frame.render_widget(Paragraph::new(lines), area);
    let c = app.term.cursor;
    if c.visible && c.row < area.height && c.col < area.width {
        frame.set_cursor_position(Position { x: area.x + c.col, y: area.y + c.row });
    }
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
    use ratatui::{backend::TestBackend, Terminal};
    use tasktrail_proto::{DaemonMsg, SessionInfo};

    #[test]
    fn draws_the_session_list_and_a_live_window() {
        let mut app = App::new(None, None);
        let info = SessionInfo {
            id: "s1".into(),
            title: "Claude 1".into(),
            status: AgentStatus::WaitingForInput,
            last_event: Some("Bash: cargo test".into()),
            claude_session_id: None,
        };
        app.on_daemon(DaemonMsg::Sessions { list: vec![info] });
        let mut term = Terminal::new(TestBackend::new(80, 6)).unwrap();
        term.draw(|f| draw(f, &app)).unwrap();
        let text = format!("{:?}", term.backend().buffer());
        assert!(text.contains("Claude 1") && text.contains("waiting for you"));

        app.open("s1".into());
        app.on_daemon(DaemonMsg::TermGrid {
            session: "s1".into(),
            cols: 80,
            rows: 4,
            lines: vec![vec![proto::Span { text: "hello agent".into(), style: CellStyle::default() }]],
            cursor: proto::Cursor { row: 0, col: 11, visible: true },
        });
        term.draw(|f| draw(f, &app)).unwrap();
        let text = format!("{:?}", term.backend().buffer());
        assert!(text.contains("hello agent") && text.contains("Ctrl+]"));
    }
}

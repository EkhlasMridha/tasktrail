//! `tasktrail -f TK-0084,TT-3 [-p financfy]` and `tasktrail task find`: where tasks are,
//! across every project the daemon knows (PLAN-29, 29.3a). In a terminal it draws a small
//! table under the prompt (Ratatui's inline viewport); piped, or with `--json`, it prints.

use std::io::{stdout, IsTerminal};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use ratatui::backend::{Backend, CrosstermBackend};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Cell, Paragraph, Row, Table, TableState};
use ratatui::{Frame, Terminal, TerminalOptions, Viewport};
use tasktrail_client::conn::{self, Connected};
use tasktrail_client::width as tw;
use tasktrail_proto::{ClientKind, ClientMsg, DaemonMsg, FoundCard, ProjectEntry};

use crate::backend::Pinned;

/// A VivaOS import runs Claude: it can take a while.
const IMPORT_SECS: u64 = 180;

/// What was searched and what came back.
struct Search {
    hits: Vec<FoundCard>,
    searched: u32,
    /// The project names `-p` kept to, as the daemon names them.
    only: Vec<String>,
}

/// `tasktrail -f`: the inline table in a terminal, else plain text or JSON.
pub fn run(ids: Vec<String>, projects: Vec<String>, json: bool) -> Result<()> {
    let ids = clean(ids);
    if ids.is_empty() {
        bail!("give the tasks to find, like -f TK-0084,TT-3");
    }
    if json || !stdout().is_terminal() {
        return run_plain(ids, projects, json);
    }
    let rt = crate::runtime()?;
    let projects = clean(projects);
    let mut search = rt.block_on(search(&ids, &projects))?;
    let height = (search.hits.len() as u16 + 3).min(crossterm::terminal::size().map(|(_, h)| h).unwrap_or(24).max(4));
    enable_raw_mode()?;
    let terminal = match Terminal::with_options(Pinned::new(CrosstermBackend::new(stdout())), TerminalOptions { viewport: Viewport::Inline(height) }) {
        Ok(t) => t,
        // A terminal that doesn't say where its cursor is: the plain table instead.
        Err(_) => {
            disable_raw_mode()?;
            println!("{}", title_line(ids.len(), search.searched, &search.only));
            print!("{}", plain_table(&search.hits));
            return exit_for(&search.hits);
        }
    };
    let open = interactive(terminal, &rt, &ids, &projects, &mut search);
    let _ = disable_raw_mode();
    let open = open?;
    drop(rt);
    match open {
        Some((path, card)) => crate::tui::run_on_card(path, card),
        None => exit_for(&search.hits),
    }
}

/// `tasktrail open tasktrail://card/<project>/<id>`: the board of that project, on that card.
pub fn open_card_link(project: String, card: String) -> Result<()> {
    let path = crate::runtime()?.block_on(async {
        let mut c = conn::connect(ClientKind::Tool, "open", true).await?;
        c.link.send(ClientMsg::ListProjects);
        let list = crate::project::wait(&mut c, |m| match m {
            DaemonMsg::Projects { list } => Some(list),
            _ => None,
        })
        .await?;
        match list.into_iter().find(|p| p.id == project) {
            Some(p) => Ok(p.repo_path),
            None => bail!("no project {project} in TaskTrail"),
        }
    })?;
    crate::tui::run_on_card(path, card)
}

/// The same search, always as text or JSON (`tasktrail task find`, and `-f` when piped).
pub fn run_plain(ids: Vec<String>, projects: Vec<String>, json: bool) -> Result<()> {
    let ids = clean(ids);
    if ids.is_empty() {
        bail!("give the tasks to find, like TK-0084,TT-3");
    }
    let projects = clean(projects);
    let search = crate::runtime()?.block_on(search(&ids, &projects))?;
    if json {
        println!("{}", serde_json::to_string_pretty(&serde_json::json!({ "searched": search.searched, "hits": search.hits }))?);
    } else {
        println!("{}", title_line(ids.len(), search.searched, &search.only));
        print!("{}", plain_table(&search.hits));
    }
    exit_for(&search.hits)
}

/// Exit code 0 when every id was found, 3 when some were not (2, an unknown project, exits
/// earlier).
fn exit_for(hits: &[FoundCard]) -> Result<()> {
    if hits.iter().any(|h| h.card.is_none()) {
        std::process::exit(3);
    }
    Ok(())
}

/// Splits on commas too (a value may be "TK-1, TT-3"), drops blanks.
fn clean(list: Vec<String>) -> Vec<String> {
    list.iter().flat_map(|s| s.split(',')).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
}

async fn search(ids: &[String], projects: &[String]) -> Result<Search> {
    let mut c = conn::connect(ClientKind::Tool, "find", true).await?;
    let (only_ids, only) = if projects.is_empty() {
        (Vec::new(), Vec::new())
    } else {
        c.link.send(ClientMsg::ListProjects);
        let list = crate::project::wait(&mut c, |m| match m {
            DaemonMsg::Projects { list } => Some(list),
            _ => None,
        })
        .await?;
        match pick_projects(&list, projects) {
            Ok(picked) => (picked.iter().map(|p| p.id.clone()).collect(), picked.iter().map(|p| p.name.clone()).collect()),
            Err(message) => {
                eprintln!("{message}");
                std::process::exit(2);
            }
        }
    };
    c.link.send(ClientMsg::FindCards { ids: ids.to_vec(), projects: only_ids });
    let (hits, searched) = crate::project::wait(&mut c, |m| match m {
        DaemonMsg::Found { hits, searched } => Some((hits, searched)),
        _ => None,
    })
    .await?;
    Ok(Search { hits, searched, only })
}

/// The projects `-p` names: by name or by the name of its folder, case ignored. A name
/// that matches none stops the search with the list of names.
fn pick_projects<'a>(list: &'a [ProjectEntry], wanted: &[String]) -> Result<Vec<&'a ProjectEntry>, String> {
    let mut out: Vec<&ProjectEntry> = Vec::new();
    for w in wanted {
        let hits: Vec<&ProjectEntry> = list.iter().filter(|p| p.name.eq_ignore_ascii_case(w) || folder_name(&p.repo_path).eq_ignore_ascii_case(w)).collect();
        if hits.is_empty() {
            let names: Vec<&str> = list.iter().map(|p| p.name.as_str()).collect();
            let known = if names.is_empty() { "none yet".to_string() } else { names.join(", ") };
            return Err(format!("no project {w}. Projects: {known}"));
        }
        for p in hits {
            if !out.iter().any(|o| o.id == p.id) {
                out.push(p);
            }
        }
    }
    Ok(out)
}

fn folder_name(path: &str) -> &str {
    path.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or(path)
}

/// "3 tasks · in financfy", or "3 tasks · in 6 projects".
fn title_line(ids: usize, searched: u32, only: &[String]) -> String {
    let tasks = if ids == 1 { "1 task".to_string() } else { format!("{ids} tasks") };
    let place = if !only.is_empty() {
        only.join(", ")
    } else if searched == 1 {
        "1 project".to_string()
    } else {
        format!("{searched} projects")
    };
    format!("{tasks} · in {place}")
}

const HEADERS: [&str; 5] = ["Task", "Title", "Project", "Board", "Branch / merged"];

/// The row's cells: Task, Title, Project, Board, Branch / merged.
fn cells(hit: &FoundCard) -> [String; 5] {
    match &hit.card {
        None => [hit.asked.to_uppercase(), "—".into(), "—".into(), "not on any board".into(), String::new()],
        Some(c) => {
            let mut branch = c.branch.clone().unwrap_or_else(|| "—".into());
            if !c.merged.is_empty() {
                branch = format!("{branch} · ✓ {}", c.merged.join(", "));
            }
            if let Some(e) = &c.editor {
                branch = format!("{branch} · open in {e}");
            }
            [c.code.clone(), c.title.clone(), c.project_name.clone(), c.board.clone(), branch]
        }
    }
}

fn plain_table(hits: &[FoundCard]) -> String {
    let rows: Vec<[String; 5]> = hits.iter().map(cells).collect();
    let mut widths = HEADERS.map(|h| h.chars().count());
    for r in &rows {
        for (w, c) in widths.iter_mut().zip(r) {
            *w = (*w).max(tw::width(c));
        }
    }
    let line = |cells: [&str; 5]| -> String {
        let mut s = String::new();
        for (i, c) in cells.iter().enumerate() {
            if i == 4 {
                s.push_str(c);
            } else {
                s.push_str(&tw::pad(c, widths[i] + 3));
            }
        }
        s.trim_end().to_string() + "\n"
    };
    let mut out = line(HEADERS);
    for r in &rows {
        out.push_str(&line([&r[0], &r[1], &r[2], &r[3], &r[4]]));
    }
    out
}

/// What the inline view shows.
struct View<'a> {
    title: String,
    hits: &'a [FoundCard],
    selected: usize,
    /// One line of feedback (an import's result) in place of the key help.
    message: Option<String>,
    /// Drawn for the last time, to stay in the terminal: no selection, no help.
    leaving: bool,
}

fn draw(f: &mut Frame, v: &View) {
    let [top, table, help] = Layout::vertical([Constraint::Length(1), Constraint::Min(1), Constraint::Length(1)]).areas(f.area());
    f.render_widget(Paragraph::new(Line::styled(v.title.clone(), Style::new().add_modifier(Modifier::BOLD))), top);
    let rows: Vec<Row> = v
        .hits
        .iter()
        .map(|h| {
            let c = cells(h);
            let style = if h.card.is_none() { Style::new().fg(Color::DarkGray) } else { Style::new() };
            Row::new(c.into_iter().map(Cell::from).collect::<Vec<_>>()).style(style)
        })
        .collect();
    let widths = [Constraint::Length(10), Constraint::Fill(3), Constraint::Length(14), Constraint::Length(20), Constraint::Fill(2)];
    let t = Table::new(rows, widths)
        .header(Row::new(HEADERS).style(Style::new().add_modifier(Modifier::BOLD)))
        .row_highlight_style(Style::new().add_modifier(Modifier::REVERSED));
    let mut state = TableState::default();
    if !v.leaving {
        state.select(Some(v.selected));
    }
    f.render_stateful_widget(t, table, &mut state);
    if v.leaving {
        return;
    }
    let text = v.message.clone().unwrap_or_else(|| help_line(v.hits.get(v.selected)));
    f.render_widget(Paragraph::new(Line::styled(text, Style::new().fg(Color::DarkGray))), help);
}

fn help_line(hit: Option<&FoundCard>) -> String {
    match hit {
        Some(h) if h.card.is_none() && tasktrail_proto::is_tracker_code(&h.asked.to_uppercase()) => {
            "↑↓ select · i import it into this folder's project · q leave".into()
        }
        Some(h) if h.card.is_none() => "↑↓ select · q leave".into(),
        _ => "↑↓ select · Enter open on the board · q leave".into(),
    }
}

/// The keys of the inline view. `Some((repo, card))`: open the board on that card.
type Inline = Terminal<Pinned<CrosstermBackend<std::io::Stdout>>>;

fn interactive(mut terminal: Inline, rt: &tokio::runtime::Runtime, ids: &[String], projects: &[String], search: &mut Search) -> Result<Option<(String, String)>> {
    let mut selected = 0usize;
    let mut message: Option<String> = None;
    let result = loop {
        let view = View { title: title_line(ids.len(), search.searched, &search.only), hits: &search.hits, selected, message: message.clone(), leaving: false };
        terminal.draw(|f| draw(f, &view))?;
        if !event::poll(Duration::from_secs(3600))? {
            continue;
        }
        let Event::Key(k) = event::read()? else { continue };
        if k.kind == KeyEventKind::Release {
            continue;
        }
        message = None;
        match k.code {
            KeyCode::Char('q') | KeyCode::Esc => break None,
            KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => break None,
            KeyCode::Up | KeyCode::Char('k') => selected = selected.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => selected = (selected + 1).min(search.hits.len().saturating_sub(1)),
            KeyCode::Enter => {
                if let Some(c) = search.hits.get(selected).and_then(|h| h.card.as_ref()) {
                    break Some((c.repo_path.clone(), c.id.clone()));
                }
            }
            KeyCode::Char('i') => {
                let Some(hit) = search.hits.get(selected).filter(|h| h.card.is_none()) else { continue };
                let code = hit.asked.to_uppercase();
                if !tasktrail_proto::is_tracker_code(&code) {
                    message = Some(format!("{code} is not a VivaOS code: only those can be imported."));
                    continue;
                }
                message = Some(format!("Importing {code} from VivaOS…"));
                let view = View { title: title_line(ids.len(), search.searched, &search.only), hits: &search.hits, selected, message: message.clone(), leaving: false };
                terminal.draw(|f| draw(f, &view))?;
                message = Some(match rt.block_on(import(&code)) {
                    Ok(said) => {
                        if let Ok(again) = rt.block_on(self::search(ids, projects)) {
                            *search = again;
                        }
                        said
                    }
                    Err(e) => format!("{e:#}"),
                });
                selected = selected.min(search.hits.len().saturating_sub(1));
            }
            _ => {}
        }
    };
    // The table stays printed under the prompt.
    let view = View { title: title_line(ids.len(), search.searched, &search.only), hits: &search.hits, selected, message: None, leaving: true };
    terminal.draw(|f| draw(f, &view))?;
    let bottom = terminal.get_frame().area().bottom();
    let _ = terminal.backend_mut().set_cursor_position((0, bottom.saturating_sub(1)));
    let _ = disable_raw_mode();
    println!();
    Ok(result)
}

/// `i`: the VivaOS code onto To do in the current folder's project.
async fn import(code: &str) -> Result<String> {
    let (mut c, view): (Connected, _) = crate::project::open().await.context("the current folder")?;
    if view.meta.settings.adapter != tasktrail_proto::Adapter::Vivaos {
        bail!("{} doesn't use the VivaOS adapter, so {code} can't be imported here.", view.meta.name);
    }
    c.link.send(ClientMsg::FetchCard { project: view.meta.id.clone(), item: tasktrail_proto::TrackerRef::code(code) });
    let name = view.meta.name.clone();
    tokio::time::timeout(Duration::from_secs(IMPORT_SECS), async {
        while let Some(m) = c.inbox.recv().await {
            match m {
                DaemonMsg::CardChanged { card, .. } if card.tags().iter().any(|t| t == code) => return Ok(format!("{code} is on To do in {name}.")),
                DaemonMsg::FetchFailed { code: failed, message, .. } if failed == code => bail!("{message}"),
                DaemonMsg::Error { message } => bail!("{message}"),
                _ => {}
            }
        }
        bail!("the daemon closed the connection")
    })
    .await
    .context("VivaOS did not answer in time")?
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use tasktrail_proto::FoundIn;

    fn entry(id: &str, name: &str, path: &str) -> ProjectEntry {
        ProjectEntry { id: id.into(), name: name.into(), repo_path: path.into(), exists: true, running: 0, waiting: 0 }
    }

    fn found(asked: &str, code: &str, project: &str, merged: &[&str]) -> FoundCard {
        FoundCard {
            asked: asked.into(),
            card: Some(FoundIn {
                project: project.into(),
                project_name: project.into(),
                repo_path: format!("/r/{project}"),
                id: code.into(),
                code: code.into(),
                title: "Fix GRN filter".into(),
                board: "Work in Progress".into(),
                branch: Some(format!("feature/{code}")),
                merged: merged.iter().map(|s| s.to_string()).collect(),
                editor: None,
            }),
        }
    }

    #[test]
    fn projects_match_by_name_or_folder() {
        let list = vec![entry("1", "financfy", "/w/fin-api"), entry("2", "TaskTrail", "/w/tasktrail")];
        let got = pick_projects(&list, &["FIN-API".into(), "tasktrail".into(), "financfy".into()]).unwrap();
        assert_eq!(got.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["1", "2"]);
        assert_eq!(pick_projects(&list, &["shop-api".into()]).unwrap_err(), "no project shop-api. Projects: financfy, TaskTrail");
        assert_eq!(folder_name("C:\\w\\fin-api\\"), "fin-api");
    }

    #[test]
    fn the_title_says_what_was_searched() {
        assert_eq!(title_line(3, 1, &["financfy".into()]), "3 tasks · in financfy");
        assert_eq!(title_line(3, 6, &[]), "3 tasks · in 6 projects");
        assert_eq!(title_line(1, 1, &[]), "1 task · in 1 project");
        assert_eq!(clean(vec!["TK-1, tt-3".into(), " ".into(), "4".into()]), ["TK-1", "tt-3", "4"]);
    }

    #[test]
    fn rows_say_branch_merges_and_what_is_missing() {
        let hits = vec![found("tk-0084", "TK-0084", "financfy", &["dev"]), FoundCard { asked: "st-0050".into(), card: None }];
        assert_eq!(cells(&hits[0])[4], "feature/TK-0084 · ✓ dev");
        assert_eq!(cells(&hits[1]), ["ST-0050".to_string(), "—".into(), "—".into(), "not on any board".into(), String::new()]);
        let text = plain_table(&hits);
        let lines: Vec<&str> = text.lines().collect();
        assert!(lines[0].starts_with("Task "), "{text}");
        assert!(lines[1].starts_with("TK-0084") && lines[1].contains("financfy") && lines[1].ends_with("✓ dev"), "{text}");
        assert!(lines[2].contains("not on any board"));
        // The columns line up.
        assert_eq!(lines[0].find("Project"), lines[1].find("financfy"));
        assert!(help_line(hits.get(1)).contains("i import"));
        assert!(help_line(hits.first()).contains("Enter open"));
    }

    #[test]
    fn the_inline_view_draws_the_table() {
        let hits = vec![found("TK-0084", "TK-0084", "financfy", &[]), FoundCard { asked: "ST-0050".into(), card: None }];
        let mut t = Terminal::new(TestBackend::new(100, 5)).unwrap();
        let v = View { title: title_line(2, 6, &[]), hits: &hits, selected: 0, message: None, leaving: false };
        t.draw(|f| draw(f, &v)).unwrap();
        let screen: Vec<String> = (0..5).map(|y| (0..100).map(|x| t.backend().buffer()[(x, y)].symbol().to_string()).collect()).collect();
        assert!(screen[0].starts_with("2 tasks · in 6 projects"), "{screen:?}");
        assert!(screen[1].contains("Branch / merged"));
        assert!(screen[2].contains("TK-0084") && screen[2].contains("feature/TK-0084"));
        assert!(screen[3].contains("not on any board"));
        assert!(screen[4].contains("Enter open on the board"));
        let v = View { leaving: true, ..v };
        t.draw(|f| draw(f, &v)).unwrap();
        let last: String = (0..100).map(|x| t.backend().buffer()[(x, 4)].symbol().to_string()).collect();
        assert!(last.trim().is_empty(), "the help goes when leaving");
    }
}

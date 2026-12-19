//! The interactive front end: event loop, terminal setup, drawing on change only.

use std::io::stdout;
use std::time::{Duration, Instant};

use anyhow::Result;
use crossterm::event::{self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, Event};
use crossterm::execute;
use crossterm::terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use tasktrail_client::app::{App, Effect};
use tasktrail_client::conn::{self, Link};
use tasktrail_proto::{ClientKind, SessionId};
use tokio::sync::mpsc;

use crate::hits::Hits;
use crate::input::{self, Clicks};
use crate::ui;

/// At most one frame per 16 ms (PLAN.md, section 2: draw only on change, max 60 fps).
const FRAME: Duration = Duration::from_millis(16);
/// A spinner frame (see tiles.rs).
const SPIN: Duration = Duration::from_millis(100);
/// How often the task view's time panel is drawn again while the clock runs.
const MINUTE: Duration = Duration::from_secs(60);

pub fn run(open: Option<SessionId>) -> Result<()> {
    let cwd = std::env::current_dir().ok().map(|p| p.display().to_string());
    run_app(App::new(cwd, open))
}

/// The Background jobs screen on its own (`tasktrail jobs`, PLAN-32 32.3.9), so it can sit
/// in a terminal window of its own.
pub fn run_jobs() -> Result<()> {
    let mut app = App::default();
    app.screen = tasktrail_client::app::Screen::Jobs;
    app.jobs_screen.standalone = true;
    run_app(app)
}

/// The board of the project at `path`, opened on a card (PLAN-29, 29.3a).
pub fn run_on_card(path: String, card: String) -> Result<()> {
    run_app(App::on_card(path, card))
}

fn run_app(mut app: App) -> Result<()> {
    // The load test's frame log (PLAN-33, 33.3.3): off unless the variable names a file.
    tasktrail_core::metrics::init("TASKTRAIL_FRAME_LOG");
    let rt = crate::runtime()?;
    rt.block_on(async move {
        let connected = conn::connect(ClientKind::Ui, "tui", true).await?;
        if connected.started_daemon {
            app.message = Some("Started the TaskTrail daemon.".into());
        }

        let mut terminal = setup_terminal()?;
        let result = event_loop(&mut terminal, &mut app, connected.link, connected.inbox).await;
        restore_terminal();
        result
    })
}

type Term = Terminal<CrosstermBackend<std::io::Stdout>>;

fn setup_terminal() -> Result<Term> {
    enable_raw_mode()?;
    execute!(stdout(), EnterAlternateScreen)?;
    // Not every Windows console supports it; pasting still works without.
    let _ = execute!(stdout(), EnableBracketedPaste);
    // Clicks, drags and the wheel. Text is then selected with Shift held (Windows
    // Terminal, most others), as in any program that takes the mouse.
    let _ = execute!(stdout(), EnableMouseCapture);
    // Leave the terminal usable even if we panic.
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal();
        hook(info);
    }));
    Ok(Terminal::new(CrosstermBackend::new(stdout()))?)
}

fn restore_terminal() {
    let _ = execute!(stdout(), DisableMouseCapture, DisableBracketedPaste, LeaveAlternateScreen);
    let _ = disable_raw_mode();
}

async fn event_loop(
    terminal: &mut Term,
    app: &mut App,
    link: Link,
    mut inbox: mpsc::Receiver<tasktrail_proto::DaemonMsg>,
) -> Result<()> {
    // crossterm's reader blocks, so it gets its own thread.
    let (input_tx, mut input_rx) = mpsc::unbounded_channel::<Event>();
    std::thread::spawn(move || {
        while let Ok(ev) = event::read() {
            if input_tx.send(ev).is_err() {
                break;
            }
        }
    });

    let size = terminal.size()?;
    let area = ui::main_area(ratatui::layout::Rect::new(0, 0, size.width, size.height));
    let mut effects = app.set_term_area(area.width, area.height);
    effects.extend(app.on_connect());
    if apply(&link, app, effects) {
        return Ok(());
    }

    let mut dirty = true;
    let mut last_draw = Instant::now() - FRAME;
    // What the last frame drew where, for the mouse.
    let mut pointer = Pointer::default();
    loop {
        if dirty && last_draw.elapsed() >= FRAME {
            let timed = tasktrail_core::metrics::start();
            terminal.draw(|f| pointer.hits = ui::draw(f, app))?;
            if let Some(t) = timed {
                tasktrail_core::metrics::took("draw", t, format_args!(""));
            }
            last_draw = Instant::now();
            dirty = false;
        }
        let next_frame = tokio::time::Instant::from_std(last_draw + FRAME);

        tokio::select! {
            ev = input_rx.recv() => {
                let Some(ev) = ev else { return Ok(()) };
                if handle_input(terminal, app, &link, &mut pointer, ev)? { return Ok(()) }
                dirty = true;
            }
            msg = inbox.recv() => {
                let Some(msg) = msg else {
                    anyhow::bail!("lost the connection to the daemon");
                };
                let (effects, changed) = app.on_daemon(msg);
                dirty |= changed;
                if apply(&link, app, effects) { return Ok(()) }
            }
            _ = tokio::time::sleep_until(next_frame), if dirty => {}
            // Spinners on the board move while something is in flight.
            _ = tokio::time::sleep(SPIN), if !dirty && app.animating() => dirty = true,
            // The open task's time panel counts on while its clock runs.
            _ = tokio::time::sleep(MINUTE), if !dirty && app.time_ticking() => dirty = true,
        }

        // Take everything else that is already waiting before drawing once.
        while let Ok(ev) = input_rx.try_recv() {
            if handle_input(terminal, app, &link, &mut pointer, ev)? {
                return Ok(());
            }
            dirty = true;
        }
        while let Ok(msg) = inbox.try_recv() {
            let (effects, changed) = app.on_daemon(msg);
            dirty |= changed;
            if apply(&link, app, effects) {
                return Ok(());
            }
        }
    }
}

#[derive(Default)]
struct Pointer {
    hits: Hits,
    clicks: Clicks,
}

/// Returns true when the app should quit.
fn handle_input(terminal: &mut Term, app: &mut App, link: &Link, pointer: &mut Pointer, ev: Event) -> Result<bool> {
    let timed = tasktrail_core::metrics::start().filter(|_| matches!(ev, Event::Key(_)));
    let key = match &ev {
        Event::Key(k) if timed.is_some() => format!("{:?}", k.code),
        _ => String::new(),
    };
    let quit = handle_input_untimed(terminal, app, link, pointer, ev);
    if let Some(t) = timed {
        tasktrail_core::metrics::took("key", t, format_args!("code={}", key.replace(' ', "_")));
    }
    quit
}

fn handle_input_untimed(terminal: &mut Term, app: &mut App, link: &Link, pointer: &mut Pointer, ev: Event) -> Result<bool> {
    let effects = match ev {
        Event::Mouse(m) => match pointer.clicks.mouse(m, &pointer.hits, Instant::now()) {
            Some(mouse) => app.on_mouse(mouse),
            None => vec![],
        },
        Event::Key(k) => match input::key(k) {
            Some(key) => app.on_key(key),
            None => vec![],
        },
        Event::Paste(text) => app.on_paste(text),
        Event::Resize(w, h) => {
            terminal.autoresize()?;
            let area = ui::main_area(ratatui::layout::Rect::new(0, 0, w, h));
            app.set_term_area(area.width, area.height)
        }
        _ => vec![],
    };
    Ok(apply(link, app, effects))
}

/// Sends the messages and copies; returns true on `Quit`.
fn apply(link: &Link, app: &mut App, effects: Vec<Effect>) -> bool {
    for effect in effects {
        match effect {
            Effect::Send(msg) => {
                link.send(msg);
            }
            Effect::Copy(text) => {
                if let Err(e) = crate::clipboard::copy(&text) {
                    app.message = Some(format!("Copied, but no clipboard was reachable: {e}"));
                }
            }
            Effect::Quit => return true,
            Effect::OpenFolder(path) => {
                if let Err(e) = crate::tools::open_folder(&path) {
                    app.message = Some(format!("Couldn't open {path}: {e}"));
                }
            }
            Effect::NewWindow(args) => match crate::tools::new_window(&args) {
                Ok(()) => app.message = Some(format!("Opened `tasktrail {}` in a new window.", args.join(" "))),
                Err(e) => app.message = Some(format!("No terminal window could be opened ({e}): run `tasktrail {}` yourself.", args.join(" "))),
            },
        }
    }
    false
}

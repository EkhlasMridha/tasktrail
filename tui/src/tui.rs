//! The interactive front end: event loop, terminal setup, drawing on change only.

use std::io::stdout;
use std::time::{Duration, Instant};

use anyhow::Result;
use crossterm::event::{DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, Event};
use crossterm::execute;
use crossterm::terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use tasktrail_client::app::{App, Effect};
use tasktrail_client::conn::{self, Link};
use tasktrail_proto::{ClientKind, ClientMsg, SessionId};
use tokio::sync::mpsc;

use crate::backend::{FrameOut, Pinned};
use crate::hits::Hits;
use crate::input::{self, Clicks};
use crate::{paste, ui};

/// At most one frame per 16 ms (PLAN.md, section 2: draw only on change, max 60 fps).
const FRAME: Duration = Duration::from_millis(16);
/// The same with a live agent window open: a key's echo that comes just after a frame of the
/// agent's spinner shows as soon as it would in a terminal.
const LIVE_FRAME: Duration = Duration::from_millis(8);
/// Frames caused only by daemon messages (an agent's status, a queue move) come at most
/// this often while agents stream; keys and their frames go first and at once (PLAN-34
/// 34.3.1 step 7).
const DAEMON_FRAME: Duration = Duration::from_millis(50);
/// A daemon message this soon after a key is the key's answer: drawn at once.
const ANSWER: Duration = Duration::from_millis(300);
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

        let frame = FrameOut::default();
        let mut terminal = setup_terminal(frame.clone())?;
        let result = event_loop(&mut terminal, &frame, &mut app, connected.link, connected.inbox).await;
        restore_terminal();
        result
    })
}

type Term = Terminal<Pinned<CrosstermBackend<FrameOut>>>;

fn setup_terminal(frame: FrameOut) -> Result<Term> {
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
    Ok(Terminal::new(Pinned::new(CrosstermBackend::new(frame)))?)
}

fn restore_terminal() {
    let _ = execute!(stdout(), DisableMouseCapture, DisableBracketedPaste, LeaveAlternateScreen);
    let _ = disable_raw_mode();
}

async fn event_loop(
    terminal: &mut Term,
    frame: &FrameOut,
    app: &mut App,
    link: Link,
    mut inbox: mpsc::Receiver<tasktrail_proto::DaemonMsg>,
) -> Result<()> {
    // crossterm's reader blocks, so it gets its own thread.
    let (input_tx, mut input_rx) = mpsc::unbounded_channel::<Vec<Event>>();
    std::thread::spawn(move || {
        while let Ok(batch) = paste::read() {
            if input_tx.send(batch).is_err() {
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
    // The frame due is for a key, a click or a resize: drawn at the next FRAME.
    let mut urgent = true;
    // A live agent window, or a key pressed just now: the daemon's answer is what the key
    // waits for, so it is drawn at once too.
    let mut last_input = Instant::now();
    let mut last_draw = Instant::now() - DAEMON_FRAME;
    // What the last frame drew where, for the mouse.
    let mut pointer = Pointer::default();
    let mut timer = tasktrail_core::timer::FineTimer::default();
    loop {
        let live = app.attached.is_some();
        timer.set(live);
        let pace = match (urgent, live) {
            (true, true) => LIVE_FRAME,
            (true, false) => FRAME,
            _ => DAEMON_FRAME,
        };
        if dirty && last_draw.elapsed() >= pace {
            // Messages taken since the last frame fix the selection once, here (PLAN-34
            // 34.3.1 step 2): one board view per frame, not one per message.
            app.settle();
            let timed = tasktrail_core::metrics::start();
            app.tiles_built.set(0);
            app.tiles_shown.set(0);
            terminal.draw(|f| pointer.hits = ui::draw(f, app))?;
            frame.send(&mut stdout().lock())?;
            if let Some(t) = timed {
                tasktrail_core::metrics::took("draw", t, format_args!(""));
                // Tiles built against tiles shown (PLAN-34 34.3.9): only what fits is built.
                if app.tiles_built.get() > 0 {
                    let columns = app.columns().iter().filter(|c| !c.minimized).count();
                    tasktrail_core::metrics::line("tiles", 0, format_args!("built={} shown={} columns={columns}", app.tiles_built.get(), app.tiles_shown.get()));
                }
            }
            last_draw = Instant::now();
            dirty = false;
            urgent = false;
        }
        let next_frame = tokio::time::Instant::from_std(last_draw + pace);

        tokio::select! {
            batch = input_rx.recv() => {
                let Some(batch) = batch else { return Ok(()) };
                match handle_batch(terminal, app, &link, &mut pointer, batch)? {
                    After::Quit => return Ok(()),
                    After::Same => {}
                    After::Changed => {
                        dirty = true;
                        urgent = true;
                        last_input = Instant::now();
                    }
                }
            }
            msg = inbox.recv() => {
                let Some(msg) = msg else {
                    anyhow::bail!("lost the connection to the daemon");
                };
                let (effects, changed) = app.on_daemon_batched(msg);
                dirty |= changed;
                urgent |= changed && (app.attached.is_some() || last_input.elapsed() < ANSWER);
                if apply(&link, app, effects) { return Ok(()) }
            }
            _ = tokio::time::sleep_until(next_frame), if dirty => {}
            // Spinners on the board move while something is in flight (a live window has none).
            _ = tokio::time::sleep(SPIN), if !dirty && !live && app.animating() => dirty = true,
            // The open task's time panel counts on while its clock runs.
            _ = tokio::time::sleep(MINUTE), if !dirty && app.time_ticking() => dirty = true,
        }

        // Take everything else that is already waiting before drawing once.
        while let Ok(batch) = input_rx.try_recv() {
            match handle_batch(terminal, app, &link, &mut pointer, batch)? {
                After::Quit => return Ok(()),
                After::Same => {}
                After::Changed => {
                    dirty = true;
                    urgent = true;
                    last_input = Instant::now();
                }
            }
        }
        while let Ok(msg) = inbox.try_recv() {
            let (effects, changed) = app.on_daemon_batched(msg);
            dirty |= changed;
            urgent |= changed && (app.attached.is_some() || last_input.elapsed() < ANSWER);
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

/// What an input event leaves to do.
#[derive(Debug, PartialEq)]
enum After {
    Quit,
    /// Nothing on the screen: the pointer moved, a key was let go, or a key went to
    /// the live window's program, whose answer is drawn when it comes. A frame drawn now
    /// would only make that answer wait for the next one.
    Same,
    Changed,
}

/// Keys that came together. A live window gets them as they are, paste marks included: its
/// program looks for pastes itself.
fn handle_batch(terminal: &mut Term, app: &mut App, link: &Link, pointer: &mut Pointer, batch: Vec<Event>) -> Result<After> {
    let batch = if app.attached.is_some() { batch } else { paste::events(batch, app.takes_paste()) };
    let mut after = After::Same;
    for ev in batch {
        match handle_input(terminal, app, link, pointer, ev)? {
            After::Quit => return Ok(After::Quit),
            After::Changed => after = After::Changed,
            After::Same => {}
        }
    }
    Ok(after)
}

fn handle_input(terminal: &mut Term, app: &mut App, link: &Link, pointer: &mut Pointer, ev: Event) -> Result<After> {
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

fn handle_input_untimed(terminal: &mut Term, app: &mut App, link: &Link, pointer: &mut Pointer, ev: Event) -> Result<After> {
    let effects = match ev {
        Event::Mouse(m) => match pointer.clicks.mouse(m, &pointer.hits, Instant::now()) {
            Some(mouse) => app.on_mouse(mouse),
            None => return Ok(After::Same),
        },
        Event::Key(k) => match input::key(k) {
            Some(key) => app.on_key(key),
            None => return Ok(After::Same),
        },
        Event::Paste(text) => app.on_paste(text),
        Event::Resize(w, h) => {
            terminal.autoresize()?;
            let area = ui::main_area(ratatui::layout::Rect::new(0, 0, w, h));
            app.set_term_area(area.width, area.height)
        }
        _ => vec![],
    };
    let typed = only_typed(&effects);
    Ok(match apply(link, app, effects) {
        true => After::Quit,
        false if typed => After::Same,
        false => After::Changed,
    })
}

/// All it did was send bytes to the live window's program.
fn only_typed(effects: &[Effect]) -> bool {
    !effects.is_empty() && effects.iter().all(|e| matches!(e, Effect::Send(ClientMsg::TermInput { .. })))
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
            Effect::Paste => match crate::clipboard::text() {
                Ok(text) if text.is_empty() => app.message = Some("The clipboard holds no text".into()),
                Ok(text) => {
                    let effects = app.on_paste(text);
                    if apply(link, app, effects) {
                        return true;
                    }
                }
                Err(e) => app.message = Some(format!("Couldn't read the clipboard ({e}): use your terminal's paste key")),
            },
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_for_the_live_window_draws_no_frame() {
        let typed = || Effect::Send(ClientMsg::TermInput { session: "s1".into(), data: "a".into() });
        assert!(only_typed(&[typed()]));
        assert!(!only_typed(&[]), "a key that sends nothing may have changed the app");
        assert!(!only_typed(&[typed(), Effect::Send(ClientMsg::Detach { session: "s1".into() })]));
    }
}

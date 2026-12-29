//! `tasktraild`: the background daemon (PLAN.md, Step 5).
//!
//! One per user, for all repos. Started by `tasktrail` when needed, exits by itself once
//! no front end is open and nothing is running.

mod archive;
mod grid;
mod gate;
mod guard;
mod groups;
mod guests;
mod worktree_tags;
mod changes;
mod history;
mod hooks;
mod mem;
mod notify;
mod projects;
mod pty;
mod replies;
mod resolve;
mod server;
mod agents;
mod merges;
mod moves;
mod state;
mod linked;
mod tracker;
mod work;
mod worker_start;
mod after_turn;
mod browser;
mod capabilities;
mod providers;
mod watch;
mod gitwatch;
mod checks;
mod queue;
mod review;
mod sendback;
mod devurl;
mod deps;
mod shared;
mod board_events;
mod editor;
mod find;
mod tasktime;
mod worklog;
mod restart;
mod ops;
mod context;
mod switch;
mod limit;
mod slim;
mod trash;
mod ask;
mod jobs;
mod cli_history;
mod deleting;
mod lane;

use std::time::Duration;

use anyhow::{Context, Result};
use tracing::{error, info};

const DEFAULT_IDLE_EXIT_SECS: u64 = 30;
/// About 2 MB at 120 columns (a cell is ~36 bytes); older lines will go to disk.
const DEFAULT_SCROLLBACK: usize = 500;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("tasktraild {}", tasktrail_core::version());
        return;
    }
    let foreground = args.iter().any(|a| a == "--foreground");
    let idle_exit = flag_value(&args, "--idle-exit")
        .or_else(|| std::env::var("TASKTRAIL_IDLE_EXIT").ok())
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_IDLE_EXIT_SECS);
    let scrollback = std::env::var("TASKTRAIL_SCROLLBACK")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_SCROLLBACK);

    // The data folder first: a newly chosen one gets its data now, before anything uses it.
    let moved = tasktrail_core::paths::pin_data_dir();
    if let Err(e) = init_logging(foreground) {
        eprintln!("tasktraild: logging unavailable: {e:#}");
    }
    // The load test's timing lines (PLAN-33, 33.3.3): off unless the variable names a file.
    tasktrail_core::metrics::init("TASKTRAIL_METRICS");
    match moved {
        Ok(Some(note)) => info!("{note}"),
        Ok(None) => {}
        Err(e) => error!("the data folder couldn't be moved: {e:#}"),
    }
    let config = state::Config { idle_exit: Duration::from_secs(idle_exit), scrollback };
    // As the CLI does: the loop holds whole cards, on more than the main thread's 1 MB.
    let worker = std::thread::Builder::new().name("main".into()).stack_size(8 * 1024 * 1024).spawn(move || run(config)).expect("starting a thread");
    let result = worker.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic));
    if let Err(e) = result {
        error!("daemon stopped: {e:#}");
        eprintln!("tasktraild: {e:#}");
        std::process::exit(1);
    }
}

fn flag_value(args: &[String], flag: &str) -> Option<String> {
    args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1).cloned())
}

fn run(config: state::Config) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("tasktraild")
        .enable_all()
        .build()?;
    runtime.block_on(async move {
        let listener = match server::listen().await? {
            Some(l) => l,
            None => {
                info!("another daemon is already running");
                return Ok(());
            }
        };
        write_pid_file();
        rotate_log();
        info!(pid = std::process::id(), pipe = tasktrail_core::paths::pipe_name(), "daemon started");

        // Large enough for bursts, small enough that a flood of pty output waits
        // instead of growing memory.
        let (tx, rx) = tokio::sync::mpsc::channel(1024);
        // What agents wait on comes in on its own small lane, read first (PLAN-34 34.3.5).
        let (control_tx, control_rx) = tokio::sync::mpsc::channel(256);
        tokio::spawn(server::accept_loop(listener, server::Lanes { events: tx.clone(), control: control_tx }));
        state::Daemon::new(config, tx).run(rx, control_rx).await;
        Ok::<_, anyhow::Error>(())
    })?;
    remove_pid_file();
    info!("daemon exited");
    // Pty reader threads may still be blocked in a read; don't wait for them.
    std::process::exit(0);
}

/// `daemon.log` past this size at start becomes `daemon.log.1` (PLAN-30, 30.16).
const LOG_ROTATE_BYTES: u64 = 5 * 1024 * 1024;

/// The open `daemon.log`, so that it can be rotated once this is known to be the only daemon.
static LOG: std::sync::OnceLock<std::sync::Arc<std::sync::Mutex<std::fs::File>>> = std::sync::OnceLock::new();

struct LogWriter(std::sync::Arc<std::sync::Mutex<std::fs::File>>);

impl std::io::Write for LogWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).flush()
    }
}

fn open_log(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new().create(true).append(true).open(path)
}

fn init_logging(foreground: bool) -> Result<()> {
    let builder = tracing_subscriber::fmt().with_ansi(false).with_target(false);
    if foreground {
        builder.with_writer(std::io::stderr).init();
        return Ok(());
    }
    let dir = tasktrail_core::paths::daemon_dir();
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let file = std::sync::Arc::new(std::sync::Mutex::new(open_log(&dir.join("daemon.log")).context("opening daemon.log")?));
    let _ = LOG.set(file.clone());
    builder.with_writer(move || LogWriter(file.clone())).init();
    Ok(())
}

/// `log` over `limit` bytes becomes `log.1` (replacing the older one). Whether it did.
fn rotate_if_big(log: &std::path::Path, limit: u64) -> bool {
    let big = std::fs::metadata(log).is_ok_and(|m| m.len() > limit);
    big && std::fs::rename(log, log.with_extension("log.1")).is_ok()
}

/// Rotates `daemon.log` when it has grown big, once this daemon is the only one: the
/// writer moves to the new file, and nothing changes while it runs.
fn rotate_log() {
    let Some(file) = LOG.get() else { return };
    let path = tasktrail_core::paths::daemon_dir().join("daemon.log");
    let mut f = file.lock().unwrap_or_else(|e| e.into_inner());
    if rotate_if_big(&path, LOG_ROTATE_BYTES) {
        if let Ok(new) = open_log(&path) {
            *f = new;
        }
    }
}

fn write_pid_file() {
    let dir = tasktrail_core::paths::daemon_dir();
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(dir.join("daemon.pid"), std::process::id().to_string());
}

fn remove_pid_file() {
    let _ = std::fs::remove_file(tasktrail_core::paths::daemon_dir().join("daemon.pid"));
}

#[cfg(test)]
mod log_tests {
    #[test]
    fn a_big_daemon_log_is_rotated_and_a_small_one_left() {
        let dir = std::env::temp_dir().join(format!("tt-log-rotate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("daemon.log");
        std::fs::write(&log, "small").unwrap();
        assert!(!super::rotate_if_big(&log, 10));
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "small");
        std::fs::write(dir.join("daemon.log.1"), "older").unwrap();
        std::fs::write(&log, "x".repeat(20)).unwrap();
        assert!(super::rotate_if_big(&log, 10));
        assert!(!log.exists());
        assert_eq!(std::fs::read_to_string(dir.join("daemon.log.1")).unwrap(), "x".repeat(20), "the older one is replaced");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

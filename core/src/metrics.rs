//! Timing lines for the load test (PLAN-33, 33.3.3).
//!
//! Off unless a process turns it on with [`init`], which it does only when its own
//! environment variable names a file: `TASKTRAIL_METRICS` for the daemon,
//! `TASKTRAIL_FRAME_LOG` for the TUI. Off, every call here is one check of a static and
//! nothing else: no file, no clock read.
//!
//! One line per event, tab separated: the Unix time in milliseconds, the kind, the time it
//! took in microseconds (0 where it doesn't apply), then free `key=value` fields.

use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

struct Sink {
    out: std::io::BufWriter<std::fs::File>,
    last_flush: Instant,
}

static ON: AtomicBool = AtomicBool::new(false);
static SINK: OnceLock<Mutex<Sink>> = OnceLock::new();
/// Bytes and messages sent to the windows since the last tick (the daemon's count).
static BYTES_OUT: AtomicU64 = AtomicU64::new(0);
static MSGS_OUT: AtomicU64 = AtomicU64::new(0);

/// Turns the lines on when `var` names a file (appended to). Whether they are on.
pub fn init(var: &str) -> bool {
    let Some(path) = std::env::var_os(var).filter(|p| !p.is_empty()) else { return false };
    let path = std::path::PathBuf::from(path);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let Ok(file) = std::fs::OpenOptions::new().create(true).append(true).open(&path) else { return false };
    let sink = Sink { out: std::io::BufWriter::with_capacity(64 * 1024, file), last_flush: Instant::now() };
    if SINK.set(Mutex::new(sink)).is_ok() {
        ON.store(true, Ordering::Relaxed);
    }
    on()
}

/// The lines are on.
#[inline]
pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

fn now_ms() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

/// One line: `kind`, `us` microseconds, and `fields` (`key=value`, space separated).
pub fn line(kind: &str, us: u128, fields: std::fmt::Arguments) {
    if !on() {
        return;
    }
    let Some(sink) = SINK.get() else { return };
    let mut s = sink.lock().unwrap_or_else(|e| e.into_inner());
    let _ = writeln!(s.out, "{}\t{kind}\t{us}\t{fields}", now_ms());
    // Written out at least twice a second, so a killed process loses little.
    if s.last_flush.elapsed().as_millis() >= 500 {
        let _ = s.out.flush();
        s.last_flush = Instant::now();
    }
}

/// A line for something that started at `since`.
pub fn took(kind: &str, since: Instant, fields: std::fmt::Arguments) {
    if on() {
        line(kind, since.elapsed().as_micros(), fields);
    }
}

/// Now, when the lines are on (to time something with [`took`]).
#[inline]
pub fn start() -> Option<Instant> {
    on().then(Instant::now)
}

/// Writes out what is buffered.
pub fn flush() {
    if let Some(sink) = SINK.get() {
        let mut s = sink.lock().unwrap_or_else(|e| e.into_inner());
        let _ = s.out.flush();
        s.last_flush = Instant::now();
    }
}

/// The daemon sent `bytes` to a window.
#[inline]
pub fn sent(bytes: usize) {
    if on() {
        BYTES_OUT.fetch_add(bytes as u64, Ordering::Relaxed);
        MSGS_OUT.fetch_add(1, Ordering::Relaxed);
    }
}

/// Bytes and messages sent since the last call.
pub fn take_sent() -> (u64, u64) {
    (BYTES_OUT.swap(0, Ordering::Relaxed), MSGS_OUT.swap(0, Ordering::Relaxed))
}

/// Git processes started by this process since it began (PLAN-34 34.3.9), and by this
/// thread: a job that runs on one thread reads its own count before and after.
static GIT_TOTAL: AtomicU64 = AtomicU64::new(0);
thread_local! {
    static GIT_HERE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// This thread is the daemon's event loop (PLAN-34 34.3.3 item 5).
    static ON_LOOP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A git process starts (counted always: one add, no clock read).
#[inline]
#[track_caller]
pub fn git_started() {
    GIT_TOTAL.fetch_add(1, Ordering::Relaxed);
    GIT_HERE.with(|g| g.set(g.get() + 1));
    // In debug builds, git started on the daemon's loop is a slow call in the wrong place:
    // it says where, so the tests catch it before the PC does.
    // Release builds say it too while the load test's timing lines are on.
    if (cfg!(debug_assertions) || on()) && ON_LOOP.with(|l| l.get()) {
        let at = std::panic::Location::caller();
        // The daemon's own frames that led here: the helper the git ran in says little.
        // With line tables, their files and lines; without (release), their names.
        let trace = std::backtrace::Backtrace::force_capture().to_string();
        let mut from: Vec<String> = trace.lines().map(str::trim).filter(|l| l.starts_with("at ") && l.contains("daemon/src/")).take(3).map(String::from).collect();
        if from.is_empty() {
            from = trace
                .lines()
                .map(str::trim)
                .filter_map(|l| l.split_once(": ").map(|(_, f)| f))
                .filter(|f| f.starts_with("tasktraild::") && !f.contains("::state::Daemon::run"))
                .take(3)
                .map(|f| f.rsplit_once("::h").map_or(f, |(name, _)| name).to_string())
                .collect();
        }
        eprintln!("tasktraild: warning: git started on the event loop ({at}) from {}", from.join(" < "));
        tracing::warn!("git started on the event loop ({at}) from {}", from.join(" < "));
        line("git_on_loop", 0, format_args!("at={at} from={}", from.join("<").replace(' ', "")));
    }
}

/// Git processes started so far by the whole process.
pub fn git_total() -> u64 {
    GIT_TOTAL.load(Ordering::Relaxed)
}

/// Git processes started so far on this thread.
pub fn git_here() -> u64 {
    GIT_HERE.with(|g| g.get())
}

/// Marks this thread as the daemon's event loop (or not).
pub fn mark_loop(on: bool) {
    ON_LOOP.with(|l| l.set(on));
}

/// This thread is the daemon's event loop.
pub fn on_loop() -> bool {
    ON_LOOP.with(|l| l.get())
}

#[cfg(test)]
mod tests {
    #[test]
    fn off_without_its_variable() {
        // No process in the tests sets this name: nothing is turned on, and a line is a no-op.
        assert!(!super::init("TASKTRAIL_METRICS_TEST_NEVER_SET"));
        super::line("x", 1, format_args!("a=1"));
        super::sent(10);
        assert_eq!(super::take_sent(), (0, 0));
    }
}

/// Times a block: a line with `kind` when it is dropped (nothing when the lines are off).
pub struct Timer {
    kind: &'static str,
    started: Option<Instant>,
}

/// `let _t = metrics::timer("start_agent");` times the rest of the block.
#[inline]
pub fn timer(kind: &'static str) -> Timer {
    Timer { kind, started: start() }
}

impl Drop for Timer {
    fn drop(&mut self) {
        if let Some(t) = self.started {
            took(self.kind, t, format_args!(""));
        }
    }
}

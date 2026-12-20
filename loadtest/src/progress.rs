//! What a run says while it runs: one line per step on stderr, with the time since the
//! program started, so a run of minutes or hours is never silent. stdout keeps only the
//! results (the report paths), for scripts. stderr isn't buffered, so each line shows at
//! once, in a terminal, through a pipe or in `run-pc.ps1`'s log.

use std::io::Write;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

fn start() -> Instant {
    static START: OnceLock<Instant> = OnceLock::new();
    *START.get_or_init(Instant::now)
}

/// Starts the clock the lines show (the first line would start it too).
pub fn begin() {
    start();
}

/// `1:02:03` or `2:03`.
pub fn clock(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// `1 agent`, `3 agents`.
pub fn n(count: usize, word: &str) -> String {
    if count == 1 {
        format!("1 {word}")
    } else {
        format!("{count} {word}s")
    }
}

/// One line, at once.
pub fn say(msg: &str) {
    let at = clock(start().elapsed());
    let mut err = std::io::stderr().lock();
    for line in msg.lines() {
        let _ = writeln!(err, "[{at:>7}] {line}");
    }
    let _ = err.flush();
}

/// `say!("{n} cards")`, like `println!`.
#[macro_export]
macro_rules! say {
    ($($arg:tt)*) => { $crate::progress::say(&format!($($arg)*)) };
}

/// Sleeps `d`, saying what it waits for, and how much is left each minute of a long wait.
pub fn wait(d: Duration, what: &str) {
    if d >= Duration::from_secs(5) {
        say(&format!("{what}: waiting {}", clock(d)));
    }
    let end = Instant::now() + d;
    loop {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let step = left.min(Duration::from_secs(60));
        std::thread::sleep(step);
        let left = end.saturating_duration_since(Instant::now());
        if !left.is_zero() {
            say(&format!("{what}: {} left", clock(left)));
        }
    }
}

/// A line at most every `every`, for loops that check often.
pub struct Every {
    every: Duration,
    last: Option<Instant>,
}

impl Every {
    pub fn new(every: Duration) -> Every {
        Every { every, last: None }
    }

    /// True (and the clock restarts) when the last line was at least `every` ago, or
    /// never.
    pub fn due(&mut self) -> bool {
        if self.last.is_some_and(|l| l.elapsed() < self.every) {
            return false;
        }
        self.last = Some(Instant::now());
        true
    }

    /// Since the last line (a long time when there was none).
    pub fn since(&self) -> Duration {
        self.last.map(|l| l.elapsed()).unwrap_or(Duration::MAX)
    }

    /// A line was just said: the next is due `every` from now.
    pub fn restart(&mut self) {
        self.last = Some(Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_and_counts() {
        assert_eq!(clock(Duration::from_secs(5)), "0:05");
        assert_eq!(clock(Duration::from_secs(605)), "10:05");
        assert_eq!(clock(Duration::from_secs(3725)), "1:02:05");
        assert_eq!(n(1, "agent"), "1 agent");
        assert_eq!(n(0, "task"), "0 tasks");
    }

    #[test]
    fn every_waits_its_turn() {
        let mut e = Every::new(Duration::from_secs(60));
        assert!(e.due(), "the first is due");
        assert!(!e.due(), "the next waits a minute");
        assert!(e.since() < Duration::from_secs(1));
    }
}

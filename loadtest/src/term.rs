//! Drives the real TUI in a terminal of its own (PLAN-33, 33.3.3): `tasktrail` runs in a
//! pseudo-terminal (ConPTY on Windows) at 200×50; keys go in at human speed, and each is
//! timed until the terminal output stops changing for 5 ms, which is what the user sees
//! as the next frame. A `vt100` copy of the screen checks that the key did its job.

use std::io::{Read, Write};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use portable_pty::{native_pty_system, CommandBuilder, PtySize};

use crate::world::World;

pub const COLS: u16 = 200;
pub const ROWS: u16 = 50;
/// The output has been quiet this long: the frame is on screen.
pub const QUIET: Duration = Duration::from_millis(5);

pub struct Tui {
    child: Box<dyn portable_pty::Child + Send + Sync>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    rx: Receiver<(Instant, Vec<u8>)>,
    parser: vt100::Parser,
    pub started: Instant,
    _master: Box<dyn portable_pty::MasterPty + Send>,
}

#[derive(Clone, Debug)]
pub struct KeyTime {
    /// What was typed, as the report shows it.
    pub key: String,
    /// Key in → frame on screen; `None`: the screen didn't change within the wait.
    pub ms: Option<f64>,
    pub bytes: usize,
}

impl Tui {
    /// Starts `tasktrail` (the board of the fixture repo) with the world's variables
    /// and `extra` ones (the frame log).
    pub fn start(world: &World, extra: &[(String, String)]) -> Result<Tui> {
        let pty = native_pty_system();
        let pair = pty.openpty(PtySize { rows: ROWS, cols: COLS, pixel_width: 0, pixel_height: 0 }).context("opening a pseudo-terminal")?;
        let mut cmd = CommandBuilder::new(world.bins.exe("tasktrail"));
        cmd.cwd(world.repo());
        for (k, v) in world.env().into_iter().chain(extra.iter().cloned()) {
            cmd.env(k, v);
        }
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        let started = Instant::now();
        let child = pair.slave.spawn_command(cmd).context("starting tasktrail in the terminal")?;
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader()?;
        let writer: Arc<Mutex<Box<dyn Write + Send>>> = Arc::new(Mutex::new(pair.master.take_writer()?));
        let (tx, rx) = mpsc::channel();
        let answer = writer.clone();
        std::thread::spawn(move || {
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let at = Instant::now();
                        let chunk = buf[..n].to_vec();
                        // Answer the terminal's questions as a real terminal would, so the
                        // app never waits on them: cursor position and device attributes.
                        let text = String::from_utf8_lossy(&chunk);
                        if text.contains("\x1b[6n") {
                            let _ = answer.lock().map(|mut w| w.write_all(b"\x1b[1;1R").and_then(|_| w.flush()));
                        }
                        if text.contains("\x1b[c") || text.contains("\x1b[0c") {
                            let _ = answer.lock().map(|mut w| w.write_all(b"\x1b[?62;22c").and_then(|_| w.flush()));
                        }
                        if tx.send((at, chunk)).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        Ok(Tui { child, writer, rx, parser: vt100::Parser::new(ROWS, COLS, 0), started, _master: pair.master })
    }

    pub fn pid(&self) -> Option<u32> {
        self.child.process_id()
    }

    pub fn screen(&self) -> String {
        self.parser.screen().contents()
    }

    /// Takes in what has arrived, waiting up to `wait` for the first chunk. The time of
    /// the last chunk taken, if any.
    fn take(&mut self, wait: Duration) -> Option<(Instant, usize)> {
        match self.rx.recv_timeout(wait) {
            Ok((at, b)) => {
                self.parser.process(&b);
                let mut last = (at, b.len());
                while let Ok((at, b)) = self.rx.try_recv() {
                    self.parser.process(&b);
                    last = (at, last.1 + b.len());
                }
                Some(last)
            }
            Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => None,
        }
    }

    /// Waits until the screen holds `text`; the time from start.
    pub fn wait_for(&mut self, text: &str, timeout: Duration) -> Result<Duration> {
        let deadline = Instant::now() + timeout;
        loop {
            if self.screen().contains(text) {
                return Ok(self.started.elapsed());
            }
            if Instant::now() > deadline {
                bail!("the screen didn't show {text:?} within {timeout:?}; it shows:\n{}", self.screen());
            }
            self.take(Duration::from_millis(20));
        }
    }

    /// Reads until the output has been quiet for `quiet` (or `max` passed).
    pub fn settle(&mut self, quiet: Duration, max: Duration) {
        let end = Instant::now() + max;
        while Instant::now() < end && self.take(quiet).is_some() {}
    }

    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        let mut w = self.writer.lock().map_err(|_| anyhow::anyhow!("the terminal writer is gone"))?;
        w.write_all(bytes)?;
        w.flush()?;
        Ok(())
    }

    /// Types `bytes` and times it until the frame is on screen: the first output, then
    /// 5 ms of quiet. `None` when nothing changed within `wait`.
    pub fn key(&mut self, label: &str, bytes: &[u8], wait: Duration) -> Result<KeyTime> {
        // What was on its way before the key isn't the key's frame.
        self.settle(Duration::from_millis(3), Duration::from_millis(50));
        let t0 = Instant::now();
        self.write(bytes)?;
        let Some((mut last, mut n)) = self.take(wait) else {
            return Ok(KeyTime { key: label.into(), ms: None, bytes: 0 });
        };
        while let Some((at, more)) = self.take(QUIET) {
            last = at;
            n += more;
            if t0.elapsed() > wait * 4 {
                break;
            }
        }
        Ok(KeyTime { key: label.into(), ms: Some(last.duration_since(t0).as_secs_f64() * 1000.0), bytes: n })
    }

    /// Types without timing.
    pub fn send(&mut self, bytes: &[u8]) -> Result<()> {
        self.write(bytes)
    }

    pub fn quit(mut self) {
        let _ = self.write(b"q");
        let end = Instant::now() + Duration::from_secs(3);
        while Instant::now() < end {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            self.take(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The bytes a terminal sends for a key name used in the scripts.
pub fn key_bytes(name: &str) -> Vec<u8> {
    match name {
        "Enter" => b"\r".to_vec(),
        "Esc" => b"\x1b".to_vec(),
        "Backspace" => b"\x7f".to_vec(),
        "Up" => b"\x1b[A".to_vec(),
        "Down" => b"\x1b[B".to_vec(),
        "Right" => b"\x1b[C".to_vec(),
        "Left" => b"\x1b[D".to_vec(),
        "Ctrl+]" => vec![0x1d],
        s => s.as_bytes().to_vec(),
    }
}

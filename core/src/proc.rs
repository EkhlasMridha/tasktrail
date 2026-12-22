//! Starting helper programs (git, git-wt, scripts) from the daemon.
//!
//! The daemon has no console, so on Windows every console program it starts would open
//! a window of its own; [`command`] starts them without one, with no input.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};

thread_local! {
    /// Where this thread's commands are written down (a card's `shell.log`), if anywhere.
    static SHELL_LOG: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

/// Until the guard drops, every command [`git`] and [`run`] start on this thread is
/// written to `path`: the card's shell log.
pub fn log_to(path: PathBuf) -> LogGuard {
    LogGuard(SHELL_LOG.with(|l| l.borrow_mut().replace(path)))
}

pub struct LogGuard(Option<PathBuf>);

impl Drop for LogGuard {
    fn drop(&mut self) {
        SHELL_LOG.with(|l| *l.borrow_mut() = self.0.take());
    }
}

/// The log is cut to its last half when it passes this size.
const LOG_LIMIT: u64 = 1_000_000;
/// One command's output keeps this much.
const OUTPUT_LIMIT: usize = 4000;

/// UTC `YYYY-MM-DD HH:MM:SS` for a Unix time.
pub fn utc(secs: u64) -> String {
    let (days, rem) = (secs / 86_400, secs % 86_400);
    // Civil date from days since 1970-01-01 (Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// Writes one command to this thread's shell log, if it has one. Never fails the command.
fn record(line: &str, outcome: &str, took: Duration, output: &str) {
    use std::io::Write;
    let Some(path) = SHELL_LOG.with(|l| l.borrow().clone()) else { return };
    let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let mut text = format!("{} UTC  $ {line}\n  {outcome} · {} ms\n", utc(at), took.as_millis());
    let output = output.trim();
    if !output.is_empty() {
        let shown: String = output.chars().take(OUTPUT_LIMIT).collect();
        for l in shown.lines() {
            text.push_str("  | ");
            text.push_str(l);
            text.push(char::from(10));
        }
        if output.chars().count() > OUTPUT_LIMIT {
            text.push_str("  | … (cut)\n");
        }
    }
    text.push(char::from(10));
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > LOG_LIMIT) {
        if let Ok(old) = std::fs::read(&path) {
            let half = old.len() / 2;
            let start = old[half..].iter().position(|b| *b == 10).map_or(half, |i| half + i + 1);
            let _ = std::fs::write(&path, &old[start..]);
        }
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = f.write_all(text.as_bytes());
    }
}

/// A command as written in the log: program and arguments, in the folder it ran in.
fn describe(cmd: &Command) -> String {
    let mut parts = vec![cmd.get_program().to_string_lossy().into_owned()];
    parts.extend(cmd.get_args().map(|a| a.to_string_lossy().into_owned()));
    let line = parts.join(" ");
    match cmd.get_current_dir() {
        Some(d) => format!("{line}   (in {})", d.display()),
        None => line,
    }
}

#[track_caller]
pub fn command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    if program.as_ref() == "git" {
        crate::metrics::git_started();
    }
    let mut cmd = Command::new(program);
    cmd.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// A command line through the shell (`cmd /d /c` on Windows, `sh -c` elsewhere).
pub fn shell(line: &str) -> Command {
    if cfg!(windows) {
        let mut c = command("cmd.exe");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            c.arg("/d").arg("/s").arg("/c").raw_arg(format!("\"{line}\""));
        }
        c
    } else {
        let mut c = command("sh");
        c.arg("-c").arg(line);
        c
    }
}

/// Runs `git -C dir args...` and returns its output; fails with git's own message.
#[track_caller]
pub fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let start = Instant::now();
    let out = command("git").arg("-C").arg(dir).args(args).output().context("running git")?;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    record(&format!("git -C {} {}", dir.display(), args.join(" ")), &format!("exit {}", out.status.code().unwrap_or(-1)), start.elapsed(), &format!("{stdout}{stderr}"));
    if !out.status.success() {
        bail!("git {}: {}", args.join(" "), stderr.trim());
    }
    Ok(stdout)
}

/// As [`git`], with `input` on its standard input.
pub fn git_input(dir: &Path, args: &[&str], input: &str) -> Result<String> {
    use std::io::Write;
    let start = Instant::now();
    let mut child = command("git").arg("-C").arg(dir).args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().context("running git")?;
    let mut stdin = child.stdin.take().context("git's input")?;
    let input = input.to_string();
    // On its own thread: git answers while it still reads.
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let out = child.wait_with_output().context("running git")?;
    let _ = writer.join();
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    record(&format!("git -C {} {}", dir.display(), args.join(" ")), &format!("exit {}", out.status.code().unwrap_or(-1)), start.elapsed(), &format!("{stdout}{stderr}"));
    if !out.status.success() {
        bail!("git {}: {}", args.join(" "), stderr.trim());
    }
    Ok(stdout)
}

/// Runs a command to the end, at most `limit`; returns its combined output, or fails with it.
pub fn run(cmd: Command, limit: Duration) -> Result<String> {
    let (code, text) = run_code(cmd, limit)?;
    if code != Some(0) {
        bail!("{}", text.trim());
    }
    Ok(text)
}

/// As `run`, but a command that ran and failed is not an error: its exit code (`None`
/// when it had none) and its output come back.
pub fn run_code(mut cmd: Command, limit: Duration) -> Result<(Option<i32>, String)> {
    use std::io::Read;
    let line = describe(&cmd);
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().context("starting it")?;
    let mut out = child.stdout.take().expect("piped");
    let mut err = child.stderr.take().expect("piped");
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        s
    });
    let err_reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = err.read_to_string(&mut s);
        s
    });
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if start.elapsed() > limit {
            let _ = child.kill();
            record(&line, "gave up", start.elapsed(), "");
            bail!("gave up after {} s", limit.as_secs());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let text = reader.join().unwrap_or_default() + &err_reader.join().unwrap_or_default();
    record(&line, &format!("exit {}", status.code().unwrap_or(-1)), start.elapsed(), &text);
    Ok((if status.success() { Some(0) } else { status.code().filter(|c| *c != 0).or(Some(-1)) }, text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_dates() {
        assert_eq!(utc(0), "1970-01-01 00:00:00");
        assert_eq!(utc(1_797_283_126), "2026-12-14 21:18:46");
    }

    #[test]
    fn commands_are_logged_only_inside_a_scope() {
        let dir = std::env::temp_dir().join(format!("tt-shell-{}", std::process::id()));
        let log = dir.join("shell.log");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let _ = git(&dir, &["--version"]);
        assert!(!log.exists());
        {
            let _g = log_to(log.clone());
            git(&dir, &["--version"]).unwrap();
            assert!(git(&dir, &["rev-parse", "--verify", "nothing"]).is_err());
        }
        let _ = git(&dir, &["--version"]);
        let text = std::fs::read_to_string(&log).unwrap();
        assert_eq!(text.matches("$ git").count(), 2, "{text}");
        assert!(text.contains("exit 0") && text.contains("git version"), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

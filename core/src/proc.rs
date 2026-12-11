//! Starting helper programs (git, git-wt, scripts) from the daemon.
//!
//! The daemon has no console, so on Windows every console program it starts would open
//! a window of its own; [`command`] starts them without one, with no input.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};

pub fn command(program: impl AsRef<std::ffi::OsStr>) -> Command {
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
pub fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = command("git").arg("-C").arg(dir).args(args).output().context("running git")?;
    if !out.status.success() {
        bail!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Runs a command to the end, at most `limit`; returns its combined output, or fails with it.
pub fn run(mut cmd: Command, limit: Duration) -> Result<String> {
    use std::io::Read;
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
            bail!("gave up after {} s", limit.as_secs());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let text = reader.join().unwrap_or_default() + &err_reader.join().unwrap_or_default();
    if !status.success() {
        bail!("{}", text.trim());
    }
    Ok(text)
}

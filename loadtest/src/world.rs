//! A load-test world: one folder holding its own fixture repo, TaskTrail data folder,
//! Claude config folder and pipe name (PLAN-33, 33.3.3 and traps 1 to 3), so a run never
//! touches the user's real boards, Claude settings or repos.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};

/// Where the kit's programs and TaskTrail's are: next to `tasktrail-load` (one
/// `cargo build --release` puts them all in `target/release`), unless `--bin-dir` says.
#[derive(Clone, Debug)]
pub struct Bins {
    pub dir: PathBuf,
}

impl Bins {
    pub fn next_to_me() -> Bins {
        let me = std::env::current_exe().unwrap_or_default();
        Bins { dir: me.parent().map(Path::to_path_buf).unwrap_or_default() }
    }

    pub fn exe(&self, name: &str) -> PathBuf {
        self.dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
    }

    pub fn check(&self) -> Result<()> {
        for name in ["tasktrail", "tasktraild", "tasktrail-fake-agent"] {
            let p = self.exe(name);
            if !p.exists() {
                bail!("{} is missing: build with `cargo build --release --workspace` first (or give --bin-dir)", p.display());
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct World {
    /// The run folder; everything below belongs to the load test.
    pub root: PathBuf,
    pub bins: Bins,
}

impl World {
    pub fn new(root: impl Into<PathBuf>, bins: Bins) -> World {
        World { root: root.into(), bins }
    }

    /// The default parent of run folders: `%LOCALAPPDATA%\TaskTrail-load` on Windows,
    /// `~/.local/share/tasktrail-load` elsewhere.
    pub fn default_parent() -> PathBuf {
        if cfg!(windows) {
            if let Some(d) = std::env::var_os("LOCALAPPDATA") {
                return PathBuf::from(d).join("TaskTrail-load");
            }
        }
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        home.join(".local").join("share").join("tasktrail-load")
    }

    pub fn repo(&self) -> PathBuf {
        self.root.join("repo")
    }
    pub fn data(&self) -> PathBuf {
        self.root.join("data")
    }
    pub fn worktrees(&self) -> PathBuf {
        self.root.join("worktrees")
    }
    pub fn claude_home(&self) -> PathBuf {
        self.root.join("claude-home")
    }
    pub fn fake_log(&self) -> PathBuf {
        self.root.join("fake-agents.log")
    }
    pub fn checks_script(&self) -> PathBuf {
        self.root.join(if cfg!(windows) { "checks.cmd" } else { "checks.sh" })
    }

    /// The pipe this world's daemon listens on: from the folder's name, never the user's.
    pub fn pipe(&self) -> String {
        let name: String = self.root.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default().chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
        format!("tasktrail-load-{name}.sock")
    }

    /// The variables every process of the run gets. The harness sets them on itself too,
    /// so its own connection reaches this world's daemon only.
    pub fn env(&self) -> Vec<(String, String)> {
        let d = |p: PathBuf| p.display().to_string();
        vec![
            ("TASKTRAIL_DATA".into(), d(self.data())),
            ("TASKTRAIL_PIPE".into(), self.pipe()),
            ("CLAUDE_CONFIG_DIR".into(), d(self.claude_home())),
            ("TASKTRAIL_CLAUDE".into(), d(self.bins.exe("tasktrail-fake-agent"))),
            ("TASKTRAIL_OPENCODE".into(), d(self.root.join("no-opencode-here"))),
            ("TASKTRAIL_CODEX".into(), d(self.root.join("no-codex-here"))),
            ("TASKTRAIL_PORT_REGISTRY".into(), d(self.root.join("port-blocks.txt"))),
            ("TASKTRAIL_VIVASYNC_CONFIG".into(), d(self.root.join("vivasync.json"))),
            ("TASKTRAIL_NO_TOAST".into(), "1".into()),
            ("TASKTRAIL_NO_OPEN".into(), "1".into()),
            ("TASKTRAIL_IDLE_EXIT".into(), "86400".into()),
            ("FAKE_TASKTRAIL".into(), d(self.bins.exe("tasktrail"))),
            ("FAKE_LOG".into(), d(self.fake_log())),
        ]
    }

    /// Puts the world's variables on this process (before any thread or runtime starts).
    pub fn enter(&self) {
        for (k, v) in self.env() {
            std::env::set_var(k, v);
        }
    }

    pub fn command(&self, exe: &str) -> Command {
        let mut c = Command::new(self.bins.exe(exe));
        for (k, v) in self.env() {
            c.env(k, v);
        }
        c
    }

    /// `tasktrail <args>` in the fixture repo; fails with its output when it fails.
    pub fn tasktrail(&self, args: &[&str]) -> Result<String> {
        let out = self.command("tasktrail").current_dir(self.repo()).args(args).stdin(Stdio::null()).output().with_context(|| format!("running tasktrail {args:?}"))?;
        let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        if !out.status.success() {
            bail!("tasktrail {}: {}", args.join(" "), text.trim());
        }
        Ok(text)
    }

    pub fn daemon_pid(&self) -> Option<u32> {
        std::fs::read_to_string(self.data().join("daemon").join("daemon.pid")).ok().and_then(|s| s.trim().parse().ok())
    }

    /// A daemon answers on this world's pipe.
    pub fn daemon_answers(&self) -> bool {
        self.command("tasktrail").args(["daemon", "status"]).stdin(Stdio::null()).output().is_ok_and(|o| {
            let t = String::from_utf8_lossy(&o.stdout).to_lowercase();
            o.status.success() && !t.contains("not running")
        })
    }

    /// Starts this world's daemon. Refuses when one already answers on its pipe that the
    /// harness didn't start (trap 1): it might not be the load test's.
    pub fn start_daemon(&self, extra: &[(String, String)]) -> Result<Child> {
        if self.daemon_answers() {
            bail!("a daemon already answers on {}: stop it first (`tasktrail-load clean` or `tasktrail daemon stop` with TASKTRAIL_PIPE={})", self.pipe(), self.pipe());
        }
        let mut c = self.command("tasktraild");
        for (k, v) in extra {
            c.env(k, v);
        }
        let child = c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().context("starting tasktraild")?;
        let deadline = Instant::now() + Duration::from_secs(20);
        while !self.daemon_answers() {
            if Instant::now() > deadline {
                bail!("the load-test daemon didn't answer within 20 s");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(child)
    }

    /// Stops the daemon the polite way and waits for it to go.
    pub fn stop_daemon(&self) {
        let _ = self.command("tasktrail").args(["daemon", "stop"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
        let deadline = Instant::now() + Duration::from_secs(20);
        while self.daemon_answers() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Refuses a path outside the run folder (trap 3: worktrees only from the fixture repo).
    pub fn inside(&self, p: &Path) -> Result<()> {
        let root = self.root.canonicalize().unwrap_or(self.root.clone());
        let p = p.canonicalize().unwrap_or(p.to_path_buf());
        if !p.starts_with(&root) {
            bail!("{} is outside the run folder {}: the load test only works on its own fixture repo", p.display(), root.display());
        }
        Ok(())
    }
}

/// Kills a process and everything it started (agents under the daemon), as End task does.
pub fn kill_tree(pid: u32) {
    // Never 0 or 1: on Linux `kill -9 0` reaches the whole process group.
    if pid <= 1 {
        return;
    }
    if cfg!(windows) {
        let _ = Command::new("taskkill").args(["/T", "/F", "/PID", &pid.to_string()]).stdout(Stdio::null()).stderr(Stdio::null()).status();
    } else {
        let _ = Command::new("kill").args(["-9", &pid.to_string()]).stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
}

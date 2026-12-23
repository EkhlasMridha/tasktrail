//! `tasktrail-fake-agent`: stands in for Claude Code in the load test (PLAN-33, 33.3.2).
//!
//! TaskTrail starts it where it would start `claude` (`TASKTRAIL_CLAUDE` points here). It
//! learns its job from the environment TaskTrail gives every board agent
//! (`TASKTRAIL_ROLE`, `TASKTRAIL_CARD`, `TASKTRAIL_PROJECT`, `TASKTRAIL_SESSION`), and its
//! behaviour from `FAKE_*` variables the load test sets (or the same as flags, to run it
//! by hand). It spends no tokens and calls no model.
//!
//! What it does, as TaskTrail sees Claude:
//! - draws a screen of ANSI text at a set rate, with bursts;
//! - fires `UserPromptSubmit`, `PreToolUse`/`PostToolUse` and `Stop` through
//!   `tasktrail hook`, with the JSON Claude would send;
//! - the Worker edits files in its worktree and commits, then `tasktrail agent done`;
//!   the Reviewer runs `tasktrail agent approve --review -`; the Planner `tasktrail agent
//!   send` and `tasktrail agent done`;
//! - stays open after its turn, as Claude does, and answers what is typed in with a
//!   short turn; exits when TaskTrail stops it (or after its turn, `--exit-after-turn`);
//! - on purpose, a share of runs crash halfway, hang without hooks, or show Claude's
//!   usage-limit message (`--fail-rate`);
//! - holds and touches `--rss-mb` of memory, so 10 of them weigh what 10 Node CLIs do.
//!
//! Every step it takes goes to `FAKE_LOG` (when set), one tab-separated line each, for
//! the harness: hook round trips, when the turn started and ended, how it ended.

use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use tasktrail_loadtest::rng::Rng;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Role {
    Planner,
    Worker,
    Reviewer,
    Other,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Failure {
    None,
    Crash,
    Hang,
    Limit,
}

struct Profile {
    worker: (f64, f64),
    reviewer: (f64, f64),
    planner: (f64, f64),
    lines_per_sec: f64,
    burst_every: f64,
    burst_lines: u32,
}

fn profile(name: &str) -> Profile {
    match name {
        "normal" => Profile { worker: (180.0, 360.0), reviewer: (60.0, 120.0), planner: (60.0, 120.0), lines_per_sec: 20.0, burst_every: 45.0, burst_lines: 500 },
        "burst" => Profile { worker: (180.0, 360.0), reviewer: (60.0, 120.0), planner: (60.0, 120.0), lines_per_sec: 2000.0, burst_every: 20.0, burst_lines: 2000 },
        // "quick", and anything else.
        _ => Profile { worker: (20.0, 40.0), reviewer: (10.0, 20.0), planner: (10.0, 20.0), lines_per_sec: 20.0, burst_every: 45.0, burst_lines: 500 },
    }
}

struct Config {
    role: Role,
    card: String,
    session: String,
    agent_session: String,
    profile: String,
    seed: u64,
    rss_mb: usize,
    fail_rate: f64,
    exit_after_turn: bool,
    /// Multiplies every duration (0.1: ten times faster), for the kit's own tests.
    scale: f64,
    tools_per_min: f64,
    lines_per_sec: Option<f64>,
    log: Option<PathBuf>,
    /// Hooks go to this file as JSON lines instead of `tasktrail hook` (the kit's tests).
    hooks_to: Option<PathBuf>,
    tasktrail: PathBuf,
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

fn config() -> Config {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let has = |name: &str| args.iter().any(|a| a == name);
    let pick = |f: &str, e: &str| flag(f).or_else(|| env(e));
    let role = match pick("--role", "TASKTRAIL_ROLE").unwrap_or_default().to_lowercase().as_str() {
        "planner" => Role::Planner,
        "worker" => Role::Worker,
        "reviewer" => Role::Reviewer,
        _ => Role::Other,
    };
    let session = env("TASKTRAIL_SESSION").unwrap_or_else(|| format!("fake-{}", std::process::id()));
    // Claude is given `--session-id <uuid>` (or `--resume <uuid>`): the hooks carry it.
    let agent_session = flag("--session-id").or_else(|| flag("--resume")).unwrap_or_else(|| session.clone());
    let tasktrail = env("FAKE_TASKTRAIL").map(PathBuf::from).unwrap_or_else(|| {
        let me = std::env::current_exe().unwrap_or_default();
        me.with_file_name(format!("tasktrail{}", std::env::consts::EXE_SUFFIX))
    });
    Config {
        role,
        card: pick("--card", "TASKTRAIL_CARD").unwrap_or_default(),
        session,
        agent_session,
        profile: pick("--profile", "FAKE_PROFILE").unwrap_or_else(|| "quick".into()),
        seed: pick("--seed", "FAKE_SEED").and_then(|s| s.parse().ok()).unwrap_or(1),
        rss_mb: pick("--rss-mb", "FAKE_RSS_MB").and_then(|s| s.parse().ok()).unwrap_or(0),
        fail_rate: pick("--fail-rate", "FAKE_FAIL_RATE").and_then(|s| s.parse().ok()).unwrap_or(0.0),
        exit_after_turn: has("--exit-after-turn") || env("FAKE_EXIT_AFTER_TURN").is_some_and(|v| v != "0"),
        scale: pick("--scale", "FAKE_SCALE").and_then(|s| s.parse().ok()).unwrap_or(1.0),
        tools_per_min: pick("--tools-per-min", "FAKE_TOOLS_PER_MIN").and_then(|s| s.parse().ok()).unwrap_or(6.0),
        lines_per_sec: pick("--lines-per-sec", "FAKE_LINES_PER_SEC").and_then(|s| s.parse().ok()),
        log: pick("--log", "FAKE_LOG").map(PathBuf::from),
        hooks_to: pick("--hooks-to", "FAKE_HOOKS_TO").map(PathBuf::from),
        tasktrail,
    }
}

fn now_ms() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

struct Fake {
    c: Config,
    rng: Rng,
    out: std::io::Stdout,
    lines: u64,
    input: mpsc::Receiver<String>,
    _ballast: Vec<u8>,
}

impl Fake {
    fn log(&self, event: &str, detail: &str) {
        let Some(path) = &self.c.log else { return };
        let role = format!("{:?}", self.c.role).to_lowercase();
        let line = format!("{}\t{}\t{}\t{}\t{}\t{}\n", now_ms(), self.c.session, role, self.c.card, event, detail.replace(['\t', '\n'], " "));
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = f.write_all(line.as_bytes());
        }
    }

    /// One hook, as Claude fires it: `tasktrail hook` with the JSON on its standard input.
    fn hook(&mut self, event: &str, extra: serde_json::Value) {
        let mut json = serde_json::json!({
            "session_id": self.c.agent_session,
            "hook_event_name": event,
            "cwd": std::env::current_dir().map(|d| d.display().to_string()).unwrap_or_default(),
            "transcript_path": "",
        });
        if let (Some(obj), serde_json::Value::Object(more)) = (json.as_object_mut(), extra) {
            obj.extend(more);
        }
        let t = Instant::now();
        if let Some(path) = &self.c.hooks_to {
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                let _ = writeln!(f, "{json}");
            }
        } else {
            let child = Command::new(&self.c.tasktrail).arg("hook").stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
            if let Ok(mut child) = child {
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(json.to_string().as_bytes());
                }
                let _ = child.wait();
            }
        }
        self.log("hook", &format!("event={event} ms={:.2}", t.elapsed().as_secs_f64() * 1000.0));
    }

    /// `tasktrail agent <args>`: what Claude is told to run.
    fn agent(&mut self, args: &[&str]) -> bool {
        self.agent_with(args, "")
    }

    /// `text`: what the command reads from its standard input.
    fn agent_with(&mut self, args: &[&str], text: &str) -> bool {
        let t = Instant::now();
        let out = Command::new(&self.c.tasktrail).arg("agent").args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().and_then(|mut child| {
            // Closed once it is written, so the command sees its end.
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            child.wait_with_output()
        });
        let ok = out.as_ref().is_ok_and(|o| o.status.success());
        let said = out.map(|o| format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))).unwrap_or_else(|e| e.to_string());
        self.say(&format!("\x1b[2m$ tasktrail agent {}\x1b[0m {}", args.join(" "), said.trim()));
        self.log("agent", &format!("args={} ok={ok} ms={:.0} said={}", args.join("_"), t.elapsed().as_secs_f64() * 1000.0, said.trim()));
        ok
    }

    fn say(&mut self, text: &str) {
        let _ = writeln!(self.out, "{text}\r");
        let _ = self.out.flush();
        self.lines += 1;
    }

    fn noise_line(&mut self) -> String {
        const WORDS: [&str; 16] = ["reading", "the", "invoice", "export", "module", "checks", "tests", "routes", "handler", "schema", "migration", "cache", "queue", "board", "render", "parse"];
        let colour = 31 + self.rng.below(6);
        let n = 4 + self.rng.below(9) as usize;
        let words: Vec<&str> = (0..n).map(|_| WORDS[self.rng.below(WORDS.len() as u64) as usize]).collect();
        format!("\x1b[{colour}m●\x1b[0m {} \x1b[2m({} lines so far)\x1b[0m", words.join(" "), self.lines)
    }

    /// Prints and fires tool calls for `secs`, as a busy Claude does. `stop_at`: a
    /// fraction of the time where `on_stop` takes over (a planned failure, or work).
    fn busy(&mut self, secs: f64, work: &mut dyn FnMut(&mut Fake, f64)) {
        let p = profile(&self.c.profile);
        let lps = self.c.lines_per_sec.unwrap_or(p.lines_per_sec).max(0.1);
        let secs = secs * self.c.scale;
        let start = Instant::now();
        let tool_every = 60.0 / self.c.tools_per_min.max(0.1) * self.c.scale;
        let mut next_tool = tool_every * (0.3 + 0.7 * self.rng.unit());
        // Output per second stays as the profile says, whatever the scale.
        let mut next_burst = p.burst_every * (0.5 + self.rng.unit());
        // Lines are printed in small batches: at 2,000 a second, one write per line would
        // measure the fake, not TaskTrail.
        let tick = 0.05_f64;
        let per_tick = lps * tick;
        let mut owed = 0.0;
        loop {
            let el = start.elapsed().as_secs_f64();
            if el >= secs {
                break;
            }
            owed += per_tick;
            let mut batch = String::new();
            while owed >= 1.0 {
                batch.push_str(&self.noise_line());
                batch.push_str("\r\n");
                self.lines += 1;
                owed -= 1.0;
            }
            if el >= next_burst {
                for _ in 0..p.burst_lines {
                    batch.push_str(&self.noise_line());
                    batch.push_str("\r\n");
                    self.lines += 1;
                }
                next_burst += p.burst_every * (0.5 + self.rng.unit());
            }
            if !batch.is_empty() {
                let _ = self.out.write_all(batch.as_bytes());
                let _ = self.out.flush();
            }
            if el >= next_tool {
                let tool = ["Read", "Edit", "Bash", "Grep"][self.rng.below(4) as usize];
                self.hook("PreToolUse", serde_json::json!({ "tool_name": tool, "tool_input": { "file_path": "src/lib.rs" } }));
                work(self, el / secs.max(0.001));
                self.hook("PostToolUse", serde_json::json!({ "tool_name": tool, "tool_response": { "success": true } }));
                next_tool += tool_every * (0.5 + self.rng.unit());
            }
            std::thread::sleep(Duration::from_secs_f64(tick));
        }
    }

    /// The failure this run plays, if any: crash, hang and the usage limit each at
    /// `fail_rate`.
    fn failure(&mut self) -> Failure {
        let r = self.rng.unit();
        let f = self.c.fail_rate;
        if r < f {
            Failure::Crash
        } else if r < 2.0 * f {
            Failure::Hang
        } else if r < 3.0 * f {
            Failure::Limit
        } else {
            Failure::None
        }
    }

    /// Plays a failure halfway through the turn. Returns once the run can go on (after a
    /// usage limit's reset); never for a crash or a hang.
    fn fail(&mut self, f: Failure) {
        match f {
            Failure::None => {}
            Failure::Crash => {
                self.say("\x1b[31mError: the fake agent crashed on purpose\x1b[0m");
                self.log("exit", "how=crash code=1");
                std::process::exit(1);
            }
            Failure::Hang => {
                self.say("\x1b[2m(the fake agent hangs on purpose: no more output or hooks)\x1b[0m");
                self.log("hang", "");
                loop {
                    std::thread::sleep(Duration::from_secs(3600));
                }
            }
            Failure::Limit => {
                self.say("5-hour limit reached \u{2219} resets in 2m");
                self.log("limit", "");
                self.hook("StopFailure", serde_json::json!({ "error": "rate_limit" }));
                // TaskTrail types "carry on" at the reset.
                let line = self.input.recv().unwrap_or_default();
                self.log("limit-over", &format!("input={}", line.trim()));
                self.hook("UserPromptSubmit", serde_json::json!({ "prompt": line.trim() }));
            }
        }
    }

    fn git(&self, args: &[&str]) -> bool {
        Command::new("git")
            .args(["-c", "user.name=TaskTrail Load", "-c", "user.email=load@tasktrail.invalid", "-c", "commit.gpgsign=false"])
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    /// Edits one file in the worktree (a line appended to a file the repo has, or a new one).
    fn edit_a_file(&mut self, n: u32) {
        let files: Vec<String> = Command::new("git")
            .args(["ls-files", "src"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).lines().map(str::to_string).collect())
            .unwrap_or_default();
        let path = if files.is_empty() { PathBuf::from(format!("fake-{}-{n}.txt", self.c.card)) } else { PathBuf::from(&files[self.rng.below(files.len() as u64) as usize]) };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
            let _ = writeln!(f, "// {} edit {n} by the fake agent ({})", self.c.card, self.c.session);
        }
    }

    fn commit(&mut self, n: u32) {
        let ok = self.git(&["add", "-A"]) && self.git(&["commit", "-q", "-m", &format!("{} part {n}", self.c.card)]);
        self.log("commit", &format!("n={n} ok={ok}"));
    }

    fn worker_turn(&mut self, f: Failure) {
        let p = profile(&self.c.profile);
        let secs = self.rng.between(p.worker.0, p.worker.1);
        let edits = 3 + self.rng.below(8) as u32;
        let commits = 1 + self.rng.below(3) as u32;
        let mut edited = 0;
        let mut committed = 0;
        let mut failed = false;
        self.busy(secs, &mut |me: &mut Fake, done: f64| {
            if !failed && f != Failure::None && done >= 0.5 {
                failed = true;
                me.fail(f);
            }
            let want_edits = ((done * edits as f64).ceil() as u32).min(edits);
            while edited < want_edits {
                edited += 1;
                me.edit_a_file(edited);
            }
            let want_commits = ((done * commits as f64).floor() as u32).min(commits.saturating_sub(1));
            while committed < want_commits {
                committed += 1;
                me.commit(committed);
            }
        });
        if !failed && f != Failure::None {
            self.fail(f);
        }
        while edited < edits {
            edited += 1;
            self.edit_a_file(edited);
        }
        // With Commit & log on, the last changes are left for it to commit, as a Worker
        // that leaves the committing to Commit & log does.
        if env("FAKE_LEAVE_UNCOMMITTED").is_none() {
            self.commit(committed + 1);
        }
        self.agent(&["done"]);
    }

    fn reviewer_turn(&mut self, f: Failure) {
        let p = profile(&self.c.profile);
        let secs = self.rng.between(p.reviewer.0, p.reviewer.1);
        let mut failed = false;
        self.busy(secs, &mut |me: &mut Fake, done: f64| {
            if !failed && f != Failure::None && done >= 0.5 {
                failed = true;
                me.fail(f);
            }
        });
        if !failed && f != Failure::None {
            self.fail(f);
        }
        self.agent(&["tested", "--result", "passed"]);
        let block = r#"{"criteria":[{"text":"The module changed","result":"passed","evidence":"read it"}],"findings":[],"verdict":"approve"}"#;
        let review = format!("Verdict: approve\n\n# Review of {}\n\nThe fake Reviewer read the diff: it does what the plan says.\n\n```tasktrail-review\n{block}\n```\n", self.c.card);
        self.agent_with(&["approve", "--review", "-"], &review);
    }

    fn planner_turn(&mut self, f: Failure) {
        let p = profile(&self.c.profile);
        let secs = self.rng.between(p.planner.0, p.planner.1);
        let mut failed = false;
        self.busy(secs, &mut |me: &mut Fake, done: f64| {
            if !failed && f != Failure::None && done >= 0.5 {
                failed = true;
                me.fail(f);
            }
        });
        let plan = format!("# Plan for {}\n\n1. Change the module.\n2. Add a test.\n", self.c.card);
        self.agent_with(&["send"], &plan);
        self.agent(&["done"]);
    }

    fn run(&mut self) {
        self.log("start", &format!("pid={} profile={} rss_mb={}", std::process::id(), self.c.profile, self.c.rss_mb));
        self.say(&format!("\x1b[1m✻ Claude Code (fake)\x1b[0m  {:?} on {} · profile {}", self.c.role, self.c.card, self.c.profile));
        let f = self.failure();
        if f != Failure::None {
            self.log("plans-failure", &format!("{f:?}"));
        }
        self.hook("UserPromptSubmit", serde_json::json!({ "prompt": "(the task's prompt)" }));
        self.log("turn-start", "");
        match self.c.role {
            Role::Worker => self.worker_turn(f),
            Role::Reviewer => self.reviewer_turn(f),
            Role::Planner => self.planner_turn(f),
            // Commit & log (no board role): it commits what the Worker left.
            Role::Other => {
                self.busy(5.0, &mut |_, _| {});
                self.commit(1);
            }
        }
        // Written before the Stop hook: TaskTrail may stop the agent the moment it has it.
        self.log("turn-end", "");
        self.hook("Stop", serde_json::json!({ "stop_hook_active": false }));
        if self.c.exit_after_turn {
            self.log("exit", "how=after-turn code=0");
            return;
        }
        // Stays open, as Claude does: anything typed in gets a short turn.
        while let Ok(line) = self.input.recv() {
            self.log("input", &format!("text={}", line.trim()));
            self.hook("UserPromptSubmit", serde_json::json!({ "prompt": line.trim() }));
            self.busy(3.0, &mut |_, _| {});
            self.hook("Stop", serde_json::json!({ "stop_hook_active": false }));
        }
        self.log("exit", "how=input-closed code=0");
    }
}

fn main() {
    let c = config();
    if std::env::args().any(|a| a == "--version") {
        println!("2.0.0 (Claude Code, fake)");
        return;
    }
    let mut seed = c.seed;
    for b in c.session.bytes().chain(c.role_key().bytes()) {
        seed = seed.wrapping_mul(1_099_511_628_211).wrapping_add(b as u64);
    }
    // Memory ballast: held and touched, so it counts in the working set.
    let mut ballast = vec![0u8; c.rss_mb * 1024 * 1024];
    for i in (0..ballast.len()).step_by(4096) {
        ballast[i] = 1;
    }
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        for line in stdin.lock().lines() {
            match line {
                Ok(l) => {
                    if tx.send(l).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });
    let mut fake = Fake { c, rng: Rng::new(seed), out: std::io::stdout(), lines: 0, input: rx, _ballast: ballast };
    // The kit's own test of the failure rate: say which failure this run would play.
    if std::env::args().any(|a| a == "--plan-only") {
        println!("{:?}", fake.failure());
        return;
    }
    fake.run();
}

impl Config {
    fn role_key(&self) -> &'static str {
        match self.role {
            Role::Planner => "planner",
            Role::Worker => "worker",
            Role::Reviewer => "reviewer",
            Role::Other => "other",
        }
    }
}


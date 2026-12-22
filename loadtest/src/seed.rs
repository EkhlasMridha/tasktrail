//! The mock board (PLAN-33, 33.3.1): a fixture git repo and a TaskTrail data folder with
//! N cards spread the way a long-lived board looks, written straight to disk in
//! TaskTrail's own formats (`tasktrail-core`'s types and `Store`), so 10,000 cards take
//! seconds instead of the minutes 10,000 one-at-a-time adds would.
//!
//! The project itself is made the real way (`tasktrail init` against the world's own
//! daemon), so its id, registration and settings file are exactly what TaskTrail makes.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{bail, Context, Result};
use serde_json::json;
use tasktrail_core::model::{CardMeta, CardStage, Priority, Stage, TimelineEvent, PLANNING, PLAN_READY, READY, REVIEW, TODO};
use tasktrail_core::store::Store;

use crate::rng::Rng;
use crate::world::World;

#[derive(Clone, Debug)]
pub struct SeedOpts {
    pub cards: usize,
    pub seed: u64,
    /// Planning cards whose plan is written and waits for approval: the queue's cards.
    pub plan_ready: usize,
    /// Source files in the fixture repo.
    pub files: usize,
    /// Commits of history.
    pub commits: usize,
    /// A `package.json` with a few hundred packages (pick 4: off by default).
    pub deps: bool,
    /// Agents at once in the world's settings.
    pub max_workers: u32,
}

impl Default for SeedOpts {
    fn default() -> Self {
        SeedOpts { cards: 10_000, seed: 33, plan_ready: 150, files: 2000, commits: 200, deps: false, max_workers: 10 }
    }
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct SeedReport {
    pub project: String,
    pub cards: usize,
    pub per_board: BTreeMap<String, usize>,
    pub plan_ready: Vec<String>,
    pub secs: f64,
    pub data_bytes: u64,
    pub data_files: u64,
}

/// The seeded board's "now": 2026-12-11. Cards are made up to 120 days before it.
pub const BASE_TIME: u64 = 1_797_000_000;

const WORDS: &[&str] = &[
    "invoice", "export", "report", "login", "session", "token", "refresh", "cache", "queue", "board", "card", "filter", "search", "index", "schema", "migration", "billing",
    "payment", "refund", "receipt", "customer", "account", "profile", "avatar", "upload", "download", "import", "csv", "pdf", "email", "notify", "toast", "banner", "menu",
    "sidebar", "header", "footer", "layout", "theme", "dark", "mode", "chart", "graph", "table", "column", "row", "cell", "sort", "page", "scroll", "modal", "dialog", "form",
    "field", "validate", "error", "retry", "timeout", "socket", "stream", "worker", "thread", "lock", "mutex", "deadlock", "leak", "memory", "disk", "quota", "limit", "rate",
    "audit", "log", "trace", "metric", "alert", "health", "check", "deploy", "release", "build", "lint", "test", "flaky", "snapshot", "fixture", "mock", "stub", "api", "route",
    "handler", "middleware", "auth", "role", "permission", "admin", "tenant", "team", "invite", "member", "settings", "locale", "translate", "currency", "tax", "discount",
    "coupon", "cart", "checkout", "order", "shipping", "address", "map", "geo", "timezone", "calendar", "reminder", "schedule", "cron", "backup", "restore", "archive",
];

const VERBS: &[&str] = &["Fix", "Add", "Speed up", "Clean up", "Rework", "Show", "Hide", "Split", "Merge", "Cache", "Validate", "Test", "Document", "Move", "Rename"];

fn title(r: &mut Rng) -> String {
    let n = r.range(2, 4) as usize;
    let words: Vec<&str> = (0..n).map(|_| *r.pick(WORDS)).collect();
    format!("{} {}", r.pick(VERBS), words.join(" "))
}

fn text(r: &mut Rng, bytes: usize) -> String {
    let mut s = String::with_capacity(bytes + 64);
    let mut sentence = 0;
    while s.len() < bytes {
        let w = *r.pick(WORDS);
        if sentence == 0 {
            let mut c = w.chars();
            if let Some(f) = c.next() {
                s.extend(f.to_uppercase());
                s.push_str(c.as_str());
            }
        } else {
            s.push(' ');
            s.push_str(w);
        }
        sentence += 1;
        if sentence > 8 + r.below(10) as usize {
            s.push_str(". ");
            sentence = 0;
            if r.below(5) == 0 {
                s.push_str("\n\n");
            }
        }
    }
    s.push('\n');
    s
}

fn hex(r: &mut Rng) -> String {
    format!("{:016x}{:016x}{:08x}", r.next_u64(), r.next_u64(), r.next_u64() as u32)
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    git_at(dir, args, BASE_TIME)
}

/// `git` with the commit dates fixed, so the same seed makes the same commit ids.
fn git_at(dir: &Path, args: &[&str], at: u64) -> Result<String> {
    let date = format!("@{at} +0000");
    let out = Command::new("git")
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_DATE", &date)
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=TaskTrail Load", "-c", "user.email=load@tasktrail.invalid", "-c", "commit.gpgsign=false", "-c", "core.autocrlf=false"])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("git {args:?}"))?;
    if !out.status.success() {
        bail!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// The fixture repo: `files` small source files in a few folders, `commits` commits, a
/// `main` branch and a `dev` destination branch. Returns the commits, oldest first.
pub fn make_repo(world: &World, opts: &SeedOpts) -> Result<Vec<String>> {
    let repo = world.repo();
    std::fs::create_dir_all(&repo)?;
    world.inside(&repo)?;
    let mut r = Rng::new(opts.seed ^ 0xF1C7);
    git(&repo, &["init", "-q", "-b", "main"])?;
    let dirs = ["api", "billing", "board", "core", "export", "ui", "util", "auth", "jobs", "reports"];
    for i in 0..opts.files {
        let dir = repo.join("src").join(dirs[i % dirs.len()]);
        std::fs::create_dir_all(&dir)?;
        let body = format!("// {}\npub fn f{i}() -> u32 {{\n    {}\n}}\n", title(&mut r), r.below(1000));
        std::fs::write(dir.join(format!("m{i}.rs")), body)?;
    }
    std::fs::write(repo.join("README.md"), "# Load-test fixture\n\nMade by tasktrail-load; nothing here is real.\n")?;
    std::fs::write(repo.join(".gitignore"), "node_modules/\n")?;
    if opts.deps {
        // A few hundred packages, all small and widely used (pick 4: one extra S2 pass).
        let mut deps = serde_json::Map::new();
        for (name, v) in [
            ("lodash", "^4.17.21"), ("express", "^4.19.2"), ("react", "^18.3.1"), ("react-dom", "^18.3.1"), ("typescript", "^5.4.5"), ("eslint", "^8.57.0"),
            ("jest", "^29.7.0"), ("webpack", "^5.91.0"), ("axios", "^1.7.2"), ("dayjs", "^1.11.11"),
        ] {
            deps.insert(name.into(), json!(v));
        }
        std::fs::write(repo.join("package.json"), serde_json::to_string_pretty(&json!({ "name": "load-fixture", "version": "1.0.0", "private": true, "dependencies": deps }))?)?;
    }
    git(&repo, &["add", "-A"])?;
    let first = BASE_TIME - 200 * 86_400;
    git_at(&repo, &["commit", "-q", "-m", "First version of the fixture"], first)?;
    for c in 1..opts.commits {
        for _ in 0..r.range(1, 4) {
            let i = r.below(opts.files as u64) as usize;
            let path = repo.join("src").join(dirs[i % dirs.len()]).join(format!("m{i}.rs"));
            let mut f = std::fs::OpenOptions::new().append(true).open(&path)?;
            writeln!(f, "// change {c}")?;
        }
        git_at(&repo, &["commit", "-q", "-a", "-m", &title(&mut r)], first + c as u64 * 3600)?;
    }
    git(&repo, &["branch", "dev"])?;
    let list = git(&repo, &["rev-list", "--reverse", "main"])?;
    Ok(list.lines().map(str::to_string).collect())
}

/// How many cards go on each board for a board of `n` (33.3.1's table, scaled).
pub fn split(n: usize, plan_ready: usize) -> Vec<(&'static str, usize)> {
    let share = |pct: usize| n * pct / 1000;
    let planning = share(150).max(plan_ready.min(n));
    let review = share(50);
    let ready = share(50);
    let dev = share(150);
    let todo = n.saturating_sub(planning + review + ready + dev);
    vec![(TODO, todo), (PLANNING, planning), (REVIEW, review), (READY, ready), ("dev", dev)]
}

fn session(r: &mut Rng, n: u32, role: &str, at: u64) -> serde_json::Value {
    json!({
        "n": n, "role": role, "provider": "claude", "model": "", "session_id": hex(r), "started_at": at,
        "ended_at": at + r.range(60, 1800), "outcome": { "s": "done" }, "last": "Done: the work is committed",
    })
}

/// Seeds a world: the repo, the project (made by `tasktrail init` against the world's
/// own daemon, which is stopped again), then the cards written straight to disk.
pub fn seed(world: &World, opts: &SeedOpts) -> Result<SeedReport> {
    let started = std::time::Instant::now();
    if world.root.join("data").exists() || world.repo().exists() {
        bail!("{} has a world already: pick a new folder or `tasktrail-load clean` it", world.root.display());
    }
    std::fs::create_dir_all(&world.root)?;
    world.bins.check()?;
    let commits = make_repo(world, opts)?;
    std::fs::create_dir_all(world.claude_home())?;
    std::fs::create_dir_all(world.worktrees())?;
    // The checks: about 5 seconds, doing nothing (33.3.4, S2).
    if cfg!(windows) {
        std::fs::write(world.checks_script(), "@echo off\r\nping -n 6 127.0.0.1 >nul\r\nexit /b 0\r\n")?;
    } else {
        std::fs::write(world.checks_script(), "#!/bin/sh\nsleep 5\nexit 0\n")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(world.checks_script(), std::fs::Permissions::from_mode(0o755))?;
        }
    }

    // The project, made the real way.
    let mut daemon = world.start_daemon(&[])?;
    let made = world.tasktrail(&["init"]).and_then(|_| world.tasktrail(&["board", "add", "dev", "--stage", "dev"]));
    world.stop_daemon();
    let _ = daemon.kill();
    let _ = daemon.wait();
    made?;

    let store = Store::new(world.data());
    let project = store.projects().into_iter().next().context("tasktrail init registered no project")?.id;
    let mut state = store.load(&project)?;
    if state.board(&tasktrail_core::model::Board::destination_id("dev")).is_none() {
        state.add_destination("dev", Stage::Dev)?;
    }
    let dev_board = tasktrail_core::model::Board::destination_id("dev");

    // Settings: the run's own, never the user's (33.3.1).
    let mut settings = state.meta.settings.clone();
    settings.default_source = Some("main".into());
    settings.commit.auto = false;
    settings.commit.log_action = None;
    settings.checks.command = Some(world.checks_script().display().to_string());
    state.meta.settings = settings;
    store.save_meta(&state.meta)?;
    let mut global = store.global_settings();
    global.agents.max_workers = opts.max_workers;
    global.agents.resume_after_restart = true;
    global.agents.worker_start = Some(tasktrail_core::settings::WorkerStart::Never);
    store.save_global_settings(&global)?;

    // The cards.
    let mut r = Rng::new(opts.seed);
    // A fixed clock, so the same seed makes the same files on every run (33.5).
    let now = BASE_TIME;
    let mut refs = String::new();
    let mut n = 0usize;
    let mut per_board = BTreeMap::new();
    let mut plan_ready = Vec::new();
    for (board, count) in split(opts.cards, opts.plan_ready) {
        let home = if board == "dev" { dev_board.clone() } else { board.to_string() };
        per_board.insert(home.clone(), count);
        for k in 0..count {
            n += 1;
            let id = format!("TT-{n}");
            let created = now - r.range(3600, 120 * 86_400);
            let mut card = CardMeta { id: id.clone(), title: title(&mut r), home_board: home.clone(), created_at: created, updated_at: created + r.range(0, 3600 * 24), ..Default::default() };
            card.priority = match r.below(100) {
                0..=6 => Priority::High,
                7..=9 => Priority::Low,
                _ => Priority::Normal,
            };
            card.has_story = true;
            let story_len = r.range(1024, 3072) as usize;
            let story = text(&mut r, story_len);
            let dir = store.card_dir(&project, &id);
            std::fs::create_dir_all(dir.join("sessions"))?;
            std::fs::write(dir.join("story.md"), story)?;
            let mut events = vec![TimelineEvent { at: created, kind: "card".into(), detail: "added to To do".into() }];
            let extra_events = r.range(4, 39);
            let mut at = created;
            for _ in 0..extra_events {
                at += r.range(60, 86_400);
                events.push(TimelineEvent { at, kind: (*r.pick(&["agent", "move", "checks", "card", "git"])).into(), detail: format!("{} {}", r.pick(VERBS), r.pick(WORDS)) });
            }
            match board {
                TODO => {}
                PLANNING => {
                    card.stage = CardStage::Planning;
                    std::fs::write(dir.join("plan.md"), format!("# Plan\n\n{}", text(&mut r, 600)))?;
                    // The first `plan_ready` Planning cards wait for approval: the queue.
                    if k < opts.plan_ready {
                        // Normal priority, so the queue's order is first come (S3).
                        card.priority = Priority::Normal;
                        card.waits = Some(PLAN_READY.to_string());
                        card.agents = vec![serde_json::from_value(json!({ "role": "planner", "provider": "claude", "model": "", "session_id": hex(&mut r), "status": { "s": "done" }, "started_at": created }))?];
                        card.sessions = vec![serde_json::from_value(session(&mut r, 1, "planner", created))?];
                        plan_ready.push(id.clone());
                    }
                }
                _ => {
                    // Review, Ready to merge and dev: worked on, with a worktree record (its
                    // folder is gone), sessions and commits from the fixture's history.
                    card.stage = if board == "dev" { CardStage::Merged } else { CardStage::WorkInProgress };
                    let branch = format!("feature/{id}");
                    let tip = &commits[r.range(1, commits.len() as u64 - 1) as usize];
                    refs.push_str(&format!("create refs/heads/{branch} {tip}\n"));
                    card.workspace = Some(serde_json::from_value(json!({
                        "branch": branch, "worktree": world.worktrees().join(&id).display().to_string(),
                        "origin": { "kind": "new_from_source", "source": "main" }, "provider": "builtin",
                        "installed": true, "created": true, "missing": true,
                    }))?);
                    let mut sess = vec![session(&mut r, 1, "worker", created)];
                    for i in 1..r.range(1, 3) as u32 {
                        sess.push(session(&mut r, i + 1, if i % 2 == 1 { "reviewer" } else { "worker" }, created + 3600 * i as u64));
                    }
                    card.sessions = sess.into_iter().map(serde_json::from_value).collect::<Result<_, _>>()?;
                    card.agents = vec![serde_json::from_value(json!({ "role": "worker", "provider": "claude", "model": "", "session_id": hex(&mut r), "status": { "s": "done" }, "started_at": created }))?];
                    let c = r.range(2, 12) as usize;
                    card.commits = (0..c)
                        .map(|i| tasktrail_core::model::CommitRecord { hash: commits[(r.below(commits.len() as u64) as usize + i) % commits.len()].clone(), subject: title(&mut r), at: created + i as u64 * 600, gone: false })
                        .collect();
                    if board != REVIEW {
                        std::fs::write(dir.join("review.md"), format!("# Review\n\n{}", text(&mut r, 400)))?;
                    }
                    if board == "dev" {
                        let mut placements = vec![json!({ "branch": "dev", "state": { "s": "merged", "commit": tip }, "at": created + 7200 })];
                        // 300 of 1,500 are also in main.
                        if k < count / 5 {
                            placements.push(json!({ "branch": "main", "state": { "s": "merged", "commit": tip }, "at": created + 9000 }));
                        }
                        card.placements = placements.into_iter().map(serde_json::from_value).collect::<Result<_, _>>()?;
                    }
                    for s in &card.sessions {
                        std::fs::write(dir.join("sessions").join(format!("{}.log", s.n)), text(&mut r, 2048))?;
                    }
                }
            }
            let mut tl = String::new();
            for e in &events {
                tl.push_str(&serde_json::to_string(e)?);
                tl.push('\n');
            }
            std::fs::write(dir.join("timeline.jsonl"), tl)?;
            store.save_card(&project, &card)?;
            if let Some(b) = state.boards.iter_mut().find(|b| b.id == home) {
                b.card_ids.push(id.clone());
            }
        }
    }
    state.last_task = n as u32;
    store.save_boards(&state)?;
    if !refs.is_empty() {
        let mut child = Command::new("git").arg("-C").arg(world.repo()).args(["update-ref", "--stdin"]).stdin(Stdio::piped()).spawn()?;
        child.stdin.take().context("git stdin")?.write_all(refs.as_bytes())?;
        if !child.wait()?.success() {
            bail!("git update-ref failed");
        }
    }
    let (data_bytes, data_files) = crate::du(&world.data());
    let report = SeedReport { project, cards: n, per_board, plan_ready, secs: started.elapsed().as_secs_f64(), data_bytes, data_files };
    std::fs::write(world.root.join("seed.json"), serde_json::to_string_pretty(&report)?)?;
    Ok(report)
}

/// The seed a world was made with.
pub fn read_report(world: &World) -> Result<SeedReport> {
    let raw = std::fs::read_to_string(world.root.join("seed.json")).with_context(|| format!("{} isn't seeded: run `tasktrail-load seed` first", world.root.display()))?;
    let v: serde_json::Value = serde_json::from_str(&raw)?;
    Ok(SeedReport {
        project: v["project"].as_str().unwrap_or_default().to_string(),
        cards: v["cards"].as_u64().unwrap_or(0) as usize,
        per_board: serde_json::from_value(v["per_board"].clone()).unwrap_or_default(),
        plan_ready: serde_json::from_value(v["plan_ready"].clone()).unwrap_or_default(),
        secs: v["secs"].as_f64().unwrap_or(0.0),
        data_bytes: v["data_bytes"].as_u64().unwrap_or(0),
        data_files: v["data_files"].as_u64().unwrap_or(0),
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_split_adds_up_and_keeps_the_queue() {
        for n in [10, 1000, 2500, 5000, 10_000] {
            let s = super::split(n, 150.min(n / 2));
            assert_eq!(s.iter().map(|(_, c)| c).sum::<usize>(), n, "{n}: {s:?}");
        }
        let s = super::split(10_000, 150);
        assert_eq!(s, vec![("todo", 6000), ("planning", 1500), ("review", 500), ("ready", 500), ("dev", 1500)]);
    }
}

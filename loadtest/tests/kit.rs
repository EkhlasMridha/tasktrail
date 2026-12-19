//! The kit's own tests (PLAN-33, 33.5).
//!
//! The fast ones run with `cargo test -p tasktrail-loadtest`. Those that start TaskTrail
//! itself are ignored by default and run with `cargo test -p tasktrail-loadtest --release
//! -- --ignored` after `cargo build --release --workspace` (they use the release
//! `tasktrail` and `tasktraild` next to the test binary's folder).

use std::path::{Path, PathBuf};
use std::process::Command;

use tasktrail_loadtest::world::{Bins, World};

fn fake() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_tasktrail-fake-agent"))
}

fn temp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("tt-load-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn git(dir: &Path, args: &[&str]) {
    let ok = Command::new("git").arg("-C").arg(dir).args(["-c", "user.name=t", "-c", "user.email=t@t.invalid", "-c", "commit.gpgsign=false"]).args(args).status().unwrap().success();
    assert!(ok, "git {args:?}");
}

/// The release binaries of the workspace (`target/release`).
fn release_bins() -> Bins {
    let me = fake();
    let target = me.ancestors().find(|p| p.file_name().is_some_and(|n| n == "target")).map(Path::to_path_buf).expect("the target folder");
    Bins { dir: target.join("release") }
}

#[test]
fn the_fake_agent_runs_without_tasktrail_and_fires_its_hooks_in_order() {
    let dir = temp("fake");
    let repo = dir.join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("src").join("a.rs"), "fn a() {}\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "first"]);
    let hooks = dir.join("hooks.jsonl");
    let log = dir.join("fake.log");
    let out = Command::new(fake())
        .current_dir(&repo)
        .args(["--role", "worker", "--card", "TT-1", "--project", "p", "--scale", "0.05", "--tools-per-min", "600", "--exit-after-turn"])
        .arg("--hooks-to")
        .arg(&hooks)
        .arg("--log")
        .arg(&log)
        .env("FAKE_TASKTRAIL", "/nonexistent/tasktrail")
        .env_remove("TASKTRAIL_SESSION")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stdout).contains("Claude Code (fake)"), "it prints");
    let events: Vec<String> = std::fs::read_to_string(&hooks)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap()["hook_event_name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(events.first().map(String::as_str), Some("UserPromptSubmit"), "{events:?}");
    assert_eq!(events.last().map(String::as_str), Some("Stop"), "{events:?}");
    let pre = events.iter().filter(|e| *e == "PreToolUse").count();
    let post = events.iter().filter(|e| *e == "PostToolUse").count();
    assert!(pre >= 1 && pre == post, "{events:?}");
    // It committed its edits in the worktree.
    let commits = Command::new("git").arg("-C").arg(&repo).args(["rev-list", "--count", "HEAD"]).output().unwrap();
    assert!(String::from_utf8_lossy(&commits.stdout).trim().parse::<u32>().unwrap() >= 2);
    let log = std::fs::read_to_string(&log).unwrap();
    assert!(log.contains("\tturn-end\t") && log.contains("how=after-turn"), "{log}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_fake_agent_fails_at_about_the_rate_it_is_given() {
    let n = 400;
    let mut counts = std::collections::HashMap::new();
    for i in 0..n {
        let out = Command::new(fake()).args(["--plan-only", "--fail-rate", "0.1", "--seed", &i.to_string()]).env("TASKTRAIL_SESSION", format!("s{i}")).output().unwrap();
        *counts.entry(String::from_utf8_lossy(&out.stdout).trim().to_string()).or_insert(0) += 1;
    }
    for kind in ["Crash", "Hang", "Limit"] {
        let c = *counts.get(kind).unwrap_or(&0);
        // 10% of 400 is 40; allow the usual spread.
        assert!((20..=65).contains(&c), "{kind}: {c} of {n} ({counts:?})");
    }
    let none = Command::new(fake()).args(["--plan-only"]).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&none.stdout).trim(), "None", "no failures by default");
}

#[test]
fn a_repo_outside_the_run_folder_is_refused() {
    let dir = temp("inside");
    let world = World::new(dir.join("run"), Bins { dir: dir.clone() });
    std::fs::create_dir_all(world.repo()).unwrap();
    assert!(world.inside(&world.repo()).is_ok());
    let other = dir.join("elsewhere");
    std::fs::create_dir_all(&other).unwrap();
    assert!(world.inside(&other).is_err(), "trap 3");
    let _ = std::fs::remove_dir_all(&dir);
}

fn hashes(world: &World) -> Vec<(String, u64)> {
    use std::hash::{Hash, Hasher};
    let mut out = Vec::new();
    let root = world.root.display().to_string();
    let mut stack = vec![world.data().join("projects")];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if ["card.json", "story.md", "timeline.jsonl", "plan.md", "boards.json"].iter().any(|n| p.ends_with(n)) {
                // The world's own folder and the project's id differ by run: the rest may not.
                let text = std::fs::read_to_string(&p).unwrap().replace(&root, "<root>");
                let mut h = std::collections::hash_map::DefaultHasher::new();
                text.hash(&mut h);
                let rel = p.strip_prefix(world.data().join("projects")).unwrap().components().skip(1).map(|c| c.as_os_str().to_string_lossy().to_string()).collect::<Vec<_>>().join("/");
                out.push((rel, h.finish()));
            }
        }
    }
    out.sort();
    out
}

#[test]
#[ignore = "starts TaskTrail: cargo build --release --workspace, then --ignored"]
fn the_same_seed_makes_the_same_board() {
    let dir = temp("seed");
    let bins = release_bins();
    let opts = tasktrail_loadtest::seed::SeedOpts { cards: 300, plan_ready: 20, files: 50, commits: 10, ..Default::default() };
    let a = World::new(dir.join("a"), bins.clone());
    let b = World::new(dir.join("b"), bins);
    let ra = tasktrail_loadtest::seed::seed(&a, &opts).unwrap();
    let rb = tasktrail_loadtest::seed::seed(&b, &opts).unwrap();
    assert_eq!(ra.cards, 300);
    assert_eq!(ra.per_board, rb.per_board);
    assert_eq!(ra.plan_ready, rb.plan_ready);
    assert_eq!(hashes(&a), hashes(&b), "same seed, same files");
    // The board opens with the right count on each board.
    let list = a.command("tasktrail").current_dir(a.repo()).args(["task", "list"]).output().unwrap();
    let text = String::from_utf8_lossy(&list.stdout);
    assert!(text.contains("300 tasks"), "{text}");
    let _ = a.command("tasktrail").args(["daemon", "stop"]).output();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "starts TaskTrail: cargo build --release --workspace, then --ignored"]
fn the_harness_refuses_a_daemon_it_did_not_start() {
    let dir = temp("foreign");
    let world = World::new(dir.join("w"), release_bins());
    std::fs::create_dir_all(world.data()).unwrap();
    let mut other = world.command("tasktraild").spawn().unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !world.daemon_answers() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let err = world.start_daemon(&[]).err().expect("refused: trap 1");
    assert!(err.to_string().contains("already answers"), "{err}");
    world.stop_daemon();
    let _ = other.kill();
    let _ = other.wait();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "starts TaskTrail and agents (a few minutes): cargo build --release --workspace, then --ignored"]
fn a_small_s3_passes_on_this_machine() {
    let dir = temp("s3");
    let opts = tasktrail_loadtest::scenarios::Opts {
        scenario: "s3".into(),
        worlds: dir.join("worlds"),
        results: dir.join("results"),
        cards: 200,
        sizes: vec![],
        tasks: 5,
        limit: 1,
        profile: "quick".into(),
        rss_mb: 0,
        fail_rate: 0.0,
        repeat: 1,
        idle_secs: 0,
        keys: 0,
        adds: 0,
        seed: 33,
        deps: false,
        commit_log: false,
        time_limit: 300,
        scale: 0.3,
        high: 0,
        extra: 0,
        keep: false,
        play: false,
        bins: release_bins(),
    };
    let dirs = tasktrail_loadtest::scenarios::run(&opts).unwrap();
    let s = tasktrail_loadtest::report::read(&dirs[0]).unwrap();
    for key in ["s3.all_ready", "s3.no_double_start", "s3.first_come"] {
        let c = s.checks.iter().find(|c| c.key == key).unwrap_or_else(|| panic!("no {key}"));
        assert_eq!(c.verdict, tasktrail_loadtest::report::Verdict::Pass, "{key}: {c:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

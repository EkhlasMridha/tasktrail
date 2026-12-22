//! `tasktrail task ...` end to end against a real daemon: what an AI agent does with no
//! window. Add, edit, move, plan, approve, check, merge and delete a task, and read the
//! help. Claude is a fake script (`TASKTRAIL_CLAUDE`) that waits.
//!
//! Needs `tasktraild` built next to `tasktrail` (`cargo build` at the workspace root).

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::Duration;

use serde_json::Value;

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn exe(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_tasktrail")).with_file_name(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

/// `tasktrail <args>` in `dir`: (exit code, stdout, stderr).
fn tt(dir: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(exe("tasktrail")).current_dir(dir).args(args).output().unwrap();
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into(), String::from_utf8_lossy(&out.stderr).into())
}

/// A command that must work; its stdout.
fn ok(dir: &Path, args: &[&str]) -> String {
    let (code, out, err) = tt(dir, args);
    assert_eq!(code, 0, "tasktrail {args:?} failed: {err}\n{out}");
    out
}

fn json(dir: &Path, args: &[&str]) -> Value {
    let mut all = vec!["task", "--json"];
    all.extend_from_slice(args);
    let out = ok(dir, &all);
    serde_json::from_str(&out).unwrap_or_else(|e| panic!("not JSON ({e}): {out}"))
}

#[test]
fn an_agent_can_run_a_task_from_the_command_line() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-taskcli-{tag}"));
    let _ = std::fs::remove_dir_all(&root);
    let repo = root.join("app");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "t@example.com"]);
    git(&repo, &["config", "user.name", "t"]);
    std::fs::write(repo.join("README.md"), "app\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "first"]);
    git(&repo, &["branch", "dev"]);

    let fake = root.join("fake-claude.cmd");
    std::fs::write(&fake, "@echo off\r\nping -n 60 127.0.0.1 >nul\r\n").unwrap();
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-taskcli-{tag}.sock"));
    std::env::set_var("TASKTRAIL_DATA", root.join("data"));
    std::env::set_var("TASKTRAIL_PORT_REGISTRY", root.join("port-blocks.txt"));
    std::env::set_var("TASKTRAIL_VIVASYNC_CONFIG", root.join("vivasync.json"));
    std::env::set_var("TASKTRAIL_CLAUDE", &fake);
    std::env::set_var("TASKTRAIL_NO_TOAST", "1");
    std::env::set_var("TASKTRAIL_NO_OPEN", "1");
    std::env::set_var("TASKTRAIL_IDLE_EXIT", "30");
    std::env::set_var("CLAUDE_CONFIG_DIR", root.join("claude-home"));
    std::env::remove_var("TASKTRAIL_PROJECT");

    // The help documents the commands.
    let help = ok(&repo, &["--help"]);
    assert!(help.contains("task") && help.contains("For scripts and AI agents") && help.contains("task approve"), "{help}");
    let help = ok(&repo, &["task", "--help"]);
    for word in ["list", "add", "move", "plan", "approve", "wait", "checks", "delete", "--project", "--json"] {
        assert!(help.contains(word), "task --help lacks {word}: {help}");
    }
    let help = ok(&repo, &["task", "move", "--help"]);
    assert!(help.contains("--merge") && help.contains("--yes"), "{help}");

    let _daemon = Daemon(Command::new(exe("tasktraild")).spawn().unwrap());
    std::thread::sleep(Duration::from_millis(300));
    ok(&repo, &["init"]);
    ok(&repo, &["board", "add", "dev", "--stage", "dev"]);

    // Add, with a story from a file.
    std::fs::write(root.join("story.md"), "Users can log in.\nSecond line.\n").unwrap();
    let made = json(&repo, &["add", "Fix login", "--story-file", root.join("story.md").to_str().unwrap()]);
    let id = made["task"]["id"].as_str().unwrap().to_string();
    assert_eq!(id, "TT-1");
    assert_eq!(made["task"]["board"]["id"], "todo");
    ok(&repo, &["task", "edit", "1", "--title", "Fix the login form"]);
    let shown = json(&repo, &["show", "tt-1"]);
    assert_eq!(shown["title"], "Fix the login form");
    assert!(shown["story"].as_str().unwrap().contains("Second line."), "{shown}");

    // The list, in text and JSON; a board by a short name.
    let text = ok(&repo, &["task", "list"]);
    assert!(text.contains("To do (1)") && text.contains("TT-1") && text.contains("Fix the login form"), "{text}");
    assert_eq!(json(&repo, &["list", "--board", "todo"]).as_array().unwrap().len(), 1);
    assert_eq!(json(&repo, &["list", "--board", "wip"]).as_array().unwrap().len(), 0);

    // What can't be done says why and what to do, and exits 1.
    let (code, _, err) = tt(&repo, &["task", "show", "99"]);
    assert_eq!(code, 1);
    assert!(err.contains("no task '99'"), "{err}");
    let (_, _, err) = tt(&repo, &["task", "move", "1", "nowhere"]);
    assert!(err.contains("The boards are:") && err.contains("Work in Progress"), "{err}");
    let (_, _, err) = tt(&repo, &["task", "move", "1", "wip"]);
    assert!(err.contains("no branch yet") && err.contains("task approve"), "{err}");
    let (_, _, err) = tt(&repo, &["task", "delete", "1"]);
    assert!(err.contains("--yes"), "{err}");
    let (_, _, err) = tt(&repo, &["task", "edit", "1"]);
    assert!(err.contains("nothing to change"), "{err}");

    // Move, set things, start the Planner.
    ok(&repo, &["task", "priority", "1", "high"]);
    let gate = |level: &str| ok(&repo, &["task", "gate", "1", level]);
    assert!(gate("warn").contains("warn (this task's)"));
    assert_eq!(json(&repo, &["show", "1"])["review_gate"], "warn");
    assert!(gate("project").contains("enforce (the project's)"));
    let by_agent = Command::new(exe("tasktrail")).current_dir(&repo).args(["task", "gate", "1", "warn"]).env("TASKTRAIL_CARD", "TT-1").output().unwrap();
    assert!(!by_agent.status.success() && String::from_utf8_lossy(&by_agent.stderr).contains("only the user"), "{by_agent:?}");
    let moved = ok(&repo, &["task", "move", "1", "plan"]);
    assert!(moved.contains("moved to Planning") && moved.contains("task plan"), "{moved}");
    assert_eq!(json(&repo, &["show", "1"])["priority"], "high");
    // Plan: the branch and worktree are made from `dev` first, on Planning, and the
    // Planner plans from the code there.
    let (_, _, err) = tt(&repo, &["task", "plan", "1", "--from", "nope"]);
    assert!(err.contains("not a branch to start from"), "{err}");
    let planned = ok(&repo, &["task", "plan", "1", "--from", "dev"]);
    assert!(planned.contains("Planner started there"), "{planned}");
    let shown = json(&repo, &["show", "1"]);
    assert_eq!((shown["agents"][0]["role"].as_str(), shown["board"]["id"].as_str()), (Some("planner"), Some("planning")));
    let planned_in = shown["worktree"].as_str().unwrap().to_string();
    assert!(Path::new(&planned_in).exists(), "{shown}");

    // Approve: the Worker starts in that worktree, on Work in Progress.
    let (_, _, err) = tt(&repo, &["task", "approve", "1", "--from", "dev"]);
    assert!(err.contains("already") && err.contains("without --from"), "{err}");
    let approved = ok(&repo, &["task", "approve", "1"]);
    assert!(approved.contains("Worker started"), "{approved}");
    let shown = json(&repo, &["show", "1"]);
    assert_eq!(shown["worktree"].as_str(), Some(planned_in.as_str()), "the same worktree");
    let branch = shown["branch"].as_str().unwrap().to_string();
    let worktree = shown["worktree"].as_str().unwrap().to_string();
    assert!(branch.contains("TT-1") || branch.to_lowercase().contains("tt-1"), "{branch}");
    assert_eq!(shown["board"]["id"], "wip");
    assert!(Path::new(&worktree).exists());

    // Checks (the project has no check command), then Review.
    let checks = ok(&repo, &["task", "checks", "1"]);
    assert!(checks.contains("checks:"), "{checks}");
    ok(&repo, &["task", "move", "1", "review", "--yes"]);
    assert_eq!(json(&repo, &["show", "1"])["board"]["id"], "review");
    ok(&repo, &["task", "wait", "1", "--until", "review", "--timeout", "5"]);
    let (code, _, err) = tt(&repo, &["task", "wait", "1", "--until", "ready", "--timeout", "1"]);
    assert_eq!(code, 2, "{err}");

    // Merge into the dev column: the task's own commit lands there, locally.
    std::fs::write(Path::new(&worktree).join("login.txt"), "form\n").unwrap();
    git(Path::new(&worktree), &["add", "."]);
    git(Path::new(&worktree), &["commit", "-q", "-m", "fix the login form"]);
    let merged = ok(&repo, &["task", "move", "1", "dev", "--yes"]);
    assert!(merged.contains("merged into dev") && merged.contains("nothing is pushed"), "{merged}");
    let shown = json(&repo, &["show", "1"]);
    assert_eq!(shown["merges"][0]["branch"], "dev");
    assert!(shown["merges"][0]["state"].as_str().unwrap().starts_with("merged"), "{shown}");

    // The agent's session log, then delete.
    let (code, _, _) = tt(&repo, &["task", "log", "1"]);
    assert!(code == 0 || code == 1);
    ok(&repo, &["task", "delete", "1", "--yes"]);
    assert_eq!(json(&repo, &["list"]).as_array().unwrap().len(), 0);

    // From another folder, by project name.
    let other = std::env::temp_dir();
    let listed = ok(&other, &["task", "--project", "app", "list"]);
    assert!(listed.contains("app ·"), "{listed}");
    let _ = Command::new("git").args(["-C"]).arg(&repo).args(["worktree", "prune"]).output();
    let _ = std::fs::remove_dir_all(&root);
}

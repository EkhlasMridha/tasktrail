//! `tasktrail editor attach` end to end, run the way the VS Code extension runs it: the
//! editor's full name, a folder with spaces, a daemon that dies and comes back.
//!
//! Needs `tasktraild` built next to `tasktrail` (`cargo build` at the workspace root).

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

/// Killed when the test ends, also when it fails.
struct Running(Child);

impl Drop for Running {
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

fn ok(dir: &Path, args: &[&str]) -> String {
    let out = Command::new(exe("tasktrail")).current_dir(dir).args(args).output().unwrap();
    assert!(out.status.success(), "tasktrail {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into()
}

fn start_daemon() -> Running {
    let d = Running(Command::new(exe("tasktraild")).spawn().unwrap());
    std::thread::sleep(Duration::from_millis(500));
    d
}

fn attach(folder: &Path, more: &[&str]) -> Command {
    let mut c = Command::new(exe("tasktrail"));
    c.args(["editor", "attach", "--path"]).arg(folder).args(["--editor", "Visual Studio Code"]).args(more);
    c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    c
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn an_editor_window_is_linked_to_its_card_and_a_lost_one_is_cleared() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail editor {tag}"));
    let _ = std::fs::remove_dir_all(&root);
    let repo = root.join("my app");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-editor-{tag}.sock"));
    std::env::set_var("TASKTRAIL_DATA", root.join("data"));
    std::env::set_var("TASKTRAIL_PORT_REGISTRY", root.join("port-blocks.txt"));
    std::env::set_var("TASKTRAIL_VIVASYNC_CONFIG", root.join("vivasync.json"));
    std::env::set_var("TASKTRAIL_NO_TOAST", "1");
    std::env::set_var("TASKTRAIL_NO_OPEN", "1");
    std::env::set_var("TASKTRAIL_IDLE_EXIT", "30");
    std::env::remove_var("TASKTRAIL_PROJECT");

    let daemon = start_daemon();
    ok(&repo, &["init"]);
    ok(&repo, &["task", "add", "Export"]);
    drop(daemon);

    // The card gets a worktree on disk: only its path matters here.
    let tree = root.join("my worktree");
    std::fs::create_dir_all(&tree).unwrap();
    let projects = root.join("data").join("projects");
    let project = std::fs::read_dir(&projects).unwrap().flatten().find(|e| e.path().join("cards").is_dir()).unwrap().path();
    let file = project.join("cards").join("TT-1").join("card.json");
    let card = || serde_json::from_str::<Value>(&std::fs::read_to_string(&file).unwrap_or_default()).unwrap_or_default();
    let mut v = card();
    v["workspace"] = serde_json::json!({ "branch": "feature/x", "worktree": tree.to_string_lossy(), "origin": { "kind": "existing" }, "provider": "none" });
    std::fs::write(&file, v.to_string()).unwrap();

    // Without --no-start the daemon would be started: with it, attach only fails.
    let out = attach(&tree, &["--no-start"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", String::from_utf8_lossy(&out.stderr));

    let daemon = start_daemon();
    assert_eq!(attach(&root, &[]).output().unwrap().status.code(), Some(3), "not a task's worktree");

    let mut window = Running(attach(&tree, &["--no-start"]).spawn().unwrap());
    let mut line = String::new();
    BufReader::new(window.0.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let shown: Value = serde_json::from_str(&line).unwrap_or_else(|e| panic!("not JSON ({e}): {line:?}"));
    assert_eq!(shown["card"], "TT-1");
    window.0.stdin.as_mut().unwrap().write_all(b"focus\n").unwrap();
    until("the card shows the focused window", || card()["editor"]["focused_since"].is_u64());
    assert_eq!(card()["editor"]["editor"], "VS Code");

    // The daemon dies: attach ends (the extension tries again), and the next daemon
    // doesn't go on showing a window that isn't linked to it.
    drop(daemon);
    until("attach ends", || window.0.try_wait().unwrap().is_some());
    assert!(card()["editor"].is_object());
    let _daemon = start_daemon();
    ok(&repo, &["task", "list"]);
    until("the lost window is cleared", || card()["editor"].is_null());

    let mut window = Running(attach(&tree, &["--no-start"]).spawn().unwrap());
    until("linked again", || card()["editor"]["windows"] == 1);
    drop(window.0.stdin.take());
    until("closed", || card()["editor"].is_null());

    drop(window);
    drop(_daemon);
    let _ = std::fs::remove_dir_all(&root);
}

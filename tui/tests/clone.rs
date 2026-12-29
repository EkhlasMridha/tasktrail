//! Cloning a task (PLAN.md, section 24), end to end against a real daemon: a task merged
//! into a branch column is cloned; the clone comes onto Planning with the original's story, its worktree is made at once from another
//! source branch, its Planner is told how the original was done, and moving it to Work in
//! Progress keeps that worktree.
//!
//! Claude is a fake script (`TASKTRAIL_CLAUDE`) that logs its arguments and waits; a
//! prompt with line breaks reaches a `.cmd` through a file, which the test reads.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use tasktrail_client::conn::{self, Connected};
use tasktrail_proto::{AgentRole, CardStage, ClientKind, ClientMsg, DaemonMsg, WorkChoice};

struct Daemon {
    child: Child,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn exe(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_tasktrail")).with_file_name(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}

async fn connect() -> Connected {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match conn::connect(ClientKind::Ui, "test", false).await {
            Ok(c) => return c,
            Err(_) if Instant::now() < deadline => tokio::time::sleep(Duration::from_millis(20)).await,
            Err(e) => panic!("daemon not reachable: {e:#}"),
        }
    }
}

async fn next(c: &mut Connected, what: &str, pred: impl Fn(&DaemonMsg) -> bool) -> DaemonMsg {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let m = c.inbox.recv().await.expect("connection closed");
            if let DaemonMsg::Error { message } = &m {
                if !what.starts_with("error") {
                    panic!("daemon error while waiting for {what}: {message}");
                }
            }
            if pred(&m) {
                return m;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn a_clone_gets_its_worktree_on_planning_and_the_originals_work_as_context() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-clone-{tag}"));
    let _ = std::fs::remove_dir_all(&root);
    let repo = root.join("app");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "t@example.com"]);
    git(&repo, &["config", "user.name", "t"]);
    std::fs::write(repo.join("README.md"), "app\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "first"]);
    // Another client's version of the project.
    git(&repo, &["branch", "client-b"]);

    let log = root.join("claude-calls.txt");
    let fake = root.join("fake-claude.cmd");
    std::fs::write(&fake, "@echo off\r\necho %*>>\"%TASKTRAIL_FAKE_LOG%\"\r\nping -n 20 127.0.0.1 >nul\r\n").unwrap();
    let data = root.join("data");
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-clone-{tag}.sock"));
    std::env::set_var("TASKTRAIL_DATA", &data);
    std::env::set_var("TASKTRAIL_PORT_REGISTRY", root.join("port-blocks.txt"));
    std::env::set_var("TASKTRAIL_VIVASYNC_CONFIG", root.join("vivasync.json"));
    std::env::set_var("TASKTRAIL_CLAUDE", &fake);
    // Claude Code's config (trust entries) stays in the test's folder, not in ~/.claude.json.
    std::env::set_var("CLAUDE_CONFIG_DIR", root.join("claude-home"));
    std::env::set_var("TASKTRAIL_FAKE_LOG", &log);
    std::env::set_var("TASKTRAIL_NO_TOAST", "1");
    std::env::set_var("TASKTRAIL_NO_OPEN", "1");
    std::env::set_var("TASKTRAIL_IDLE_EXIT", "30");

    let _daemon = Daemon { child: Command::new(exe("tasktraild")).spawn().unwrap() };
    std::thread::sleep(Duration::from_millis(300));
    let tt = |args: &[&str]| {
        let out = Command::new(exe("tasktrail")).current_dir(&repo).args(args).output().unwrap();
        assert!(out.status.success(), "tasktrail {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    tt(&["init"]);
    tt(&["board", "add", "main", "--stage", "production"]);

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let mut c = connect().await;
        c.link.send(ClientMsg::OpenProject { path: repo.display().to_string() });
        let DaemonMsg::ProjectOpened { project: view } = next(&mut c, "ProjectOpened", |m| matches!(m, DaemonMsg::ProjectOpened { .. })).await else { unreachable!() };
        let p = view.meta.id.clone();

        // The original, done on its branch from main.
        c.link.send(ClientMsg::CreateCard { project: p.clone(), title: "Invoice export".into(), story: "Export invoices as CSV.".into(), request: None, id: None });
        let DaemonMsg::CardChanged { card: original, .. } = next(&mut c, "the original", |m| matches!(m, DaemonMsg::CardChanged { .. })).await else { unreachable!() };
        let choice = WorkChoice::New { source: "main".into(), branch: "feature/a".into(), prefix: "feature".into() };
        c.link.send(ClientMsg::StartWork { project: p.clone(), card: original.id.clone(), choice });
        next(&mut c, "the original's worktree", |m| matches!(m, DaemonMsg::WorkDone { .. })).await;
        // The original is done and merged into main: it is cloned from its branch column.
        let tree = root.join("app.feature-a");
        std::fs::write(tree.join("invoices.csv"), "id,total\n").unwrap();
        git(&tree, &["add", "."]);
        git(&tree, &["commit", "-q", "-m", "export invoices"]);
        c.link.send(ClientMsg::MoveCard { project: p.clone(), card: original.id.clone(), board: "dest:main".into(), index: None });
        let merged = original.id.clone();
        next(&mut c, "the original merged into main", move |m| {
            matches!(m, DaemonMsg::CardChanged { card, .. } if card.id == merged && card.placement("main").is_some_and(|p| matches!(p.state, tasktrail_proto::PlacementState::Merged { .. })))
        })
        .await;

        // A clone can't work on the original's own branch.
        let same = WorkChoice::Existing { branch: "feature/a".into(), use_primary: false };
        c.link.send(ClientMsg::CloneCard { project: p.clone(), card: original.id.clone(), board: "planning".into(), choice: Some(same) });
        next(&mut c, "error: same branch", |m| matches!(m, DaemonMsg::Error { message } if message.contains("needs another branch"))).await;

        // The clone, from client-b: on Planning, with its worktree made and the story copied.
        let choice = WorkChoice::New { source: "client-b".into(), branch: "feature/b".into(), prefix: "feature".into() };
        c.link.send(ClientMsg::CloneCard { project: p.clone(), card: original.id.clone(), board: "planning".into(), choice: Some(choice) });
        let from = original.id.clone();
        let DaemonMsg::CardChanged { card: clone, .. } = next(&mut c, "the clone", move |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.cloned_from.as_deref() == Some(from.as_str()))).await else { unreachable!() };
        let id = clone.id.clone();
        let done = id.clone();
        next(&mut c, "the clone's worktree", move |m| matches!(m, DaemonMsg::WorkDone { card, .. } if *card == done)).await;
        c.link.send(ClientMsg::GetCard { project: p.clone(), card: id.clone() });
        let DaemonMsg::CardDetail { card, story, .. } = next(&mut c, "CardDetail", |m| matches!(m, DaemonMsg::CardDetail { .. })).await else { unreachable!() };
        assert_eq!((card.stage, story.as_str()), (CardStage::Planning, "Export invoices as CSV."), "it stays on Planning");
        let ws = card.workspace.clone().expect("its worktree is made at once");
        assert_eq!(ws.branch, "feature/b");
        assert!(Path::new(&ws.worktree).exists(), "{}", ws.worktree);

        // Its Planner works in that worktree and is told how the original was done.
        c.link.send(ClientMsg::StartAgent { project: p.clone(), card: id.clone(), role: AgentRole::Planner, cols: 100, rows: 30 });
        let DaemonMsg::SessionStarted { info } = next(&mut c, "SessionStarted", |m| matches!(m, DaemonMsg::SessionStarted { .. })).await else { unreachable!() };
        let file = data.join("daemon").join("sessions").join(&info.id).join("prompt.md");
        let deadline = Instant::now() + Duration::from_secs(15);
        while !std::fs::read_to_string(&log).unwrap_or_default().contains("prompt.md") {
            assert!(Instant::now() < deadline, "the fake was never told about the prompt file");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let prompt = std::fs::read_to_string(&file).unwrap();
        assert!(prompt.contains("## This task is a clone") && prompt.contains("on branch feature/a (made from main)"), "{prompt}");
        assert!(prompt.contains("on branch feature/b (made from client-b)") && prompt.contains("..feature/a`"), "{prompt}");
        c.link.send(ClientMsg::KillSession { session: info.id.clone() });

        // To Work in Progress: no new worktree, the same one.
        c.link.send(ClientMsg::MoveCard { project: p.clone(), card: id.clone(), board: "wip".into(), index: None });
        let moved = id.clone();
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "moved", move |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.id == moved && card.stage == CardStage::WorkInProgress)).await else { unreachable!() };
        assert_eq!(card.workspace.map(|w| (w.branch, w.worktree)), Some((ws.branch.clone(), ws.worktree.clone())));
    });
    let _ = std::fs::remove_dir_all(&root);
}

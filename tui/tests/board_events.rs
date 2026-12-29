//! Board events (PLAN.md 26), end to end against a real daemon and git: moving a card
//! between boards removes its worktree, then its branch.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use tasktrail_client::conn::{self, Connected};
use tasktrail_core::settings::{MoveAction, MoveEvent};
use tasktrail_proto::{ClientKind, ClientMsg, DaemonMsg, WorkChoice};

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
fn moving_a_card_removes_its_worktree_then_its_branch() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-board-events-{tag}"));
    let _ = std::fs::remove_dir_all(&root);
    let repo = root.join("app");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "t@example.com"]);
    git(&repo, &["config", "user.name", "t"]);
    std::fs::write(repo.join("README.md"), "app\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "first"]);

    let data = root.join("data");
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-board-events-{tag}.sock"));
    std::env::set_var("TASKTRAIL_DATA", &data);
    std::env::set_var("TASKTRAIL_PORT_REGISTRY", root.join("port-blocks.txt"));
    std::env::set_var("TASKTRAIL_VIVASYNC_CONFIG", root.join("vivasync.json"));
    // No agent may start: a fake that fails at once if one does.
    let fake = root.join("fake-claude.cmd");
    std::fs::write(&fake, "@echo off\r\nexit /b 1\r\n").unwrap();
    std::env::set_var("TASKTRAIL_CLAUDE", &fake);
    // Claude Code's config (trust entries) stays in the test's folder, not in ~/.claude.json.
    std::env::set_var("CLAUDE_CONFIG_DIR", root.join("claude-home"));
    std::env::set_var("TASKTRAIL_NO_TOAST", "1");
    std::env::set_var("TASKTRAIL_NO_OPEN", "1");
    std::env::set_var("TASKTRAIL_IDLE_EXIT", "30");

    let _daemon = Daemon { child: Command::new(exe("tasktraild")).spawn().unwrap() };
    std::thread::sleep(Duration::from_millis(300));
    let out = Command::new(exe("tasktrail")).current_dir(&repo).arg("init").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let mut c = connect().await;
        c.link.send(ClientMsg::OpenProject { path: repo.display().to_string() });
        let DaemonMsg::ProjectOpened { project: view } = next(&mut c, "ProjectOpened", |m| matches!(m, DaemonMsg::ProjectOpened { .. })).await else { unreachable!() };
        let p = view.meta.id.clone();

        // A column of the user's, for cards that are dropped.
        c.link.send(ClientMsg::AddColumn { project: p.clone(), name: "Dropped".into() });
        let DaemonMsg::BoardsChanged { boards, .. } = next(&mut c, "the column", |m| matches!(m, DaemonMsg::BoardsChanged { .. })).await else { unreachable!() };
        let dropped = boards.iter().find(|b| b.name == "Dropped").unwrap().id.clone();

        // The project's board events.
        let mut settings = view.meta.settings.clone();
        settings.move_events = vec![
            MoveEvent { from: "planning".into(), to: "ready".into(), action: MoveAction::RemoveWorktree, ..Default::default() },
            MoveEvent { from: String::new(), to: dropped.clone(), action: MoveAction::RemoveBranch, force: true, off: false },
        ];
        c.link.send(ClientMsg::SetProjectSettings { project: p.clone(), settings: Box::new(settings) });
        next(&mut c, "ProjectChanged", |m| matches!(m, DaemonMsg::ProjectChanged { project } if project.settings.move_events.len() == 2)).await;

        // A card with a worktree on Planning, no agent running: a clone gets one at once.
        c.link.send(ClientMsg::CreateCard { project: p.clone(), title: "Invoice export".into(), story: "Export invoices.".into(), request: None, id: None });
        let DaemonMsg::CardChanged { card: original, .. } = next(&mut c, "the card", |m| matches!(m, DaemonMsg::CardChanged { .. })).await else { unreachable!() };
        let choice = WorkChoice::New { source: "main".into(), branch: "feature/b".into(), prefix: "feature".into() };
        c.link.send(ClientMsg::CloneCard { project: p.clone(), card: original.id.clone(), board: "planning".into(), choice: Some(choice) });
        let from = original.id.clone();
        let DaemonMsg::CardChanged { card: clone, .. } =
            next(&mut c, "the clone", move |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.cloned_from.as_deref() == Some(from.as_str()))).await
        else {
            unreachable!()
        };
        let id = clone.id.clone();
        let done = id.clone();
        next(&mut c, "the clone's worktree", move |m| matches!(m, DaemonMsg::WorkDone { card, .. } if *card == done)).await;
        c.link.send(ClientMsg::GetCard { project: p.clone(), card: id.clone() });
        let DaemonMsg::CardDetail { card, .. } = next(&mut c, "CardDetail", |m| matches!(m, DaemonMsg::CardDetail { .. })).await else { unreachable!() };
        let ws = card.workspace.clone().unwrap();
        let tree = PathBuf::from(&ws.worktree);
        assert!(tree.exists());

        // Planning → Ready to merge: the worktree goes, the branch stays.
        c.link.send(ClientMsg::MoveCard { project: p.clone(), card: id.clone(), board: "ready".into(), index: None });
        let gone = id.clone();
        let DaemonMsg::CardChanged { card, .. } =
            next(&mut c, "the card without its worktree", move |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.id == gone && card.workspace.as_ref().is_some_and(|w| w.missing))).await
        else {
            unreachable!()
        };
        next(&mut c, "the worktree event", |m| matches!(m, DaemonMsg::Notice { text } if text.contains("removed the worktree"))).await;
        assert!(!tree.exists(), "{}", tree.display());
        let has_branch = || Command::new("git").arg("-C").arg(&repo).args(["rev-parse", "--verify", "-q", "refs/heads/feature/b"]).output().unwrap().status.success();
        assert!(has_branch(), "the branch stays");
        assert_eq!(card.workspace.unwrap().branch, "feature/b");

        // To Dropped, from any board: no worktree left, so only the (unmerged) branch goes.
        c.link.send(ClientMsg::MoveCard { project: p.clone(), card: id.clone(), board: dropped.clone(), index: None });
        let gone = id.clone();
        next(&mut c, "the card without a branch", move |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.id == gone && card.workspace.is_none())).await;
        next(&mut c, "the branch event", |m| matches!(m, DaemonMsg::Notice { text } if text.contains("deleted the local branch feature/b"))).await;
        assert!(!has_branch());

        // The timeline says what happened.
        let timeline = std::fs::read_to_string(data.join("projects").join(&p).join("cards").join(&id).join("timeline.jsonl")).unwrap_or_default();
        assert!(timeline.contains("board event"), "{timeline}");
    });
    let _ = std::fs::remove_dir_all(&root);
}

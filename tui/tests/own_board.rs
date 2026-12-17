//! PLAN.md 27, end to end against a real daemon: every agent works on its own board only.
//! A card leaving a board stops that board's agent (and takes a waiting Worker out of the
//! queue); the user starting an agent on another board moves the card there first.
//!
//! Claude is a fake script (`TASKTRAIL_CLAUDE`) that waits.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use tasktrail_client::conn::{self, Connected};
use tasktrail_proto::{AgentRole, AgentStatus, ClientKind, ClientMsg, DaemonMsg, ProjectView, WorkChoice};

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

fn start_daemon() -> Daemon {
    let d = Daemon { child: Command::new(exe("tasktraild")).spawn().unwrap() };
    std::thread::sleep(Duration::from_millis(300));
    d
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

async fn open(c: &mut Connected, repo: &Path) -> ProjectView {
    c.link.send(ClientMsg::OpenProject { path: repo.display().to_string() });
    match next(c, "ProjectOpened", |m| matches!(m, DaemonMsg::ProjectOpened { .. })).await {
        DaemonMsg::ProjectOpened { project } => project,
        _ => unreachable!(),
    }
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}


/// Waits a moment and says whether any message in that time matched.
async fn seen_within(c: &mut Connected, ms: u64, pred: impl Fn(&DaemonMsg) -> bool) -> bool {
    tokio::time::timeout(Duration::from_millis(ms), async {
        loop {
            let m = c.inbox.recv().await.expect("connection closed");
            if pred(&m) {
                return;
            }
        }
    })
    .await
    .is_ok()
}

fn started(role: AgentRole) -> impl Fn(&DaemonMsg) -> bool {
    move |m| matches!(m, DaemonMsg::SessionStarted { info } if info.role == Some(role))
}

fn exited(id: String) -> impl Fn(&DaemonMsg) -> bool {
    move |m| matches!(m, DaemonMsg::SessionChanged { info } if info.id == id && matches!(info.status, AgentStatus::Exited { .. }))
}

fn on_board(id: String, board: &'static str) -> impl Fn(&DaemonMsg) -> bool {
    move |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.id == id && card.home_board == board)
}

#[test]
fn every_agent_works_on_its_own_board_only() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-ownboard-{tag}"));
    let _ = std::fs::remove_dir_all(&root);
    let repo = root.join("app");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "t@example.com"]);
    git(&repo, &["config", "user.name", "t"]);
    std::fs::write(repo.join("README.md"), "app\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "first"]);

    let fake = root.join("fake-claude.cmd");
    std::fs::write(&fake, "@echo off\r\nping -n 60 127.0.0.1 >nul\r\n").unwrap();
    let data = root.join("data");
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-ownboard-{tag}.sock"));
    std::env::set_var("TASKTRAIL_DATA", &data);
    std::env::set_var("TASKTRAIL_PORT_REGISTRY", root.join("port-blocks.txt"));
    std::env::set_var("TASKTRAIL_VIVASYNC_CONFIG", root.join("vivasync.json"));
    std::env::set_var("TASKTRAIL_CLAUDE", &fake);
    std::env::set_var("TASKTRAIL_NO_TOAST", "1");
    std::env::set_var("TASKTRAIL_NO_OPEN", "1");
    std::env::set_var("TASKTRAIL_IDLE_EXIT", "30");
    std::env::set_var("CLAUDE_CONFIG_DIR", root.join("claude-home"));

    let daemon = start_daemon();
    let out = Command::new(exe("tasktrail")).current_dir(&repo).arg("init").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let mut c = connect().await;
        let p = open(&mut c, &repo).await.meta.id;
        // A card with its branch, and its Worker on Work in Progress.
        c.link.send(ClientMsg::CreateCard { project: p.clone(), title: "A".into(), story: "Do A.".into(), request: None, id: None });
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "card A", |m| matches!(m, DaemonMsg::CardChanged { .. })).await else { unreachable!() };
        let a = card.id;
        let choice = WorkChoice::New { source: "main".into(), branch: "feature/a".into(), prefix: "feature".into() };
        c.link.send(ClientMsg::StartWork { project: p.clone(), card: a.clone(), choice });
        next(&mut c, "WorkDone A", |m| matches!(m, DaemonMsg::WorkDone { .. })).await;
        c.link.send(ClientMsg::StartAgent { project: p.clone(), card: a.clone(), role: AgentRole::Worker, cols: 80, rows: 24 });
        let DaemonMsg::SessionStarted { info: worker } = next(&mut c, "Worker", started(AgentRole::Worker)).await else { unreachable!() };

        // Moved by hand to Ready to merge: the Worker stops with it, and the card says so.
        c.link.send(ClientMsg::MoveCard { project: p.clone(), card: a.clone(), board: "ready".into(), index: None });
        next(&mut c, "the Worker stops off Work in Progress", exited(worker.id.clone())).await;
        let timeline = std::fs::read_to_string(data.join("projects").join(&p).join("cards").join(&a).join("timeline.jsonl")).unwrap();
        assert!(timeline.contains("the Worker stopped: the card left its board"), "{timeline}");

        // The Planner never runs past Planning, wherever the card is.
        c.link.send(ClientMsg::StartAgent { project: p.clone(), card: a.clone(), role: AgentRole::Planner, cols: 80, rows: 24 });
        let DaemonMsg::Error { message } = next(&mut c, "error: Planner locked", |m| matches!(m, DaemonMsg::Error { .. })).await else { unreachable!() };
        assert!(message.contains("locked"), "{message}");

        // The user starts the Reviewer from Ready to merge: the card goes to Review first.
        c.link.send(ClientMsg::StartAgent { project: p.clone(), card: a.clone(), role: AgentRole::Reviewer, cols: 80, rows: 24 });
        next(&mut c, "A in Review", on_board(a.clone(), "review")).await;
        let DaemonMsg::SessionStarted { info: reviewer } = next(&mut c, "Reviewer", started(AgentRole::Reviewer)).await else { unreachable!() };

        // Then the Worker: the card goes back to Work in Progress, and the Reviewer stops,
        // so two agents never work on one card.
        c.link.send(ClientMsg::StartAgent { project: p.clone(), card: a.clone(), role: AgentRole::Worker, cols: 80, rows: 24 });
        next(&mut c, "A back in WiP", on_board(a.clone(), "wip")).await;
        // The Worker starts at once; the Reviewer's process tree ends a moment later.
        next(&mut c, "Worker again", started(AgentRole::Worker)).await;
        next(&mut c, "the Reviewer stops off Review", exited(reviewer.id.clone())).await;

        // One Worker at once: B's Worker waits in the queue...
        c.link.send(ClientMsg::GetConfig);
        let DaemonMsg::Config { mut settings, .. } = next(&mut c, "Config", |m| matches!(m, DaemonMsg::Config { .. })).await else { unreachable!() };
        settings.agents.max_workers = 1;
        c.link.send(ClientMsg::SetGlobalSettings { settings: Box::new(settings) });
        next(&mut c, "limit saved", |m| matches!(m, DaemonMsg::Config { settings, .. } if settings.agents.max_workers == 1)).await;
        c.link.send(ClientMsg::CreateCard { project: p.clone(), title: "B".into(), story: "Do B.".into(), request: None, id: None });
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "card B", |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.title == "B")).await else { unreachable!() };
        let b = card.id;
        let choice = WorkChoice::New { source: "main".into(), branch: "feature/b".into(), prefix: "feature".into() };
        c.link.send(ClientMsg::StartWork { project: p.clone(), card: b.clone(), choice });
        next(&mut c, "WorkDone B", |m| matches!(m, DaemonMsg::WorkDone { .. })).await;
        c.link.send(ClientMsg::StartAgent { project: p.clone(), card: b.clone(), role: AgentRole::Worker, cols: 80, rows: 24 });
        next(&mut c, "B queued", |m| matches!(m, DaemonMsg::AgentQueued { .. })).await;

        // ...until B leaves Work in Progress: it leaves the queue too.
        c.link.send(ClientMsg::MoveCard { project: p.clone(), card: b.clone(), board: "review".into(), index: None });
        let gone = b.clone();
        next(&mut c, "B out of the queue", move |m| matches!(m, DaemonMsg::Queue { list } if !list.iter().any(|q| q.card == gone))).await;

        // A slot comes free: B's Worker doesn't start on Review.
        c.link.send(ClientMsg::MoveCard { project: p.clone(), card: a.clone(), board: "ready".into(), index: None });
        let b_worker = b.clone();
        let wrong = seen_within(&mut c, 3000, move |m| {
            matches!(m, DaemonMsg::SessionStarted { info } | DaemonMsg::SessionChanged { info } if info.card.as_deref() == Some(b_worker.as_str()) && info.role == Some(AgentRole::Worker))
        })
        .await;
        assert!(!wrong, "B's Worker started off its board");
    });

    drop(rt);
    drop(daemon);
    for _ in 0..20 {
        if std::fs::remove_dir_all(&root).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

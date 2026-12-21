//! A card you move by hand onto an agent's board starts that agent, as when TaskTrail
//! moves it there (the board's `on_arrival`). Claude is a fake script that waits.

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



fn on_board(id: String, board: &'static str) -> impl Fn(&DaemonMsg) -> bool {
    move |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.id == id && card.home_board == board)
}

#[test]
fn a_card_moved_by_hand_starts_the_agent_of_its_new_board() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-byhand-{tag}"));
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
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-byhand-{tag}.sock"));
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
        let running = |role: AgentRole, card: String| {
            move |m: &DaemonMsg| matches!(m, DaemonMsg::SessionStarted { info } | DaemonMsg::SessionChanged { info } if info.card.as_deref() == Some(card.as_str()) && info.role == Some(role) && !matches!(info.status, AgentStatus::Exited { .. }))
        };

        // A card with its worktree: on Work in Progress its Worker starts by itself.
        c.link.send(ClientMsg::CreateCard { project: p.clone(), title: "A".into(), story: "Do A.".into(), request: None, id: None });
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "card A", |m| matches!(m, DaemonMsg::CardChanged { .. })).await else { unreachable!() };
        let a = card.id;
        let choice = WorkChoice::New { source: "main".into(), branch: "feature/a".into(), prefix: "feature".into() };
        c.link.send(ClientMsg::StartWork { project: p.clone(), card: a.clone(), choice });
        next(&mut c, "A's Worker", running(AgentRole::Worker, a.clone())).await;

        // Moved by hand to Review: the Reviewer starts by itself (on_arrival = start).
        c.link.send(ClientMsg::MoveCard { project: p.clone(), card: a.clone(), board: "review".into(), index: None });
        next(&mut c, "A's Reviewer after a move by hand", running(AgentRole::Reviewer, a.clone())).await;

        // And back by hand to Work in Progress: the Worker starts by itself again.
        c.link.send(ClientMsg::MoveCard { project: p.clone(), card: a.clone(), board: "wip".into(), index: None });
        next(&mut c, "A's Worker after a move by hand", running(AgentRole::Worker, a.clone())).await;

        // A card without a worktree only moves: no Worker can work without one.
        c.link.send(ClientMsg::CreateCard { project: p.clone(), title: "B".into(), story: "Do B.".into(), request: None, id: None });
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "card B", |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.title == "B")).await else { unreachable!() };
        let b = card.id;
        c.link.send(ClientMsg::MoveCard { project: p.clone(), card: b.clone(), board: "wip".into(), index: None });
        next(&mut c, "B on Work in Progress", on_board(b.clone(), "wip")).await;
        let wrong = seen_within(&mut c, 3000, running(AgentRole::Worker, b.clone())).await;
        assert!(!wrong, "B's Worker started without a worktree");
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

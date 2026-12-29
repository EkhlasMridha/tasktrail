//! A card deleted and made again under the same id (a VivaOS task imported again) is saved
//! like any other: it, and what happens to it, is still there after the daemon restarts.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use tasktrail_client::conn::{self, Connected};
use tasktrail_proto::{ClientKind, ClientMsg, DaemonMsg, ProjectView};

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
                panic!("daemon error while waiting for {what}: {message}");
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

fn repo_in(root: &Path) -> PathBuf {
    let _ = std::fs::remove_dir_all(root);
    let repo = root.join("app");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "t@example.com"]);
    git(&repo, &["config", "user.name", "t"]);
    std::fs::write(repo.join("README.md"), "app\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "first"]);
    repo
}

fn set_env(root: &Path, name: &str) {
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-{name}-{}.sock", std::process::id()));
    std::env::set_var("TASKTRAIL_DATA", root.join("data"));
    std::env::set_var("TASKTRAIL_PORT_REGISTRY", root.join("port-blocks.txt"));
    std::env::set_var("TASKTRAIL_VIVASYNC_CONFIG", root.join("vivasync.json"));
    std::env::set_var("CLAUDE_CONFIG_DIR", root.join("claude-home"));
    std::env::set_var("TASKTRAIL_NO_TOAST", "1");
    std::env::set_var("TASKTRAIL_NO_OPEN", "1");
}

#[test]
fn a_card_made_again_after_its_delete_survives_a_restart() {
    let root = std::env::temp_dir().join(format!("tasktrail-again-{}", std::process::id()));
    let repo = repo_in(&root);
    set_env(&root, "again");
    std::env::set_var("TASKTRAIL_IDLE_EXIT", "30");

    let daemon = start_daemon();
    let out = Command::new(exe("tasktrail")).current_dir(&repo).arg("init").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let mut c = connect().await;
        let p = open(&mut c, &repo).await.meta.id;
        let make = |title: &str| ClientMsg::CreateCard { project: p.clone(), title: title.into(), story: "Do it.".into(), request: None, id: Some("EP-0001".into()) };
        c.link.send(make("First"));
        next(&mut c, "the card", |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.id == "EP-0001")).await;
        c.link.send(ClientMsg::DeleteCard { project: p.clone(), card: "EP-0001".into(), parts: Default::default() });
        next(&mut c, "its delete", |m| matches!(m, DaemonMsg::CardRemoved { card, .. } if card == "EP-0001")).await;
        // At once: the delete's background job may still be running.
        c.link.send(make("Second"));
        next(&mut c, "the card again", |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.title == "Second")).await;
        c.link.send(ClientMsg::MoveCard { project: p.clone(), card: "EP-0001".into(), board: "planning".into(), index: None });
        next(&mut c, "the move", |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.home_board == "planning")).await;
        tokio::time::sleep(Duration::from_secs(2)).await;

        // The computer goes off; the next day the daemon starts again.
        drop(c);
        drop(daemon);
        let _daemon = start_daemon();
        let mut c = connect().await;
        let view = open(&mut c, &repo).await;
        let card = view.cards.iter().find(|c| c.id == "EP-0001").expect("the card is still on the board");
        assert_eq!((card.title.as_str(), card.home_board.as_str()), ("Second", "planning"));
    });
    let _ = std::fs::remove_dir_all(&root);
}

//! Several cards of one column moved together (PLAN-37 37.2): they land at the top of
//! the column they go to in the order they were sent, and one notice says how many went
//! and why any didn't. No agent runs: the cards go to a column of your own.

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


#[test]
fn cards_moved_together_land_in_order_with_one_notice() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-movemany-{tag}"));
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
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-movemany-{tag}.sock"));
    std::env::set_var("TASKTRAIL_DATA", &data);
    std::env::set_var("TASKTRAIL_PORT_REGISTRY", root.join("port-blocks.txt"));
    std::env::set_var("TASKTRAIL_VIVASYNC_CONFIG", root.join("vivasync.json"));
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

        let mut ids = Vec::new();
        for title in ["A", "B", "C", "D"] {
            c.link.send(ClientMsg::CreateCard { project: p.clone(), title: title.into(), story: String::new(), request: None, id: None });
            let DaemonMsg::CardChanged { card, .. } = next(&mut c, title, |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.title == title)).await else { unreachable!() };
            ids.push(card.id);
        }
        c.link.send(ClientMsg::AddColumn { project: p.clone(), name: "Later".into() });
        let DaemonMsg::BoardsChanged { boards, .. } = next(&mut c, "the Later column", |m| matches!(m, DaemonMsg::BoardsChanged { boards, .. } if boards.iter().any(|b| b.name == "Later"))).await else { unreachable!() };
        let later = boards.iter().find(|b| b.name == "Later").unwrap().id.clone();

        // C, A and D in that order, and a card that isn't there.
        let sent = vec![ids[2].clone(), ids[0].clone(), ids[3].clone(), "nope".to_string()];
        c.link.send(ClientMsg::MoveCards { project: p.clone(), cards: sent, board: later.clone() });
        let DaemonMsg::Notice { text } = next(&mut c, "the notice", |m| matches!(m, DaemonMsg::Notice { text } if text.starts_with("Moved"))).await else { unreachable!() };
        assert!(text.starts_with("Moved 3 of 4 to Later") && text.contains("nope"), "{text}");

        // Read the board again: the three on Later, in the order sent, and B where it was.
        let view = open(&mut c, &repo).await;
        let on_later = view.boards.iter().find(|b| b.id == later).unwrap().card_ids.clone();
        assert_eq!(on_later, vec![ids[2].clone(), ids[0].clone(), ids[3].clone()]);
        assert!(view.boards.iter().any(|b| b.id != later && b.card_ids.contains(&ids[1])), "B stays");

        // All of them back with nothing refused: "Moved 3 to ...".
        let todo = view.cards.iter().find(|m| m.id == ids[1]).unwrap().home_board.clone();
        c.link.send(ClientMsg::MoveCards { project: p.clone(), cards: on_later, board: todo.clone() });
        let DaemonMsg::Notice { text } = next(&mut c, "the second notice", |m| matches!(m, DaemonMsg::Notice { text } if text.starts_with("Moved"))).await else { unreachable!() };
        assert!(text.starts_with("Moved 3 to "), "{text}");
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

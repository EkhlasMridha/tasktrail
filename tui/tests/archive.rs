//! Archiving from a branch column (PLAN-39): archived cards leave the board, stay gone
//! after a restart, are listed a page at a time, keep their task numbers, and come back.
//! No agent runs: the cards are put on the branch column before the daemon reads them.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use tasktrail_client::conn::{self, Connected};
use tasktrail_core::store::Store;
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
fn archived_cards_leave_the_board_and_come_back() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-archive-{tag}"));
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
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-archive-{tag}.sock"));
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
    drop(daemon);

    // Three finished tasks on dev's column, and one still on To do.
    let store = Store::new(&data);
    let project = store.projects()[0].id.clone();
    let mut state = store.load(&project).unwrap();
    let dev = state.add_destination("dev", tasktrail_proto::Stage::Dev).unwrap();
    for (i, title) in ["Login page", "Invoice export", "Board cache", "Still to do"].into_iter().enumerate() {
        let card = state.create_card(title, i as u64).unwrap();
        let card = if i < 3 { state.move_card(&card.id, &dev, None, i as u64).unwrap().0 } else { card };
        store.save_card(&project, &card).unwrap();
    }
    store.save_boards(&state).unwrap();

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let daemon = start_daemon();
    rt.block_on(async {
        let mut c = connect().await;
        let p = open(&mut c, &repo).await.meta.id;
        let cards = ["TT-1", "TT-2", "TT-4", "nope"].map(String::from).to_vec();
        c.link.send(ClientMsg::ArchiveCards { project: p.clone(), cards });
        let DaemonMsg::Notice { text } = next(&mut c, "the notice", |m| matches!(m, DaemonMsg::Notice { .. })).await else { unreachable!() };
        assert!(text.starts_with("Archived 2 of 4") && text.contains("TT-4: it is still being worked on"), "{text}");
    });
    drop(daemon);

    // A new daemon reads the project without them.
    let daemon = start_daemon();
    rt.block_on(async {
        let mut c = connect().await;
        let view = open(&mut c, &repo).await;
        let p = view.meta.id.clone();
        let mut here: Vec<&str> = view.cards.iter().map(|c| c.id.as_str()).collect();
        here.sort();
        assert_eq!(here, ["TT-3", "TT-4"]);

        let list = |query: &str, page| ClientMsg::ListArchive { project: p.clone(), branch: Some("dev".into()), query: query.into(), page, per_page: 1 };
        c.link.send(list("", 1));
        let DaemonMsg::ArchivePage { page, pages, total, cards, .. } = next(&mut c, "page 2", |m| matches!(m, DaemonMsg::ArchivePage { .. })).await else { unreachable!() };
        assert_eq!((page, pages, total, cards.len()), (1, 2, 2, 1));
        c.link.send(list("invoice", 0));
        let DaemonMsg::ArchivePage { total, cards, .. } = next(&mut c, "a search", |m| matches!(m, DaemonMsg::ArchivePage { .. })).await else { unreachable!() };
        assert_eq!((total, cards[0].id.as_str()), (1, "TT-2"));

        // An archived card's number isn't given out again, typed or not.
        c.link.send(ClientMsg::CreateCard { project: p.clone(), title: "Again".into(), story: String::new(), request: None, id: Some("1".into()) });
        let DaemonMsg::Error { message } = next(&mut c, "error for TT-1", |m| matches!(m, DaemonMsg::Error { .. })).await else { unreachable!() };
        assert!(message.contains("TT-1 is archived"), "{message}");
        c.link.send(ClientMsg::CreateCard { project: p.clone(), title: "New".into(), story: String::new(), request: None, id: None });
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "the new card", |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.title == "New")).await else { unreachable!() };
        assert_eq!(card.id, "TT-5");

        c.link.send(ClientMsg::UnarchiveCards { project: p.clone(), cards: vec!["TT-2".into()] });
        let DaemonMsg::Notice { text } = next(&mut c, "the unarchive notice", |m| matches!(m, DaemonMsg::Notice { .. })).await else { unreachable!() };
        assert_eq!(text, "Unarchived 1 card");
        let view = open(&mut c, &repo).await;
        let column = &view.boards.iter().find(|b| b.id == dev).unwrap().card_ids;
        assert_eq!(column, &["TT-2", "TT-3"], "back at the top of its column");
        c.link.send(list("", 0));
        let DaemonMsg::ArchivePage { total, .. } = next(&mut c, "what is left", |m| matches!(m, DaemonMsg::ArchivePage { .. })).await else { unreachable!() };
        assert_eq!(total, 1);
    });
    drop(daemon);

    // What came back is saved as a card of the board.
    let back = store.load(&project).unwrap().cards.remove("TT-2").expect("TT-2 is loaded");
    assert_eq!(back.archived_at, None);

    drop(rt);
    for _ in 0..20 {
        if std::fs::remove_dir_all(&root).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

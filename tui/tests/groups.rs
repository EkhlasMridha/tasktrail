//! A card and its parts move together (PLAN.md, 47): the parts go along with the card, and
//! the card follows once they are all on one column. Claude is a fake script that waits.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use tasktrail_client::conn::{self, Connected};
use tasktrail_proto::{ClientKind, ClientMsg, DaemonMsg, ProjectView, Stage, WorkChoice};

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

/// Reads the project until each card is on its board.
async fn on_boards(c: &mut Connected, repo: &Path, what: &str, want: &[(&String, &str)]) -> ProjectView {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        let view = open(c, repo).await;
        let at = |id: &str| view.cards.iter().find(|x| x.id == id).map(|x| x.home_board.clone()).unwrap_or_default();
        let linked = view.cards.iter().filter(|x| x.parent.is_some()).count() == 2;
        if linked && want.iter().all(|(id, board)| at(id) == *board) {
            return view;
        }
        let now: Vec<_> = view.cards.iter().map(|x| (x.title.clone(), x.home_board.clone())).collect();
        assert!(Instant::now() < deadline, "{what}: {now:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[test]
fn a_card_and_its_parts_move_together() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-groups-{tag}"));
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
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-groups-{tag}.sock"));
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
        let mut ids = Vec::new();
        for title in ["P", "A", "B"] {
            c.link.send(ClientMsg::CreateCard { project: p.clone(), title: title.into(), story: String::new(), request: None, id: None });
            let DaemonMsg::CardChanged { card, .. } = next(&mut c, title, |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.title == title)).await else { unreachable!() };
            ids.push(card.id);
        }
        let [top, a, b] = <[String; 3]>::try_from(ids).unwrap();
        for part in [&a, &b] {
            c.link.send(ClientMsg::LinkCard { project: p.clone(), card: part.clone(), parent: Some(top.clone()), needs: None });
        }
        on_boards(&mut c, &repo, "linked", &[(&top, "todo"), (&a, "todo"), (&b, "todo")]).await;
        let go = |card: &str, board: &str| ClientMsg::MoveCard { project: p.clone(), card: card.into(), board: board.into(), index: None };

        // The card moves: its parts go along, below it and in their order.
        c.link.send(go(&top, "planning"));
        let view = on_boards(&mut c, &repo, "all to Planning", &[(&top, "planning"), (&a, "planning"), (&b, "planning")]).await;
        assert_eq!(view.boards.iter().find(|x| x.id == "planning").unwrap().card_ids, [top.clone(), a.clone(), b.clone()]);

        // One part ahead leaves the card where it is; the last one takes it along.
        for (part, at) in [(&a, "planning"), (&b, "wip")] {
            let choice = WorkChoice::New { source: "main".into(), branch: format!("feature/{part}"), prefix: "feature".into() };
            c.link.send(ClientMsg::StartWork { project: p.clone(), card: part.clone(), choice });
            on_boards(&mut c, &repo, "after a part", &[(part, "wip"), (&top, at)]).await;
        }

        // A part further on stays there when the card goes back and on again.
        c.link.send(go(&a, "ready"));
        on_boards(&mut c, &repo, "A ahead", &[(&a, "ready"), (&b, "wip"), (&top, "wip")]).await;
        c.link.send(go(&top, "review"));
        on_boards(&mut c, &repo, "B catches up", &[(&a, "ready"), (&b, "review"), (&top, "review")]).await;
        c.link.send(go(&b, "ready"));
        let view = on_boards(&mut c, &repo, "all ready", &[(&a, "ready"), (&b, "ready"), (&top, "ready")]).await;

        // Into a branch: both parts are merged, and the card without a branch follows.
        for (part, file) in [(&a, "a.txt"), (&b, "b.txt")] {
            let tree = PathBuf::from(&view.cards.iter().find(|x| x.id == *part).unwrap().workspace.as_ref().unwrap().worktree);
            std::fs::write(tree.join(file), "x\n").unwrap();
            git(&tree, &["add", file]);
            git(&tree, &["commit", "-q", "-m", &format!("#{part}: adds {file}")]);
        }
        git(&repo, &["branch", "dev"]);
        c.link.send(ClientMsg::AddBoard { project: p.clone(), branch: "dev".into(), stage: Stage::Dev });
        let DaemonMsg::BoardsChanged { boards, .. } = next(&mut c, "the dev column", |m| matches!(m, DaemonMsg::BoardsChanged { boards, .. } if boards.iter().any(|b| b.name == "dev"))).await else { unreachable!() };
        let dev = boards.iter().find(|b| b.name == "dev").unwrap().id.clone();
        c.link.send(go(&top, &dev));
        on_boards(&mut c, &repo, "merged", &[(&a, &dev), (&b, &dev), (&top, &dev)]).await;
        let out = Command::new("git").arg("-C").arg(&repo).args(["ls-tree", "--name-only", "dev"]).output().unwrap();
        let files = String::from_utf8_lossy(&out.stdout).to_string();
        assert!(files.contains("a.txt") && files.contains("b.txt"), "{files}");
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

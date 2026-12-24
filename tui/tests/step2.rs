//! Build step 2, end to end against a real daemon: `tasktrail init`, boards, local tasks,
//! free moves, two windows kept in step, and the data still there after a daemon restart.
//!
//! Needs `tasktraild` built next to `tasktrail` (`cargo test` at the workspace root).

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
    let exe = exe("tasktraild");
    assert!(exe.exists(), "{} missing: run `cargo test` at the workspace root", exe.display());
    let child = Command::new(exe).env("TASKTRAIL_IDLE_EXIT", "30").env("TASKTRAIL_NO_TOAST", "1").spawn().unwrap();
    Daemon { child }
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
    tokio::time::timeout(Duration::from_secs(15), async {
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

async fn open(c: &mut Connected, path: &str) -> ProjectView {
    c.link.send(ClientMsg::OpenProject { path: path.into() });
    match next(c, "ProjectOpened", |m| matches!(m, DaemonMsg::ProjectOpened { .. })).await {
        DaemonMsg::ProjectOpened { project } => project,
        _ => unreachable!(),
    }
}

fn git(dir: &Path, args: &[&str]) {
    let ok = Command::new("git").arg("-C").arg(dir).args(args).output().unwrap().status.success();
    assert!(ok, "git {args:?} failed");
}

fn tasktrail(dir: &Path, args: &[&str]) -> String {
    let out = Command::new(exe("tasktrail")).current_dir(dir).args(args).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "tasktrail {args:?}: {text}");
    text
}

#[test]
fn boards_and_local_tasks_round_trip_through_the_daemon() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-step2-{tag}"));
    let _ = std::fs::remove_dir_all(&root);
    let repo = root.join("my-app");
    let data = root.join("data");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["remote", "add", "origin", "git@github.com:someone/my-app.git"]);
    git(&repo, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "start"]);
    git(&repo, &["branch", "develop"]);
    git(&repo, &["branch", "qa-env"]);
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-step2-{tag}.sock"));
    std::env::set_var("TASKTRAIL_DATA", &data);
    let sub = repo.join("src").display().to_string();

    let daemon = start_daemon();
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let card_id = rt.block_on(async {
        let mut a = connect().await;
        // Not a project yet.
        a.link.send(ClientMsg::OpenProject { path: sub.clone() });
        let m = next(&mut a, "NoProject", |m| matches!(m, DaemonMsg::NoProject { .. })).await;
        assert!(matches!(m, DaemonMsg::NoProject { repo_root: Some(_), .. }));

        // `tasktrail init` and `board add` from a subfolder go through the daemon.
        let out = tasktrail(&repo.join("src"), &["init"]);
        assert!(out.contains("is now a TaskTrail project (github.com-someone-my-app)"), "{out}");
        assert!(tasktrail(&repo, &["init"]).contains("already"));
        tasktrail(&repo, &["board", "add", "main", "--stage", "production"]);
        tasktrail(&repo, &["board", "add", "develop", "--stage", "dev"]);
        let out = tasktrail(&repo, &["rename", "Billing", "app"]);
        assert!(out.contains("Renamed my-app to Billing app"), "{out}");
        let list = tasktrail(&repo, &["board", "list"]);
        assert!(list.starts_with("Billing app (github.com-someone-my-app)"), "{list}");
        let order: Vec<&str> = ["To do", "Planning", "Work in Progress", "Review", "develop", "main"].to_vec();
        let pos: Vec<usize> = order.iter().map(|b| list.find(b).unwrap_or_else(|| panic!("{b} missing: {list}"))).collect();
        assert!(pos.windows(2).all(|w| w[0] < w[1]), "{list}");

        // Two windows on the same project.
        let view = open(&mut a, &sub).await;
        assert_eq!(view.meta.id, "github.com-someone-my-app");
        assert_eq!(view.meta.name, "Billing app");
        let mut b = connect().await;
        open(&mut b, &repo.display().to_string()).await;
        let p = view.meta.id.clone();

        a.link.send(ClientMsg::CreateCard { project: p.clone(), title: "Login page".into(), story: "As a user…".into(), request: None, id: None });
        let DaemonMsg::CardChanged { card, .. } = next(&mut b, "CardChanged in B", |m| matches!(m, DaemonMsg::CardChanged { .. })).await
        else {
            unreachable!()
        };
        assert!(card.id.starts_with("TT-") && card.home_board == "todo");

        // Free moves: Planning → Work in Progress → Planning → Work in Progress. (Onto a
        // destination board a card merges, which needs its branch: step 6.)
        for board in ["wip", "planning", "wip"] {
            a.link.send(ClientMsg::MoveCard { project: p.clone(), card: card.id.clone(), board: board.into(), index: None });
            next(&mut b, "BoardsChanged", |m| matches!(m, DaemonMsg::BoardsChanged { boards, .. }
                if boards.iter().any(|x| x.id == board && x.card_ids.contains(&card.id)))).await;
        }
        // A rename from one window reaches the other.
        a.link.send(ClientMsg::RenameProject { project: p.clone(), name: "Billing".into() });
        next(&mut b, "ProjectChanged", |m| matches!(m, DaemonMsg::ProjectChanged { project } if project.name == "Billing")).await;
        // A board with cards can't be removed; an error goes to the asker only.
        a.link.send(ClientMsg::RemoveBoard { project: p.clone(), board: "wip".into() });
        next(&mut a, "error for removing wip", |m| matches!(m, DaemonMsg::Error { .. })).await;

        a.link.send(ClientMsg::UpdateCard { project: p.clone(), card: card.id.clone(), title: Some("Login page v2".into()), story: Some("New story".into()) });
        next(&mut b, "renamed", |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.title == "Login page v2")).await;
        let doomed = {
            a.link.send(ClientMsg::CreateCard { project: p.clone(), title: "Throwaway".into(), story: String::new(), request: None, id: None });
            let DaemonMsg::CardChanged { card, .. } = next(&mut a, "second card", |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.title == "Throwaway")).await
            else {
                unreachable!()
            };
            card.id
        };
        a.link.send(ClientMsg::DeleteCard { project: p.clone(), card: doomed.clone(), parts: Default::default() });
        next(&mut b, "CardRemoved", |m| matches!(m, DaemonMsg::CardRemoved { card, .. } if *card == doomed)).await;
        card.id
    });
    // Cards and boards are written behind the daemon's loop (PLAN-34 pick 2): a hard kill
    // right after a change can lose the last ~100 ms, so the kill waits that long.
    std::thread::sleep(std::time::Duration::from_millis(300));
    drop(daemon);

    // A new daemon reads everything back from disk.
    let _daemon = start_daemon();
    rt.block_on(async {
        let mut c = connect().await;
        let view = open(&mut c, &repo.display().to_string()).await;
        assert_eq!(view.cards.len(), 1);
        assert_eq!(view.meta.name, "Billing");
        let wip = view.boards.iter().find(|b| b.id == "wip").unwrap();
        assert_eq!(wip.card_ids, vec![card_id.clone()]);
        c.link.send(ClientMsg::GetCard { project: view.meta.id.clone(), card: card_id.clone() });
        let DaemonMsg::CardDetail { card, story, timeline, .. } =
            next(&mut c, "CardDetail", |m| matches!(m, DaemonMsg::CardDetail { .. })).await
        else {
            unreachable!()
        };
        assert_eq!((card.title.as_str(), story.as_str()), ("Login page v2", "New story"));
        let kinds: Vec<&str> = timeline.iter().map(|e| e.kind.as_str()).collect();
        assert_eq!(kinds, ["created", "moved", "time", "moved", "moved", "renamed", "story edited"]);
        assert_eq!(timeline[1].detail, "To do → Work in Progress");

        // A new column: the branch list leaves out branches with a column already.
        let p = view.meta.id.clone();
        c.link.send(ClientMsg::ListBranches { project: p.clone() });
        let DaemonMsg::RepoBranches { list, .. } = next(&mut c, "RepoBranches", |m| matches!(m, DaemonMsg::RepoBranches { .. })).await
        else {
            unreachable!()
        };
        let names: Vec<&str> = list.branches.iter().map(|b| b.name.as_str()).collect();
        assert!(names.contains(&"qa-env") && !names.contains(&"develop"), "{names:?}");

        // A regular column goes after Work in Progress and Review; a card moved there keeps its stage.
        c.link.send(ClientMsg::AddColumn { project: p.clone(), name: "QA".into() });
        let DaemonMsg::BoardsChanged { boards, .. } = next(&mut c, "QA column", |m| matches!(m, DaemonMsg::BoardsChanged { boards, .. } if boards.iter().any(|b| b.id == "col:qa"))).await
        else {
            unreachable!()
        };
        let ids: Vec<&str> = boards.iter().map(|b| b.id.as_str()).collect();
        assert_eq!(ids, ["todo", "planning", "wip", "review", "ready", "col:qa", "dest:develop", "dest:main"]);
        c.link.send(ClientMsg::MoveCard { project: p.clone(), card: card_id.clone(), board: "col:qa".into(), index: None });
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "moved to QA", |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.home_board == "col:qa")).await
        else {
            unreachable!()
        };
        assert_eq!(card.stage, tasktrail_proto::CardStage::WorkInProgress);
    });
    drop(_daemon);
    let _ = std::fs::remove_dir_all(&root);
}

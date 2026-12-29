//! A column's settings (PLAN-47), end to end against a real daemon: making the branch
//! moves from Planning to To do, a column refuses a task that left it, and a new name is
//! kept across a restart.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use tasktrail_client::conn::{self, Connected};
use tasktrail_proto::{BoardSetup, BranchNeed, CardStage, ClientKind, ClientMsg, DaemonMsg, ReturnRule};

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
fn branch_and_return_are_settings_of_a_column() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-board-settings-{tag}"));
    let _ = std::fs::remove_dir_all(&root);
    let repo = root.join("app");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "t@example.com"]);
    git(&repo, &["config", "user.name", "t"]);
    std::fs::write(repo.join("README.md"), "app\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "first"]);

    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-board-settings-{tag}.sock"));
    std::env::set_var("TASKTRAIL_DATA", root.join("data"));
    std::env::set_var("TASKTRAIL_PORT_REGISTRY", root.join("port-blocks.txt"));
    std::env::set_var("TASKTRAIL_VIVASYNC_CONFIG", root.join("vivasync.json"));
    std::env::set_var("CLAUDE_CONFIG_DIR", root.join("claude-home"));
    std::env::set_var("TASKTRAIL_NO_TOAST", "1");
    std::env::set_var("TASKTRAIL_NO_OPEN", "1");
    std::env::set_var("TASKTRAIL_IDLE_EXIT", "30");

    let daemon = Daemon { child: Command::new(exe("tasktraild")).spawn().unwrap() };
    std::thread::sleep(Duration::from_millis(300));
    let out = Command::new(exe("tasktrail")).current_dir(&repo).arg("init").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let p = rt.block_on(async {
        let mut c = connect().await;
        c.link.send(ClientMsg::OpenProject { path: repo.display().to_string() });
        let DaemonMsg::ProjectOpened { project: view } = next(&mut c, "ProjectOpened", |m| matches!(m, DaemonMsg::ProjectOpened { .. })).await else { unreachable!() };
        let p = view.meta.id.clone();
        let mut settings = view.meta.settings.clone();
        settings.default_source = Some("main".into());
        c.link.send(ClientMsg::SetProjectSettings { project: p.clone(), settings: Box::new(settings) });
        next(&mut c, "settings saved", |m| matches!(m, DaemonMsg::ProjectChanged { project } if project.settings.default_source.as_deref() == Some("main"))).await;

        let set = |board: &str, name: &str, setup: BoardSetup| ClientMsg::SetBoard { project: p.clone(), board: board.into(), name: name.into(), setup };
        let branch = |b| BoardSetup { branch: Some(b), ..Default::default() };
        // Refused: the Worker's column can't do without a branch.
        c.link.send(set("wip", "Work in Progress", branch(BranchNeed::NotNeeded)));
        next(&mut c, "error: refused", |m| matches!(m, DaemonMsg::Error { message } if message.contains("needs the branch first"))).await;

        c.link.send(set("planning", "Design", branch(BranchNeed::NotNeeded)));
        next(&mut c, "renamed", |m| matches!(m, DaemonMsg::BoardsChanged { boards, .. } if boards.iter().any(|b| b.name == "Design"))).await;
        c.link.send(set("todo", "To do", branch(BranchNeed::MadeHere)));
        next(&mut c, "made on To do", |m| matches!(m, DaemonMsg::BoardsChanged { boards, .. } if boards.iter().any(|b| b.id == "todo" && b.branch_need() == BranchNeed::MadeHere))).await;
        c.link.send(set("wip", "Work in Progress", BoardSetup { returns: Some(ReturnRule::NeverOnceLeft), ..Default::default() }));
        next(&mut c, "return set", |m| matches!(m, DaemonMsg::BoardsChanged { boards, .. } if boards.iter().any(|b| b.id == "wip" && b.returns() == ReturnRule::NeverOnceLeft))).await;

        // A new task comes in on To do and gets its branch there, staying where it is.
        c.link.send(ClientMsg::CreateCard { project: p.clone(), title: "Export".into(), story: String::new(), request: None, id: None });
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "its branch", |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.workspace.is_some())).await else { unreachable!() };
        assert_eq!((card.home_board.as_str(), card.stage), ("todo", CardStage::Planning));
        assert!(Path::new(&card.workspace.as_ref().unwrap().worktree).exists());
        let id = card.id.clone();

        let to = |board: &str| ClientMsg::MoveCard { project: p.clone(), card: id.clone(), board: board.into(), index: None };
        c.link.send(to("wip"));
        next(&mut c, "on wip", |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.home_board == "wip")).await;
        c.link.send(to("review"));
        next(&mut c, "on review", |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.home_board == "review")).await;
        c.link.send(to("wip"));
        next(&mut c, "error: not back", |m| matches!(m, DaemonMsg::Error { message } if message.contains("Return setting"))).await;
        c.link.send(ClientMsg::MoveCard { project: p.clone(), card: id.clone(), board: "planning".into(), index: None });
        next(&mut c, "error: has branch", |m| matches!(m, DaemonMsg::Error { message } if message.contains("can't go back to Design"))).await;
        p
    });
    drop(daemon);

    // Kept across a restart.
    let _daemon = Daemon { child: Command::new(exe("tasktraild")).spawn().unwrap() };
    std::thread::sleep(Duration::from_millis(300));
    rt.block_on(async {
        let mut c = connect().await;
        c.link.send(ClientMsg::OpenProject { path: repo.display().to_string() });
        let DaemonMsg::ProjectOpened { project: view } = next(&mut c, "ProjectOpened", |m| matches!(m, DaemonMsg::ProjectOpened { .. })).await else { unreachable!() };
        assert_eq!(view.meta.id, p);
        let board = |id: &str| view.boards.iter().find(|b| b.id == id).unwrap().clone();
        assert_eq!((board("planning").name.as_str(), board("planning").branch_need()), ("Design", BranchNeed::NotNeeded));
        assert_eq!(board("wip").returns(), ReturnRule::NeverOnceLeft);
    });
    let _ = std::fs::remove_dir_all(&root);
}

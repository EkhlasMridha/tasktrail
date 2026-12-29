//! A card's worktree is made by the daemon, whatever the windows do meanwhile: a window
//! that leaves the project and comes back is told it is still being made, asking again
//! joins it, and with every window closed the daemon finishes it and starts the Planner.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use tasktrail_client::conn::{self, Connected};
use tasktrail_proto::{AgentRole, CardStage, ClientKind, ClientMsg, DaemonMsg, ProjectView, WorkChoice};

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

fn fake_claude(root: &Path) -> PathBuf {
    let fake = root.join(if cfg!(windows) { "fake-claude.cmd" } else { "fake-claude" });
    std::fs::write(&fake, if cfg!(windows) { "@echo off\r\nping -n 60 127.0.0.1 >nul\r\n" } else { "#!/bin/sh\nsleep 60\n" }).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    fake
}

/// A worktree that takes about 8 seconds to make.
fn slow_script() -> String {
    let wait = if cfg!(windows) { "ping -n 9 127.0.0.1 >nul" } else { "sleep 8" };
    format!("{wait} && git worktree add --quiet \"{{worktree}}\" {{branch}}")
}

#[test]
fn a_worktree_is_made_through_a_project_switch_and_with_tasktrail_closed() {
    let root = std::env::temp_dir().join(format!("tasktrail-making-{}", std::process::id()));
    let repo = repo_in(&root);
    set_env(&root, "making");
    std::env::set_var("TASKTRAIL_CLAUDE", fake_claude(&root));
    // Far shorter than the worktree takes: the daemon must not go meanwhile.
    std::env::set_var("TASKTRAIL_IDLE_EXIT", "1");

    let mut daemon = start_daemon();
    let out = Command::new(exe("tasktrail")).current_dir(&repo).arg("init").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let mut c = connect().await;
        let view = open(&mut c, &repo).await;
        let p = view.meta.id.clone();
        let mut settings = view.meta.settings.clone();
        settings.setup.provider = tasktrail_core::settings::SetupProvider::Script;
        settings.setup.script = Some(slow_script());
        c.link.send(ClientMsg::SetProjectSettings { project: p.clone(), settings: Box::new(settings) });
        next(&mut c, "the settings", |m| matches!(m, DaemonMsg::ProjectChanged { .. })).await;
        c.link.send(ClientMsg::CreateCard { project: p.clone(), title: "Invoice export".into(), story: "As CSV.".into(), request: None, id: None });
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "the card", |m| matches!(m, DaemonMsg::CardChanged { .. })).await else { unreachable!() };
        let id = card.id;
        c.link.send(ClientMsg::MoveCard { project: p.clone(), card: id.clone(), board: "planning".into(), index: None });
        next(&mut c, "on Planning", |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.home_board == "planning")).await;
        let prepare = || ClientMsg::PrepareWork {
            project: p.clone(),
            card: id.clone(),
            choice: WorkChoice::New { source: "main".into(), branch: "feature/a".into(), prefix: "feature".into() },
            cols: 100,
            rows: 30,
        };
        c.link.send(prepare());
        next(&mut c, "progress", |m| matches!(m, DaemonMsg::WorkProgress { .. })).await;

        // To another project and back, once the setup script has the word (it says nothing
        // more until it ends): the card still says what is going on.
        tokio::time::sleep(Duration::from_secs(2)).await;
        while c.inbox.try_recv().is_ok() {}
        c.link.send(ClientMsg::CloseProject { project: p.clone() });
        let view = open(&mut c, &repo).await;
        let card = view.cards.iter().find(|x| x.id == id).unwrap();
        assert!(card.workspace.is_none(), "not made yet, or this proves nothing");
        tokio::time::timeout(Duration::from_secs(2), next(&mut c, "progress again", |m| matches!(m, DaemonMsg::Making { card, text: Some(_), .. } if *card == id)))
            .await
            .expect("the window that came back is told the worktree is being made");

        // Asked again meanwhile: it joins the one being made, with no error.
        c.link.send(prepare());
        next(&mut c, "joined", |m| matches!(m, DaemonMsg::Notice { text } if text.contains("already being made"))).await;

        // TaskTrail closes: the daemon carries on without a window.
        drop(c);
        let done = Instant::now() + Duration::from_secs(25);
        let tree = root.join("app.feature-a");
        while !tree.join("README.md").exists() {
            assert!(daemon.child.try_wait().unwrap().is_none(), "the daemon went while it made the worktree");
            assert!(Instant::now() < done, "the worktree was never made");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(daemon.child.try_wait().unwrap().is_none(), "its Planner runs, so the daemon stays");

        let mut c = connect().await;
        let view = open(&mut c, &repo).await;
        let card = view.cards.iter().find(|x| x.id == id).unwrap();
        assert_eq!(card.workspace.as_ref().map(|w| w.branch.as_str()), Some("feature/a"));
        assert_eq!(card.stage, CardStage::Planning);
        assert!(card.agent(AgentRole::Planner).is_some_and(|a| a.status.is_running()), "the Planner started by itself: {:?}", card.agents);
    });
    drop(daemon);
    let _ = std::fs::remove_dir_all(&root);
}

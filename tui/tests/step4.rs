//! Build step 4, end to end against a real daemon: moving a task to Work in Progress
//! with a new branch, the builtin setup (worktree, env files, port), a dev server that
//! answers on the task's port and stops again, and TaskTrail's commit tag.
//!
//! Needs `tasktraild` built next to `tasktrail` (`cargo build` at the workspace root).
//! The port registry and vivasync's config are scratch files here.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use tasktrail_client::conn::{self, Connected};
use tasktrail_proto::{ClientKind, ClientMsg, DaemonMsg, ProjectView, WorkChoice};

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
    tokio::time::timeout(Duration::from_secs(60), async {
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

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A free port block: the test's branch name is picked so its block is not in use.
fn free_block_branch() -> (String, u32) {
    for i in 0.. {
        let branch = format!("feature/dev@step4-{}-{i}", std::process::id());
        let block = tasktrail_setup::ports::cksum(branch.as_bytes()) % 1000;
        let port = 20000 + block * 10;
        if std::net::TcpListener::bind(("127.0.0.1", port as u16)).is_ok() {
            return (branch, port);
        }
    }
    unreachable!()
}

#[test]
fn work_in_progress_makes_a_workspace_that_runs_and_tags_commits() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-step4-{tag}"));
    let _ = std::fs::remove_dir_all(&root);
    let repo = root.join("shop");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "t@example.com"]);
    git(&repo, &["config", "user.name", "t"]);
    std::fs::write(repo.join(".gitignore"), ".env*\n").unwrap();
    // The dev "server": prints 80 lines, then listens on PORT until stopped (PowerShell on Windows).
    std::fs::write(
        repo.join("serve.ps1"),
        "param([int]$Port)\n$l = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, $Port)\n1..80 | ForEach-Object { Write-Host \"request $_\" }\n$l.Start()\nwhile ($true) { Start-Sleep -Seconds 1 }\n",
    )
    .unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "first"]);
    std::fs::write(repo.join(".env.local.dev"), "PORT=3000\nAPI_URL=http://localhost:4000\n").unwrap();

    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-step4-{tag}.sock"));
    std::env::set_var("TASKTRAIL_DATA", root.join("data"));
    std::env::set_var("TASKTRAIL_PORT_REGISTRY", root.join("port-blocks.txt"));
    std::env::set_var("TASKTRAIL_VIVASYNC_CONFIG", root.join("vivasync.json"));
    std::env::set_var("TASKTRAIL_NO_TOAST", "1");
    std::env::set_var("TASKTRAIL_NO_OPEN", "1");
    // The Worker starts on the move to Work in Progress: a fake Claude that just exits.
    let fake = root.join("fake-claude.cmd");
    std::fs::write(&fake, "@echo off\r\n").unwrap();
    std::env::set_var("TASKTRAIL_CLAUDE", &fake);
    // Claude Code's config (trust entries) stays in the test's folder, not in ~/.claude.json.
    std::env::set_var("CLAUDE_CONFIG_DIR", root.join("claude-home"));
    std::env::set_var("TASKTRAIL_IDLE_EXIT", "30");

    let tt = |args: &[&str]| {
        let out = Command::new(exe("tasktrail")).current_dir(&repo).args(args).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "tasktrail {args:?}: {text}");
        text
    };
    // Started here, not by the CLI, so it doesn't hold the CLI's output pipes open.
    let _daemon = Daemon { child: Command::new(exe("tasktraild")).spawn().unwrap() };
    std::thread::sleep(Duration::from_millis(300));
    tt(&["init"]);
    tt(&["config", "set", "dev.command", "powershell -NoProfile -ExecutionPolicy Bypass -File serve.ps1 -Port {port}"]);

    let (branch, port) = free_block_branch();
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let (worktree, card) = rt.block_on(async {
        let mut c = connect().await;
        c.link.send(ClientMsg::OpenProject { path: repo.display().to_string() });
        let DaemonMsg::ProjectOpened { project } = next(&mut c, "ProjectOpened", |m| matches!(m, DaemonMsg::ProjectOpened { .. })).await else {
            unreachable!()
        };
        let ProjectView { meta, .. } = project;
        let p = meta.id.clone();
        c.link.send(ClientMsg::CreateCard { project: p.clone(), title: "Step four".into(), story: String::new(), request: None, id: None });
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "CardChanged", |m| matches!(m, DaemonMsg::CardChanged { .. })).await else {
            unreachable!()
        };
        let id = card.id.clone();

        c.link.send(ClientMsg::GetBranches { project: p.clone(), card: id.clone() });
        let DaemonMsg::Branches { list, .. } = next(&mut c, "Branches", |m| matches!(m, DaemonMsg::Branches { .. })).await else {
            unreachable!()
        };
        assert_eq!(list.environments, ["dev"]);
        assert_eq!(list.primary_branch.as_deref(), Some("main"));

        let choice = WorkChoice::New { source: "main".into(), branch: branch.clone(), prefix: "feature".into() };
        c.link.send(ClientMsg::StartWork { project: p.clone(), card: id.clone(), choice });
        next(&mut c, "WorkDone", |m| matches!(m, DaemonMsg::WorkDone { .. })).await;
        // The card got its workspace and moved from Planning to Work in Progress.
        c.link.send(ClientMsg::OpenProject { path: repo.display().to_string() });
        let opened = next(&mut c, "ProjectOpened", |m| matches!(m, DaemonMsg::ProjectOpened { .. })).await;
        let DaemonMsg::ProjectOpened { project } = opened else { unreachable!() };
        let card = project.cards.iter().find(|c| c.id == id).unwrap().clone();
        let ws = card.workspace.clone().expect("workspace");
        assert_eq!(ws.branch, branch);
        assert_eq!(ws.port, Some(port));
        assert_eq!(project.meta.last_prefix.as_deref(), Some("feature"));
        // In Work in Progress, or already in Review: the fake Claude exits at once, which
        // counts as the Worker finishing.
        let home = project.boards.iter().find(|b| b.card_ids.contains(&id)).unwrap();
        assert!(home.kind.is_work(), "{:?}", project.boards);
        let env = std::fs::read_to_string(Path::new(&ws.worktree).join(".env.local.dev")).unwrap();
        // PORT gets the task's port; URLs of other apps change only through a linked group.
        assert_eq!(env, format!("PORT={port}\nAPI_URL=http://localhost:4000\n"));

        // Run: a dev session for the card, answering on the port.
        c.link.send(ClientMsg::RunDev { project: p.clone(), card: id.clone() });
        let started = next(&mut c, "dev session", |m| matches!(m, DaemonMsg::SessionChanged { info } if info.card.as_deref() == Some(&id) && tasktrail_proto::is_dev_session(info))).await;
        let DaemonMsg::SessionChanged { info: dev } = started else { unreachable!() };
        next(&mut c, "starting notice", |m| matches!(m, DaemonMsg::Notice { text } if text.starts_with("Starting ") && text.contains("'s dev server ("))).await;
        let deadline = Instant::now() + Duration::from_secs(30);
        while !tasktrail_setup::dev::is_listening(port) {
            assert!(Instant::now() < deadline, "the dev server never listened on {port}");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        c.link.send(ClientMsg::RunDev { project: p.clone(), card: id.clone() });
        next(&mut c, "error: already running", |m| matches!(m, DaemonMsg::Error { message } if message.contains("already running"))).await;

        // Its whole output can be read, not only the last screen.
        let output = |m: DaemonMsg| {
            let DaemonMsg::TermHistory { lines, .. } = m else { unreachable!() };
            lines.iter().map(|l| l.iter().map(|s| s.text.as_str()).collect::<String>()).collect::<Vec<_>>()
        };
        let all_80 = |lines: &[String]| (1..=80).all(|i| lines.iter().filter(|l| **l == format!("request {i}")).count() == 1);
        c.link.send(ClientMsg::GetTermHistory { session: dev.id.clone() });
        let lines = output(next(&mut c, "history", |m| matches!(m, DaemonMsg::TermHistory { .. })).await);
        assert!(all_80(&lines), "{lines:#?}");

        // Stop: the session ends and the port is free.
        c.link.send(ClientMsg::StopDev { project: p.clone(), card: id.clone() });
        next(&mut c, "stopped", |m| matches!(m, DaemonMsg::Notice { text } if text.contains("stopped"))).await;
        let deadline = Instant::now() + Duration::from_secs(15);
        while tasktrail_setup::dev::is_listening(port) {
            assert!(Instant::now() < deadline, "port {port} still answers after stop");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        // Its output is still there: why a server stopped is read in it.
        c.link.send(ClientMsg::GetTermHistory { session: dev.id.clone() });
        let lines = output(next(&mut c, "history after the stop", |m| matches!(m, DaemonMsg::TermHistory { .. })).await);
        assert!(all_80(&lines), "{lines:#?}");
        (ws.worktree, id)
    });

    // A commit in the worktree is tagged with the task id by TaskTrail's hook.
    let tree = Path::new(&worktree);
    std::fs::write(tree.join("a.txt"), "a").unwrap();
    git(tree, &["add", "a.txt"]);
    git(tree, &["commit", "-q", "-m", "add a"]);
    assert_eq!(git(tree, &["log", "-1", "--format=%s"]), format!("#{card}: add a"));
    // A message that is already tagged stays as it is.
    std::fs::write(tree.join("b.txt"), "b").unwrap();
    git(tree, &["add", "b.txt"]);
    git(tree, &["commit", "-q", "-m", "#XX-1: other task"]);
    assert_eq!(git(tree, &["log", "-1", "--format=%s"]), "#XX-1: other task");

    drop(rt);
    let _ = git(&repo, &["worktree", "remove", "--force", &worktree]);
    let _ = std::fs::remove_dir_all(&root);
}

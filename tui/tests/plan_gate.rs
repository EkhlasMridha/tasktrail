//! The plan gate, end to end against a real daemon: a new task comes in on To do, the
//! Planner moves it to Planning, and when the plan is written the card waits there as
//! "plan ready", even with a default source branch set. Approving it (making its branch,
//! `W`) moves it to Work in Progress and the Worker starts by itself.
//!
//! Claude is a fake script (`TASKTRAIL_CLAUDE`) that waits.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use tasktrail_client::conn::{self, Connected};
use tasktrail_proto::{AgentRole, ClientKind, ClientMsg, DaemonMsg, ProjectView};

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

/// What `tasktrail hook` gets from Claude Code, for one session.
fn hook(session: &str, json: &str) {
    let mut child = Command::new(exe("tasktrail"))
        .arg("hook")
        .env("TASKTRAIL_SESSION", session)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(json.as_bytes()).unwrap();
    assert!(child.wait().unwrap().success());
}


#[test]
fn a_plan_waits_for_approval_then_the_worker_starts_by_itself() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-plangate-{tag}"));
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
    std::fs::write(&fake, "@echo off\r\nping -n 30 127.0.0.1 >nul\r\n").unwrap();
    let data = root.join("data");
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-plangate-{tag}.sock"));
    std::env::set_var("TASKTRAIL_DATA", &data);
    std::env::set_var("TASKTRAIL_PORT_REGISTRY", root.join("port-blocks.txt"));
    std::env::set_var("TASKTRAIL_VIVASYNC_CONFIG", root.join("vivasync.json"));
    std::env::set_var("TASKTRAIL_CLAUDE", &fake);
    std::env::set_var("TASKTRAIL_NO_TOAST", "1");
    std::env::set_var("TASKTRAIL_NO_OPEN", "1");
    std::env::set_var("TASKTRAIL_IDLE_EXIT", "30");
    std::env::set_var("CLAUDE_CONFIG_DIR", root.join("claude-home"));

    let _daemon = start_daemon();
    let out = Command::new(exe("tasktrail")).current_dir(&repo).arg("init").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let mut c = connect().await;
        let view = open(&mut c, &repo).await;
        let p = view.meta.id.clone();
        assert_eq!(view.boards[0].id, "todo", "a new project starts with To do");

        // A default source is set: the old behaviour would have moved the card on by itself.
        let mut settings = view.meta.settings.clone();
        settings.default_source = Some("main".into());
        assert!(!settings.auto_approve_plan, "approving by itself is off by default");
        c.link.send(ClientMsg::SetProjectSettings { project: p.clone(), settings: Box::new(settings) });
        next(&mut c, "settings saved", |m| matches!(m, DaemonMsg::ProjectChanged { project } if project.settings.default_source.as_deref() == Some("main"))).await;

        // A task with no story: it comes in on To do, and the Planner may still run on it.
        c.link.send(ClientMsg::CreateCard { project: p.clone(), title: "Export invoices".into(), story: String::new(), request: None, id: None });
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "CardChanged", |m| matches!(m, DaemonMsg::CardChanged { .. })).await else { unreachable!() };
        assert_eq!(card.home_board, "todo");
        let id = card.id;
        let card_dir = data.join("projects").join(&p).join("cards").join(&id);

        // The Planner starts from To do: the card moves onto Planning first. Its prompt
        // says there is only a title, and how to work from one.
        c.link.send(ClientMsg::StartAgent { project: p.clone(), card: id.clone(), role: AgentRole::Planner, cols: 100, rows: 30 });
        let DaemonMsg::SessionStarted { info } = next(&mut c, "Planner", |m| matches!(m, DaemonMsg::SessionStarted { info } if info.role == Some(AgentRole::Planner))).await else { unreachable!() };
        let prompt = std::fs::read_to_string(data.join("daemon").join("sessions").join(&info.id).join("prompt.md")).unwrap();
        assert!(prompt.contains("only a title") && prompt.contains("> Export invoices") && prompt.contains("Assumptions") && prompt.contains("ask the user"), "{prompt}");
        c.link.send(ClientMsg::GetCard { project: p.clone(), card: id.clone() });
        let DaemonMsg::CardDetail { card, .. } = next(&mut c, "CardDetail", |m| matches!(m, DaemonMsg::CardDetail { .. })).await else { unreachable!() };
        assert_eq!(card.home_board, "planning", "the Planner works on Planning");
        // In a worktree of its own, made first from the default source: it plans from the code.
        let ws = card.workspace.clone().expect("the worktree is made before the Planner starts");
        assert!(std::path::Path::new(&ws.worktree).join("README.md").exists(), "{ws:?}");
        assert_eq!(ws.branch, format!("feature/{}", id.to_lowercase()), "named as quick start names it");

        // The plan is written and the Planner says it is done.
        std::fs::write(card_dir.join("plan.md"), "1. Add the export\n2. Test it\n").unwrap();
        c.link.send(ClientMsg::AgentEvent { session: info.id.clone(), action: tasktrail_proto::AgentAction::Done, stamp: None });
        let DaemonMsg::AgentAnswer { ok, text } = next(&mut c, "AgentAnswer", |m| matches!(m, DaemonMsg::AgentAnswer { .. })).await else { unreachable!() };
        assert!(ok && text.contains("approv"), "the Planner is told the plan waits for approval: {text}");
        hook(&info.id, r#"{"hook_event_name":"Stop"}"#);

        // The card waits as "plan ready" on Planning, in its worktree, with no Worker.
        let mine = id.clone();
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "plan ready", move |m| {
            matches!(m, DaemonMsg::CardChanged { card, .. } if card.id == mine && card.waits.as_deref().is_some_and(|w| w.starts_with("plan ready")))
        })
        .await
        else {
            unreachable!()
        };
        assert_eq!((card.home_board.as_str(), card.workspace.is_some()), ("planning", true));
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(!c_has_worker(&mut c), "the Worker has not started");

        // Approving (W, with the worktree there already): the card goes to Work in Progress
        // and the Worker starts in the same worktree.
        c.link.send(ClientMsg::StartAgent { project: p.clone(), card: id.clone(), role: AgentRole::Worker, cols: 100, rows: 30 });
        let worker = match next(&mut c, "the Worker starts", |m| {
            matches!(m, DaemonMsg::SessionStarted { info } | DaemonMsg::SessionChanged { info } if info.role == Some(AgentRole::Worker) && info.status.is_running())
        })
        .await
        {
            DaemonMsg::SessionStarted { info } | DaemonMsg::SessionChanged { info } => info,
            _ => unreachable!(),
        };
        c.link.send(ClientMsg::GetCard { project: p.clone(), card: id.clone() });
        let DaemonMsg::CardDetail { card, .. } = next(&mut c, "CardDetail", |m| matches!(m, DaemonMsg::CardDetail { .. })).await else { unreachable!() };
        assert_eq!((card.home_board.as_str(), card.workspace.map(|w| w.worktree)), ("wip", Some(ws.worktree.clone())));

        // Planning again, with the Worker running: refused, and the card stays put.
        c.link.send(ClientMsg::Replan { project: p.clone(), card: id.clone(), cols: 100, rows: 30 });
        let DaemonMsg::Error { message } = next(&mut c, "error: the Worker is busy", |m| matches!(m, DaemonMsg::Error { .. })).await else { unreachable!() };
        assert!(message.contains("is working on") && message.contains("stop it first"), "{message}");

        // The Worker is stopped; now the Planner runs once more, past Planning, and the
        // card stays on Work in Progress.
        c.link.send(ClientMsg::KillSession { session: worker.id.clone() });
        next(&mut c, "the Worker stops", |m| matches!(m, DaemonMsg::SessionChanged { info } if info.id == worker.id && !info.status.is_running())).await;
        // (The first Planner stopped when the card left Planning; give its exit a moment.)
        let planner = loop {
            c.link.send(ClientMsg::Replan { project: p.clone(), card: id.clone(), cols: 100, rows: 30 });
            match next(&mut c, "error: the re-plan Planner", |m| matches!(m, DaemonMsg::SessionStarted { .. } | DaemonMsg::Error { .. })).await {
                DaemonMsg::SessionStarted { info } if info.role == Some(AgentRole::Planner) => break info,
                DaemonMsg::Error { message } if message.contains("is working on") => tokio::time::sleep(Duration::from_millis(300)).await,
                other => panic!("{other:?}"),
            }
        };
        let prompt = std::fs::read_to_string(data.join("daemon").join("sessions").join(&planner.id).join("prompt.md")).unwrap();
        assert!(prompt.contains("planning again") && !prompt.contains("Don't change"), "{prompt}");
        c.link.send(ClientMsg::GetCard { project: p.clone(), card: id.clone() });
        let DaemonMsg::CardDetail { card, .. } = next(&mut c, "CardDetail", |m| matches!(m, DaemonMsg::CardDetail { .. })).await else { unreachable!() };
        assert_eq!(card.home_board, "wip", "re-planning doesn't move the card");

        // Done: the card stays, and the Worker comes back, told to read the new plan.
        std::fs::write(card_dir.join("plan.md"), "1. Add the export\n2. Test it\n3. Also CSV\n").unwrap();
        c.link.send(ClientMsg::AgentEvent { session: planner.id.clone(), action: tasktrail_proto::AgentAction::Done, stamp: None });
        let DaemonMsg::AgentAnswer { ok, .. } = next(&mut c, "AgentAnswer", |m| matches!(m, DaemonMsg::AgentAnswer { .. })).await else { unreachable!() };
        assert!(ok);
        hook(&planner.id, r#"{"hook_event_name":"Stop"}"#);
        next(&mut c, "the Worker returns", |m| matches!(m, DaemonMsg::SessionChanged { info } if info.role == Some(AgentRole::Worker) && info.id != worker.id && info.status.is_running())).await;

        // (The re-plan's Planner is told to stop; until it has, a start would give it back.)
        next(&mut c, "the re-plan's Planner stops", |m| matches!(m, DaemonMsg::SessionChanged { info } if info.id == planner.id && !info.status.is_running())).await;

        // Something was missed: the user moves the card back to Planning, in its worktree.
        let mine = id.clone();
        c.link.send(ClientMsg::MoveCard { project: p.clone(), card: id.clone(), board: "planning".into(), index: None });
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "back on Planning", move |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.id == mine && card.home_board == "planning")).await else { unreachable!() };
        assert_eq!(card.workspace.map(|w| w.worktree), Some(ws.worktree.clone()), "it keeps its worktree");
        c.link.send(ClientMsg::StartAgent { project: p.clone(), card: id.clone(), role: AgentRole::Planner, cols: 100, rows: 30 });
        let DaemonMsg::SessionStarted { info } = next(&mut c, "the Planner again", |m| matches!(m, DaemonMsg::SessionStarted { info } if info.role == Some(AgentRole::Planner))).await else { unreachable!() };
        std::fs::write(card_dir.join("plan.md"), "1. Add the export\n2. Also PDF\n").unwrap();
        c.link.send(ClientMsg::AgentEvent { session: info.id.clone(), action: tasktrail_proto::AgentAction::Done, stamp: None });
        let DaemonMsg::AgentAnswer { ok, text } = next(&mut c, "AgentAnswer", |m| matches!(m, DaemonMsg::AgentAnswer { .. })).await else { unreachable!() };
        assert!(ok, "{text}");
        hook(&info.id, r#"{"hook_event_name":"Stop"}"#);
        // The plan waits for approval again, and the Worker will be told that it changed.
        let mine = id.clone();
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "plan ready again", move |m| {
            matches!(m, DaemonMsg::CardChanged { card, .. } if card.id == mine && card.waits.as_deref().is_some_and(|w| w.starts_with("plan ready")))
        })
        .await
        else {
            unreachable!()
        };
        assert!(card.next_steps.get(&AgentRole::Worker).is_some_and(|s| s.contains("changed the plan")), "{:?}", card.next_steps);
    });
}

/// Whether a Worker session has been announced to this window already.
fn c_has_worker(c: &mut Connected) -> bool {
    let mut seen = false;
    while let Ok(m) = c.inbox.try_recv() {
        if matches!(m, DaemonMsg::SessionStarted { info } | DaemonMsg::SessionChanged { info } if info.role == Some(AgentRole::Worker)) {
            seen = true;
        }
    }
    seen
}

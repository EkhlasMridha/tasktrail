//! Build step 5, end to end against a real daemon: the Planner and the Worker as card
//! agents, hook events updating the card, the plan picked up, planning locked, models per
//! role, and Interrupted agents resumed after the daemon restarts.
//!
//! Claude is a fake script (`TASKTRAIL_CLAUDE`) that logs its arguments and waits.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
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

/// The fake Claude's invocations so far, one line each.
fn calls(log: &Path) -> Vec<String> {
    std::fs::read_to_string(log).unwrap_or_default().lines().map(String::from).collect()
}

async fn wait_calls(log: &Path, n: usize) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let c = calls(log);
        if c.len() >= n {
            return c;
        }
        assert!(Instant::now() < deadline, "fake claude ran {} times, expected {n}", c.len());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[test]
fn planner_and_worker_run_as_card_agents() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-step5-{tag}"));
    let _ = std::fs::remove_dir_all(&root);
    let repo = root.join("app");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "t@example.com"]);
    git(&repo, &["config", "user.name", "t"]);
    std::fs::write(repo.join("README.md"), "app\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "first"]);

    let log = root.join("claude-calls.txt");
    let fake = root.join("fake-claude.cmd");
    // `--version` and `--help` (the daemon asks once) answer at once and aren't agent runs.
    std::fs::write(&fake, "@echo off\r\nif \"%1\"==\"--version\" goto version\r\nif \"%1\"==\"--help\" exit /b 0\r\necho %*>>\"%TASKTRAIL_FAKE_LOG%\"\r\nping -n 20 127.0.0.1 >nul\r\nexit /b 0\r\n:version\r\necho 2.1.353 (Claude Code)\r\n").unwrap();
    let data = root.join("data");
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-step5-{tag}.sock"));
    std::env::set_var("TASKTRAIL_DATA", &data);
    std::env::set_var("TASKTRAIL_PORT_REGISTRY", root.join("port-blocks.txt"));
    std::env::set_var("TASKTRAIL_VIVASYNC_CONFIG", root.join("vivasync.json"));
    std::env::set_var("TASKTRAIL_CLAUDE", &fake);
    std::env::set_var("TASKTRAIL_FAKE_LOG", &log);
    std::env::set_var("TASKTRAIL_NO_TOAST", "1");
    std::env::set_var("TASKTRAIL_NO_OPEN", "1");
    std::env::set_var("TASKTRAIL_IDLE_EXIT", "30");
    // Where Claude Code keeps its conversations: TaskTrail resumes only one saved there.
    let claude_home = root.join("claude-home");
    std::env::set_var("CLAUDE_CONFIG_DIR", &claude_home);

    let daemon = start_daemon();
    let out = Command::new(exe("tasktrail")).current_dir(&repo).arg("init").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let (p, id, worker_uuid) = rt.block_on(async {
        let mut c = connect().await;
        let p = open(&mut c, &repo).await.meta.id;
        c.link.send(ClientMsg::CreateCard { project: p.clone(), title: "Plan me".into(), story: "As a user I want X.".into(), request: None, id: None });
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "CardChanged", |m| matches!(m, DaemonMsg::CardChanged { .. })).await else {
            unreachable!()
        };
        let id = card.id;
        let card_dir = data.join("projects").join(&p).join("cards").join(&id);

        // The Planner: Claude with the role's model, a session id we chose, the card folder.
        c.link.send(ClientMsg::StartAgent { project: p.clone(), card: id.clone(), role: AgentRole::Planner, cols: 100, rows: 30 });
        let DaemonMsg::SessionStarted { info } = next(&mut c, "SessionStarted", |m| matches!(m, DaemonMsg::SessionStarted { .. })).await else {
            unreachable!()
        };
        assert_eq!((info.card.as_deref(), info.role), (Some(id.as_str()), Some(AgentRole::Planner)));
        let planner_uuid = info.agent_session_id.clone().unwrap();
        let first = wait_calls(&log, 1).await.remove(0);
        assert!(first.contains("--model opus") && first.contains(&format!("--session-id {planner_uuid}")), "{first}");
        // The prompt has line breaks (the story), so a .cmd gets it through a file.
        assert!(first.contains("prompt.md"), "{first}");
        let prompt = std::fs::read_to_string(data.join("daemon").join("sessions").join(&info.id).join("prompt.md")).unwrap();
        assert!(prompt.contains("agent send`") && !prompt.contains("plan.md") && prompt.contains("Planner") && prompt.contains("As a user I want X."), "{prompt}");

        // A question from Claude: the session and the card wait for the user.
        hook(&info.id, r#"{"hook_event_name":"Notification","message":"May I read src?"}"#);
        next(&mut c, "card waiting", |m| {
            matches!(m, DaemonMsg::CardChanged { card, .. } if card.agent(AgentRole::Planner).is_some_and(|a| a.status == AgentStatus::WaitingForInput))
        })
        .await;

        // The Planner writes the plan and stops: the windows get it.
        // It sends the plan as its shell does: on standard input, in two parts.
        let send = |args: &[&str], text: &[u8]| {
            let mut cmd = Command::new(exe("tasktrail"));
            cmd.arg("agent").args(args).env("TASKTRAIL_SESSION", &info.id).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped());
            let mut child = cmd.spawn().unwrap();
            std::io::Write::write_all(&mut child.stdin.take().unwrap(), text).unwrap();
            child
        };
        for (args, text) in [(&["send"][..], &b"\xef\xbb\xbf1. Do X\r\n"[..]), (&["send", "--add"][..], "2. Test X → \"y\"\n".as_bytes())] {
            let out = tokio::task::spawn_blocking({
                let child = send(args, text);
                move || child.wait_with_output().unwrap()
            })
            .await
            .unwrap();
            assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("on the card's channel"), "{out:?}");
        }
        assert!(!card_dir.join("plan.md").exists(), "no file is made for it");
        hook(&info.id, r#"{"hook_event_name":"Stop"}"#);
        let DaemonMsg::PlanChanged { plan, .. } = next(&mut c, "PlanChanged", |m| matches!(m, DaemonMsg::PlanChanged { .. })).await else {
            unreachable!()
        };
        assert_eq!(plan, "1. Do X\n2. Test X → \"y\"\n");

        // A model for this card's Worker; it becomes the Worker default too.
        c.link.send(ClientMsg::SetCardModel { project: p.clone(), card: id.clone(), role: AgentRole::Worker, model: Some("haiku".into()) });
        next(&mut c, "new default", |m| matches!(m, DaemonMsg::Config { settings, .. } if settings.models.worker == "haiku")).await;

        // To Work in Progress: the workspace, then the Worker starts from the plan.
        let choice = WorkChoice::New { source: "main".into(), branch: "feature/plan-me".into(), prefix: "feature".into() };
        c.link.send(ClientMsg::StartWork { project: p.clone(), card: id.clone(), choice });
        // The worktree is made; the Worker waits for the user to start it.
        next(&mut c, "WorkDone", |m| matches!(m, DaemonMsg::WorkDone { .. })).await;
        c.link.send(ClientMsg::StartAgent { project: p.clone(), card: id.clone(), role: AgentRole::Worker, cols: 100, rows: 30 });
        let DaemonMsg::SessionStarted { info: worker } = next(&mut c, "Worker", |m| {
            matches!(m, DaemonMsg::SessionStarted { info } if info.role == Some(AgentRole::Worker))
        })
        .await
        else {
            unreachable!()
        };
        let second = wait_calls(&log, 2).await.remove(1);
        assert!(second.contains("--model haiku") && second.contains("prompt.md"), "{second}");
        let prompt = std::fs::read_to_string(data.join("daemon").join("sessions").join(&worker.id).join("prompt.md")).unwrap();
        assert!(!prompt.contains(".md`") && prompt.contains("feature/plan-me"), "{prompt}");
        // The brief is in the prompt: the plan, then the story it was made from.
        let brief = prompt.split_once("## The brief\n\n").expect("the brief").1;
        assert!(brief.starts_with("1. Do X\n2. Test X → \"y\"\n") && brief.contains("## The original story") && brief.contains("As a user I want X."), "{brief}");

        // Planning is locked now.
        c.link.send(ClientMsg::StartAgent { project: p.clone(), card: id.clone(), role: AgentRole::Planner, cols: 100, rows: 30 });
        let DaemonMsg::Error { message } = next(&mut c, "error: locked", |m| matches!(m, DaemonMsg::Error { .. })).await else {
            unreachable!()
        };
        assert!(message.contains("locked"), "{message}");

        // Every agent works on its own board only (PLAN.md 27). A Worker turn that ends
        // without `tasktrail agent done` (a question) leaves the card on Work in Progress,
        // waiting for the user.
        let on = |board: &'static str| {
            let id = id.clone();
            move |m: &DaemonMsg| matches!(m, DaemonMsg::CardChanged { card, .. } if card.id == id && card.home_board == board)
        };
        hook(&worker.id, r#"{"hook_event_name":"Stop"}"#);
        let waiting = id.clone();
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "card waits on WiP", move |m| {
            matches!(m, DaemonMsg::CardChanged { card, .. } if card.id == waiting && card.waits.as_deref().is_some_and(|w| w.contains("without saying it is done")))
        })
        .await
        else {
            unreachable!()
        };
        assert_eq!(card.home_board, "wip", "a turn end alone moves nothing");
        // The user answers; the Worker says it is done and ends its turn: the checks run on
        // Work in Progress, then the card goes on to Review and the Worker stops with it.
        hook(&worker.id, r#"{"hook_event_name":"UserPromptSubmit","prompt":"also do Y"}"#);
        c.link.send(ClientMsg::AgentEvent { session: worker.id.clone(), action: tasktrail_proto::AgentAction::Done, stamp: None });
        let DaemonMsg::AgentAnswer { ok, text } = next(&mut c, "AgentAnswer", |m| matches!(m, DaemonMsg::AgentAnswer { .. })).await else { unreachable!() };
        assert!(ok, "{text}");
        hook(&worker.id, r#"{"hook_event_name":"Stop"}"#);
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "card in Review", on("review")).await else { unreachable!() };
        assert_eq!(card.stage, tasktrail_proto::CardStage::WorkInProgress, "Review keeps the work stage");
        let gone = worker.id.clone();
        next(&mut c, "the Worker stops off its board", move |m| {
            matches!(m, DaemonMsg::SessionChanged { info } if info.id == gone && matches!(info.status, AgentStatus::Exited { .. }))
        })
        .await;
        // While it has its worktree, the card can go back to Planning and To do.
        for board in ["planning", "todo", "review"] {
            c.link.send(ClientMsg::MoveCard { project: p.clone(), card: id.clone(), board: board.into(), index: None });
            let DaemonMsg::CardChanged { card, .. } = next(&mut c, board, on(board)).await else { unreachable!() };
            assert!(card.workspace.is_some(), "it keeps its worktree on {board}");
        }
        (p, id, worker.agent_session_id.unwrap())
    });

    // The daemon goes away with the agents running: next time they are Interrupted, and
    // starting the Worker again resumes its conversation (which the fake CLI didn't save:
    // written here as Claude Code would have, once it got its prompt).
    let transcripts = claude_home.join("projects").join("app");
    std::fs::create_dir_all(&transcripts).unwrap();
    std::fs::write(transcripts.join(format!("{worker_uuid}.jsonl")), "{}\n").unwrap();
    // Cards are written behind the daemon's loop: a hard kill right after a change can lose
    // the last ~100 ms (as in step2.rs), and the Worker's stop was only just seen.
    std::thread::sleep(Duration::from_millis(300));
    drop(daemon);
    let _daemon = start_daemon();
    rt.block_on(async {
        let mut c = connect().await;
        let view = open(&mut c, &repo).await;
        let card = view.cards.iter().find(|c| c.id == id).unwrap();
        // The Planner stopped when the card left Planning, the Worker when it left WiP.
        assert_eq!(card.agent(AgentRole::Planner).unwrap().status, AgentStatus::Done);
        assert_eq!(card.agent(AgentRole::Worker).unwrap().status, AgentStatus::Done);
        let before = calls(&log).len();
        assert_eq!(card.home_board, "review");
        c.link.send(ClientMsg::StartAgent { project: p.clone(), card: id.clone(), role: AgentRole::Worker, cols: 100, rows: 30 });
        // The user starts the Worker on a card in Review: the card goes to its board first.
        let back = id.clone();
        next(&mut c, "card back in WiP", move |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.id == back && card.home_board == "wip")).await;
        next(&mut c, "SessionStarted", |m| matches!(m, DaemonMsg::SessionStarted { .. })).await;
        // The Reviewer may have run when the daemon stopped, and then starts again too.
        let mut n = before + 1;
        let resumed = loop {
            let call = wait_calls(&log, n).await.remove(n - 1);
            if !call.contains("--model sonnet") {
                break call;
            }
            n += 1;
        };
        assert!(resumed.contains(&format!("--resume {worker_uuid}")) && !resumed.contains("The brief"), "{resumed}");
    });

    drop(rt);
    drop(_daemon);
    // The fake's `ping` may still hold files for a moment.
    for _ in 0..20 {
        if std::fs::remove_dir_all(&root).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

//! PLAN.md 45, end to end against a real daemon: the user's agents on boards without one.
//! `@` gives a card to an agent where it is; it reports, is done, and the card stays. A
//! board can have an agent that takes each card that comes there.
//!
//! Claude is a fake script (`TASKTRAIL_CLAUDE`) that waits.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use tasktrail_client::conn::{self, Connected};
use tasktrail_proto::{AgentAction, AgentRole, AgentStatus, CardMeta, ClientKind, ClientMsg, DaemonMsg, ProjectView};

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


/// Waits a moment and says whether any message in that time matched.
async fn seen_within(c: &mut Connected, ms: u64, pred: impl Fn(&DaemonMsg) -> bool) -> bool {
    tokio::time::timeout(Duration::from_millis(ms), async {
        loop {
            let m = c.inbox.recv().await.expect("connection closed");
            if pred(&m) {
                return;
            }
        }
    })
    .await
    .is_ok()
}

fn started(role: AgentRole) -> impl Fn(&DaemonMsg) -> bool {
    move |m| matches!(m, DaemonMsg::SessionStarted { info } if info.role == Some(role))
}

/// One that starts by itself is told as a change, and `not` is an earlier run.
fn runs(role: AgentRole, not: String) -> impl Fn(&DaemonMsg) -> bool {
    move |m| matches!(m, DaemonMsg::SessionChanged { info } if info.role == Some(role) && info.id != not && info.status.is_running())
}

fn exited(id: String) -> impl Fn(&DaemonMsg) -> bool {
    move |m| matches!(m, DaemonMsg::SessionChanged { info } if info.id == id && matches!(info.status, AgentStatus::Exited { .. }))
}

/// A hook call of the session's CLI, and what the hook printed.
fn hook(session: &str, payload: &str) -> String {
    let mut child = Command::new(exe("tasktrail")).arg("hook").env("TASKTRAIL_SESSION", session).env("TASKTRAIL_GUARD", "1").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(payload.as_bytes()).unwrap();
    String::from_utf8_lossy(&child.wait_with_output().unwrap().stdout).into_owned()
}

const STOP: &str = r#"{"hook_event_name":"Stop"}"#;

async fn say(c: &mut Connected, session: &str, action: AgentAction) -> (bool, String) {
    c.link.send(ClientMsg::AgentEvent { session: session.into(), action, stamp: None });
    match next(c, "AgentAnswer", |m| matches!(m, DaemonMsg::AgentAnswer { .. })).await {
        DaemonMsg::AgentAnswer { ok, text } => (ok, text),
        _ => unreachable!(),
    }
}

async fn give(c: &mut Connected, p: &str, card: &str, agent: &str, note: &str) {
    c.link.send(ClientMsg::GiveAgent { project: p.into(), card: card.into(), agent: agent.into(), note: note.into(), cols: 80, rows: 24 });
}

async fn card_when(c: &mut Connected, p: &str, id: &str, what: &str, pred: impl Fn(&CardMeta) -> bool) -> CardMeta {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        c.link.send(ClientMsg::GetCard { project: p.into(), card: id.into() });
        let DaemonMsg::CardDetail { card, .. } = next(c, "CardDetail", |m| matches!(m, DaemonMsg::CardDetail { .. })).await else { unreachable!() };
        if pred(&card) {
            return card;
        }
        assert!(Instant::now() < deadline, "{what}: {card:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// What the session was started with.
fn prompt_of(data: &Path, session: &str) -> String {
    let dir = data.join("daemon").join("sessions").join(session);
    std::fs::read_to_string(dir.join("prompt.md")).unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
}

#[test]
fn agents_work_on_boards_without_one() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-guests-{tag}"));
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
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-guests-{tag}.sock"));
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
        let dir = data.join("projects").join(&p).join("cards");
        c.link.send(ClientMsg::CreateCard { project: p.clone(), title: "A".into(), story: "Do A.".into(), request: None, id: None });
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "card A", |m| matches!(m, DaemonMsg::CardChanged { .. })).await else { unreachable!() };
        let a = card.id;

        // Given to a ready-made agent on To do, with a note, and no worktree: it starts in the
        // main checkout, the agent is in the rules now, and the card stays.
        let researcher = AgentRole::custom("Researcher");
        give(&mut c, &p, &a, "researcher", "look at csv").await;
        let DaemonMsg::SessionStarted { info } = next(&mut c, "Researcher", started(researcher)).await else { unreachable!() };
        let prompt = prompt_of(&data, &info.id);
        for text in ["You are the Researcher", "look at csv", "main checkout", "only read here", "channel", "agent done"] {
            assert!(prompt.contains(text), "{text}: {prompt}");
        }
        assert!(!prompt.contains("send-back"), "{prompt}");
        let rules = std::fs::read_to_string(tasktrail_core::rules::global_path(&data)).unwrap();
        assert!(rules.contains("Researcher") && rules.contains("after = \"none\""), "{rules}");
        let meta = card_when(&mut c, &p, &a, "it is given", |m| m.guest.is_some()).await;
        assert_eq!(meta.home_board, "todo");

        // The hook stops it changing files (the test's own repo is in the temp folder, which
        // every agent may write to).
        let write = serde_json::json!({ "hook_event_name": "PreToolUse", "tool_name": "Write", "tool_input": { "file_path": Path::new(env!("CARGO_MANIFEST_DIR")).join("x.txt"), "content": "x" }, "cwd": repo });
        let said = hook(&info.id, &write.to_string());
        assert!(said.contains("deny"), "{said}");

        // One agent at a time.
        c.link.send(ClientMsg::GiveAgent { project: p.clone(), card: a.clone(), agent: "Helper".into(), note: String::new(), cols: 80, rows: 24 });
        let DaemonMsg::Error { message } = next(&mut c, "error: busy", |m| matches!(m, DaemonMsg::Error { .. })).await else { unreachable!() };
        assert!(message.contains("the Researcher is on"), "{message}");

        // It can't send the card back; its report goes to the card, and done ends it.
        let (ok, text) = say(&mut c, &info.id, AgentAction::SendBack { to: "planning".into(), findings: None }).await;
        assert!(!ok && text.contains("nothing to send back"), "{text}");
        let (ok, text) = say(&mut c, &info.id, AgentAction::Send { text: "Use the csv crate.".into(), add: false }).await;
        assert!(ok && text.contains("report"), "{text}");
        let (ok, text) = say(&mut c, &info.id, AgentAction::Done).await;
        assert!(ok && text.contains("it stays on To do"), "{text}");
        hook(&info.id, STOP);
        next(&mut c, "the Researcher ends", exited(info.id.clone())).await;
        let meta = card_when(&mut c, &p, &a, "done", |m| m.guest.as_ref().is_some_and(|g| g.done && g.report)).await;
        assert_eq!((meta.home_board.as_str(), meta.waits.clone(), meta.worked_secs), ("todo", None, 0));
        c.link.send(ClientMsg::GetCard { project: p.clone(), card: a.clone() });
        let DaemonMsg::CardDetail { reports, .. } = next(&mut c, "CardDetail", |m| matches!(m, DaemonMsg::CardDetail { .. })).await else { unreachable!() };
        assert_eq!(reports.iter().map(|r| (r.from.as_str(), r.text.as_str())).collect::<Vec<_>>(), [("Researcher", "Use the csv crate.")]);
        let timeline = std::fs::read_to_string(dir.join(&a).join("timeline.jsonl")).unwrap();
        assert!(timeline.contains("given to the Researcher: look at csv") && timeline.contains("the card stays on To do"), "{timeline}");

        // A board with an agent of its own takes none.
        c.link.send(ClientMsg::SetBoardAgent { project: p.clone(), board: "wip".into(), agent: Some("Helper".into()), on_arrival: true });
        let DaemonMsg::Error { message } = next(&mut c, "error: own agent", |m| matches!(m, DaemonMsg::Error { .. })).await else { unreachable!() };
        assert!(message.contains("agent of its own"), "{message}");

        // To do gets the Helper: a card made there starts it; one already there doesn't.
        let helper = AgentRole::custom("Helper");
        c.link.send(ClientMsg::SetBoardAgent { project: p.clone(), board: "todo".into(), agent: Some("Helper".into()), on_arrival: true });
        next(&mut c, "saved", |m| matches!(m, DaemonMsg::ProjectChanged { project } if project.settings.board_agents.contains_key("todo"))).await;
        c.link.send(ClientMsg::CreateCard { project: p.clone(), title: "B".into(), story: "Do B.".into(), request: None, id: None });
        let DaemonMsg::SessionChanged { info: on_b } = next(&mut c, "Helper", runs(helper, String::new())).await else { unreachable!() };
        let b = on_b.card.clone().unwrap();
        assert_ne!(b, a);

        // Moved away, it stops; the card's guest goes with it. Moved back: it comes again.
        c.link.send(ClientMsg::MoveCard { project: p.clone(), card: b.clone(), board: "ready".into(), index: None });
        next(&mut c, "the Helper stops", exited(on_b.id.clone())).await;
        card_when(&mut c, &p, &b, "no guest on Ready", |m| m.guest.is_none()).await;
        c.link.send(ClientMsg::MoveCard { project: p.clone(), card: b.clone(), board: "todo".into(), index: None });
        let DaemonMsg::SessionChanged { info: again } = next(&mut c, "Helper again", runs(helper, on_b.id.clone())).await else { unreachable!() };

        // Reordering isn't arriving.
        c.link.send(ClientMsg::MoveCard { project: p.clone(), card: a.clone(), board: "todo".into(), index: Some(0) });
        assert!(!seen_within(&mut c, 1500, runs(helper, again.id.clone())).await, "reordering started the board's agent");

        // The agent removed from the rules: the board goes without.
        c.link.send(ClientMsg::MoveCard { project: p.clone(), card: b.clone(), board: "ready".into(), index: None });
        next(&mut c, "it stops again", exited(again.id.clone())).await;
        c.link.send(ClientMsg::GetRules { project: None });
        let DaemonMsg::Rules(view) = next(&mut c, "Rules", |m| matches!(m, DaemonMsg::Rules(_))).await else { unreachable!() };
        let mut global = view.global;
        global.agents.retain(|a| a.name != "Helper");
        c.link.send(ClientMsg::SetRules { project: None, rules: Box::new(global) });
        next(&mut c, "the board's agent goes", |m| matches!(m, DaemonMsg::ProjectChanged { project } if project.settings.board_agents.is_empty())).await;
    });

    // The command line does the same.
    let run = |args: &[&str]| {
        let out = Command::new(exe("tasktrail")).current_dir(&repo).args(args).output().unwrap();
        (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
    };
    let (ok, text) = run(&["board", "agent", "to do", "researcher", "--start", "hand"]);
    assert!(ok && text.contains("Researcher works on To do"), "{text}");
    let (ok, text) = run(&["board", "list"]);
    assert!(ok && text.contains("Researcher (by hand)"), "{text}");
    let (ok, text) = run(&["board", "agent", "to do", "none"]);
    assert!(ok && text.contains("no agent"), "{text}");
    let (ok, text) = run(&["task", "agent", "1", "researcher", "--note", "and json"]);
    assert!(ok && text.contains("started"), "{text}");
    let (ok, text) = run(&["task", "agent", "1", "Nobody"]);
    assert!(!ok && text.contains("Researcher is on"), "{text}");

    drop(rt);
    drop(daemon);
    for _ in 0..20 {
        if std::fs::remove_dir_all(&root).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

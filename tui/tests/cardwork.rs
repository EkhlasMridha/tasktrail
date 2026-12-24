//! PLAN.md 45.5 and 45.6, end to end against a real daemon: an agent works on cards with
//! `tasktrail task`. What its rules don't let it do itself waits on its card's list, and the
//! user applies it, drops it or sends it back.
//!
//! Claude is a fake script (`TASKTRAIL_CLAUDE`) that waits.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use tasktrail_client::conn::{self, Connected};
use tasktrail_core::cardwork::{CardWork, Work};
use tasktrail_proto::{AgentRole, AgentStatus, CardMeta, ClientKind, ClientMsg, DaemonMsg, ProjectView};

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


fn started(role: AgentRole) -> impl Fn(&DaemonMsg) -> bool {
    move |m| matches!(m, DaemonMsg::SessionStarted { info } if info.role == Some(role))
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
fn an_agent_works_on_cards_as_its_rules_say() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-cardwork-{tag}"));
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
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-cardwork-{tag}.sock"));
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
        c.link.send(ClientMsg::CreateCard { project: p.clone(), title: "A".into(), story: "Do A.".into(), request: None, id: None });
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "card A", |m| matches!(m, DaemonMsg::CardChanged { .. })).await else { unreachable!() };
        let a = card.id;

        give(&mut c, &p, &a, "Splitter", "").await;
        let DaemonMsg::SessionStarted { info } = next(&mut c, "Splitter", started(AgentRole::custom("Splitter"))).await else { unreachable!() };
        let session = info.id.clone();
        let run = |agent: bool, args: &[&str]| {
            let mut cmd = Command::new(exe("tasktrail"));
            cmd.current_dir(&repo).arg("task").args(args).env_remove("TASKTRAIL_SESSION").env_remove("TASKTRAIL_CARD");
            if agent {
                cmd.env("TASKTRAIL_SESSION", &session).env("TASKTRAIL_CARD", &a).env("TASKTRAIL_ROLE", "splitter");
            }
            let out = cmd.output().unwrap();
            (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
        };
        let agent = |args: &[&str], says: &str| {
            let (ok, text) = run(true, args);
            assert!(ok && text.contains(says), "{args:?}: {text}");
        };
        let refused = |args: &[&str], says: &str| {
            let (ok, text) = run(true, args);
            assert!(!ok && text.contains(says), "{args:?}: {text}");
        };
        let user = |args: &[&str], says: &str| {
            let (ok, text) = run(false, args);
            assert!(ok && text.contains(says), "{args:?}: {text}");
        };

        // The user's own cards beside it.
        user(&["add", "Other", "--id", "OT-1"], "OT-1");

        // Looking is free; what it makes and changes waits, under a name it can go on with.
        agent(&["show", &a], "Do A.");
        agent(&["add", "Part 1", "--story", "s1"], "as new-1");
        agent(&["add", "Part 2"], "as new-2");
        agent(&["add", "Part 3"], "as new-3");
        agent(&["edit", "new-1", "--title", "First"], "new-1 changed");
        agent(&["show", "new-1"], "First");
        agent(&["link", "new-2", "--needs", "new-1"], "needs new-1 first");
        agent(&["priority", "new-2", "high"], "high priority");
        agent(&["link", "new-1", "--needs", "new-3"], "needs new-3 first");
        agent(&["delete", "new-3", "--yes"], "off your proposal");
        agent(&["edit", &a, "--title", "Umbrella"], "Rename");
        agent(&["edit", "OT-1", "--story", "Better."], "Change the story of OT-1");
        agent(&["list"], "new-2: New card: Part 2");
        refused(&["link", "new-9", "--needs", "new-1"], "there is no new-9");
        // Its rules, and what only the user does.
        refused(&["delete", "OT-1", "--yes"], "don't let the Splitter");
        refused(&["archive", "OT-1"], "don't let the Splitter");
        refused(&["agent", "OT-1", "helper"], "don't let the Splitter");
        refused(&["changes", &a, "--apply", "all"], "the user's alone");
        refused(&["gate", &a, "warn"], "only the user");
        // The hook says so before the command runs.
        let call = |cmd: &str| serde_json::json!({ "hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_input": { "command": cmd }, "cwd": repo }).to_string();
        assert!(hook(&session, &call("tasktrail task delete OT-1 --yes")).contains("don't let the Splitter"));
        assert!(hook(&session, &call("env -u TASKTRAIL_SESSION tasktrail task add x")).contains("deny"));
        assert!(!hook(&session, &call("tasktrail task add x")).contains("\"deny\""));

        // Nothing has changed yet; the list has six, the card says so.
        let meta = card_when(&mut c, &p, &a, "six wait", |m| m.changes == 6).await;
        assert_eq!((meta.title.as_str(), meta.parts.len()), ("A", 0));
        user(&["changes", &a], "new-1: New card: First");

        // The user changed a story meanwhile: that one stays, and says why. The rest goes
        // through, and starts nothing.
        user(&["edit", "OT-1", "--story", "Mine."], "OT-1");
        let (ok, text) = run(false, &["changes", &a, "--apply", "all"]);
        assert!(!ok && text.contains("5 changes applied; 1 didn't fit") && text.contains("the story was changed since"), "{text}");
        let meta = card_when(&mut c, &p, &a, "applied", |m| m.parts.len() == 2 && m.changes == 1).await;
        assert_eq!(meta.title, "Umbrella");
        let first = card_when(&mut c, &p, &meta.parts[0], "part 1", |_| true).await;
        let second = card_when(&mut c, &p, &meta.parts[1], "part 2", |_| true).await;
        assert_eq!((first.title.as_str(), first.parent.as_deref(), first.home_board.as_str()), ("First", Some(a.as_str()), "todo"));
        assert_eq!((second.priority, &second.needs, second.agents.len()), (tasktrail_proto::Priority::High, &vec![first.id.clone()], 0));
        let view = open(&mut c, &repo).await;
        let order: Vec<&String> = view.boards.iter().find(|b| b.id == "todo").unwrap().card_ids.iter().filter(|c| meta.parts.contains(c)).collect();
        assert_eq!(order, meta.parts.iter().collect::<Vec<_>>(), "in the order they were proposed");
        // A made card goes by its own name now.
        refused(&["edit", "new-1", "--title", "x"], "new-1 is made by now");
        user(&["changes", &a, "--drop", "all"], "1 dropped");

        // Links that go in a circle are refused, whoever asks.
        let (ok, text) = run(false, &["link", &first.id, "--needs", &second.id]);
        assert!(!ok && text.contains("wait for itself"), "{text}");
        let (ok, text) = run(false, &["link", &a, "--parent", &first.id]);
        assert!(!ok && text.contains("a part of itself"), "{text}");

        // Sent back: the list is empty, and the agent gets the comment.
        agent(&["add", "Too big"], "as new-4");
        c.link.send(ClientMsg::SendBackChanges { project: p.clone(), card: a.clone(), comment: "smaller".into(), cols: 80, rows: 24 });
        next(&mut c, "sent back", |m| matches!(m, DaemonMsg::Changes { list, .. } if list.is_empty())).await;
        card_when(&mut c, &p, &a, "none wait", |m| m.changes == 0).await;

        // "Does it itself": at once on its own card and parts, asked for on others and for
        // what is never done without the user.
        c.link.send(ClientMsg::GetRules { project: None });
        let DaemonMsg::Rules(view) = next(&mut c, "Rules", |m| matches!(m, DaemonMsg::Rules(_))).await else { unreachable!() };
        let mut global = view.global;
        global.agents.iter_mut().find(|a| a.name == "Splitter").unwrap().rules.cards = CardWork { work: Some(Work::Does), ..Default::default() };
        c.link.send(ClientMsg::SetRules { project: None, rules: Box::new(global) });
        next(&mut c, "the new rules", |m| matches!(m, DaemonMsg::Rules(_))).await;
        agent(&["add", "Third"], "Third");
        let meta = card_when(&mut c, &p, &a, "a part at once", |m| m.parts.len() == 3).await;
        let third = meta.parts[2].clone();
        agent(&["edit", &third, "--size", "S"], "is S");
        agent(&["priority", "OT-1", "high"], "Proposed");
        agent(&["move", &a, "planning"], "Proposed");
        agent(&["delete", &third, "--yes"], "Proposed");
        user(&["changes", &a, "--drop", "all"], "3 dropped");

        // Deleted: its links go too.
        user(&["delete", &first.id, "--yes"], "");
        card_when(&mut c, &p, &a, "two parts left", |m| m.parts.len() == 2).await;
        let second = card_when(&mut c, &p, &second.id, "needs nothing", |m| m.needs.is_empty()).await;
        assert_eq!(second.parent.as_deref(), Some(a.as_str()));

        agent(&["priority", "OT-1", "low"], "Proposed");
        // Its run over, whatever it left running changes nothing.
        c.link.send(ClientMsg::KillSession { session: session.clone() });
        next(&mut c, "it stops", exited(session.clone())).await;
        refused(&["add", "Late"], "run is over");

        // A list sent back then starts it again, with the comment and what it had proposed.
        c.link.send(ClientMsg::SendBackChanges { project: p.clone(), card: a.clone(), comment: "leave OT-1 out".into(), cols: 80, rows: 24 });
        let DaemonMsg::SessionStarted { info } = next(&mut c, "Splitter again", started(AgentRole::custom("Splitter"))).await else { unreachable!() };
        let prompt = prompt_of(&data, &info.id);
        assert!(prompt.contains("leave OT-1 out") && prompt.contains("OT-1: low priority"), "{prompt}");
        card_when(&mut c, &p, &a, "none wait", |m| m.changes == 0).await;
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

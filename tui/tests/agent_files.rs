//! Agents end to end against a real daemon: the user's own instruction files
//! (`agents\<agent>.md`) as their job, the Worker carrying on the Planner's
//! conversation on its own model, `tasktrail agent state`, and a running agent started
//! again when the daemon comes back after dying.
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


fn timeline(card_dir: &Path) -> String {
    std::fs::read_to_string(card_dir.join("timeline.jsonl")).unwrap_or_default()
}

#[test]
fn own_instructions_progress_and_a_restart() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-agentfiles-{tag}"));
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
    std::fs::write(&fake, "@echo off\r\nif \"%1\"==\"--version\" goto version\r\nif \"%1\"==\"--help\" exit /b 0\r\necho %*>>\"%TASKTRAIL_FAKE_LOG%\"\r\nping -n 90 127.0.0.1 >nul\r\nexit /b 0\r\n:version\r\necho 2.1.353 (Claude Code)\r\n").unwrap();
    let data = root.join("data");
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-agentfiles-{tag}.sock"));
    std::env::set_var("TASKTRAIL_DATA", &data);
    std::env::set_var("TASKTRAIL_PORT_REGISTRY", root.join("port-blocks.txt"));
    std::env::set_var("TASKTRAIL_VIVASYNC_CONFIG", root.join("vivasync.json"));
    std::env::set_var("TASKTRAIL_CLAUDE", &fake);
    std::env::set_var("TASKTRAIL_FAKE_LOG", &log);
    std::env::set_var("TASKTRAIL_NO_TOAST", "1");
    std::env::set_var("TASKTRAIL_NO_OPEN", "1");
    std::env::set_var("TASKTRAIL_IDLE_EXIT", "30");
    let claude_home = root.join("claude-home");
    std::env::set_var("CLAUDE_CONFIG_DIR", &claude_home);

    let daemon = start_daemon();
    // The daemon makes the agents' folder, with a README; the user writes two files.
    let agents = data.join("agents");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !agents.join("README.md").exists() {
        assert!(Instant::now() < deadline, "no agents folder");
        std::thread::sleep(Duration::from_millis(50));
    }
    std::fs::write(agents.join("planner.md"), "1. Read every file under src.\n2. Write the plan for {code} into {plan} as a checklist.\n").unwrap();
    std::fs::write(agents.join("worker.md"), "Follow {brief} step by step, on {branch}.\n").unwrap();
    std::fs::write(agents.join("reviewer.md"), "   \n").unwrap();
    let out = Command::new(exe("tasktrail")).arg("agents").output().unwrap();
    let listed = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(listed.contains("planner.md    yours") && listed.contains("reviewer.md   TaskTrail's own"), "{listed}");

    let out = Command::new(exe("tasktrail")).current_dir(&repo).arg("init").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let (planner_uuid, card_dir) = rt.block_on(async {
        let mut c = connect().await;
        let p = open(&mut c, &repo).await.meta.id;
        c.link.send(ClientMsg::CreateCard { project: p.clone(), title: "Plan me".into(), story: "As a user I want X.".into(), request: None, id: None });
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "CardChanged", |m| matches!(m, DaemonMsg::CardChanged { .. })).await else { unreachable!() };
        let id = card.id;
        let card_dir = data.join("projects").join(&p).join("cards").join(&id);

        // The Planner: the user's steps are its job, TaskTrail's mechanics stay.
        c.link.send(ClientMsg::StartAgent { project: p.clone(), card: id.clone(), role: AgentRole::Planner, cols: 100, rows: 30 });
        let DaemonMsg::SessionStarted { info } = next(&mut c, "SessionStarted", |m| matches!(m, DaemonMsg::SessionStarted { .. })).await else { unreachable!() };
        let planner_uuid = info.agent_session_id.clone().unwrap();
        wait_calls(&log, 1).await;
        let prompt = std::fs::read_to_string(data.join("daemon").join("sessions").join(&info.id).join("prompt.md")).unwrap();
        assert!(prompt.contains("1. Read every file under src.") && prompt.contains("into the card's channel (`") && prompt.contains("agent send`) as a checklist"), "{prompt}");
        assert!(!prompt.contains("{code}") && !prompt.contains("Rewrite it into a clear plan"), "the built-in job gives way: {prompt}");
        assert!(prompt.contains("agent state"), "agents are told to record their progress: {prompt}");
        std::fs::write(card_dir.join("plan.md"), "1. Do X\n").unwrap();
        hook(&info.id, r#"{"hook_event_name":"Stop"}"#);
        next(&mut c, "PlanChanged", |m| matches!(m, DaemonMsg::PlanChanged { .. })).await;
        // Claude Code saved the Planner's conversation.
        let transcripts = claude_home.join("projects").join("app");
        std::fs::create_dir_all(&transcripts).unwrap();
        std::fs::write(transcripts.join(format!("{planner_uuid}.jsonl")), "{}\n").unwrap();

        // The Worker, on another model, carries on the Planner's conversation with its own prompt.
        c.link.send(ClientMsg::SetCardModel { project: p.clone(), card: id.clone(), role: AgentRole::Worker, model: Some("haiku".into()) });
        let choice = WorkChoice::New { source: "main".into(), branch: "feature/plan-me".into(), prefix: "feature".into() };
        c.link.send(ClientMsg::StartWork { project: p.clone(), card: id.clone(), choice });
        next(&mut c, "WorkDone", |m| matches!(m, DaemonMsg::WorkDone { .. })).await;
        c.link.send(ClientMsg::StartAgent { project: p.clone(), card: id.clone(), role: AgentRole::Worker, cols: 100, rows: 30 });
        let DaemonMsg::SessionStarted { info: worker } =
            next(&mut c, "Worker", |m| matches!(m, DaemonMsg::SessionStarted { info } if info.role == Some(AgentRole::Worker))).await
        else {
            unreachable!()
        };
        assert_eq!(worker.agent_session_id.as_deref(), Some(planner_uuid.as_str()));
        let second = wait_calls(&log, 2).await.remove(1);
        assert!(second.contains(&format!("--resume {planner_uuid}")) && second.contains("--model haiku") && second.contains("prompt.md"), "{second}");
        let prompt = std::fs::read_to_string(data.join("daemon").join("sessions").join(&worker.id).join("prompt.md")).unwrap();
        // The user's file is who the agent is: the role is named in TaskTrail's task part.
        assert!(prompt.contains("this card's Worker") && !prompt.contains("You are the Worker") && prompt.contains("step by step, on feature/plan-me."), "{prompt}");
        assert!(prompt.starts_with("Your work as this card's Planner is over."), "{prompt}");
        assert!(timeline(&card_dir).contains("carries on the Planner's conversation"), "{}", timeline(&card_dir));

        // It records where it is.
        c.link.send(ClientMsg::AgentEvent { session: worker.id.clone(), action: tasktrail_proto::AgentAction::State { text: "step 1 done; on step 2".into() }, stamp: None });
        let DaemonMsg::AgentAnswer { ok, text } = next(&mut c, "AgentAnswer", |m| matches!(m, DaemonMsg::AgentAnswer { .. })).await else { unreachable!() };
        assert!(ok, "{text}");
        assert_eq!(std::fs::read_to_string(card_dir.join("worker.state.md")).unwrap(), "step 1 done; on step 2\n");
        // Working when the daemon goes.
        hook(&worker.id, r#"{"hook_event_name":"UserPromptSubmit","prompt":"go"}"#);
        next(&mut c, "Worker working", |m| {
            matches!(m, DaemonMsg::CardChanged { card, .. } if card.agent(AgentRole::Worker).is_some_and(|a| a.status == AgentStatus::Working))
        })
        .await;
        (planner_uuid, card_dir)
    });

    // The daemon dies mid-work; started again, it starts the Worker again in its own
    // conversation, with no window open and without the project being opened.
    let before = calls(&log).len();
    // What is written behind the daemon's loop is on disk before the kill (as in step2.rs).
    std::thread::sleep(Duration::from_millis(300));
    drop(daemon);
    // While it is gone: the user changes the Worker's instructions, and the card has a
    // step the Worker wasn't given yet.
    std::fs::write(agents.join("worker.md"), "Follow {brief} and keep a log.\n").unwrap();
    let card_file = card_dir.join("card.json");
    let card = || serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(&card_file).unwrap()).unwrap();
    let told = |c: &serde_json::Value| c["sessions"].as_array().unwrap().iter().rev().find(|s| s["role"] == "worker").unwrap()["instructions"].clone();
    let mut kept = card();
    let old = told(&kept);
    assert!(old.is_string(), "{kept}");
    kept["next_steps"] = serde_json::json!({ "worker": "Fix the header row." });
    std::fs::write(&card_file, kept.to_string()).unwrap();
    let _daemon = start_daemon();
    let again = rt.block_on(wait_calls(&log, before + 1)).remove(before);
    assert!(again.contains(&format!("--resume {planner_uuid}")) && again.contains("--model haiku") && again.contains("prompt.md"), "{again}");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !timeline(&card_dir).contains("started again in its own conversation") {
        assert!(Instant::now() < deadline, "{}", timeline(&card_dir));
        std::thread::sleep(Duration::from_millis(100));
    }

    // Both are what the resumed conversation starts with, and the step stays on the card
    // until the Worker's turn starts.
    let session = card()["sessions"].as_array().unwrap().len();
    assert!(session >= 3, "{}", card());
    let given = std::fs::read_dir(data.join("daemon").join("sessions"))
        .unwrap()
        .flatten()
        .find(|e| std::fs::read_to_string(e.path().join("prompt.md")).is_ok_and(|t| t.contains("Fix the header row.")))
        .expect("no session was given the step");
    let prompt = std::fs::read_to_string(given.path().join("prompt.md")).unwrap();
    assert!(prompt.contains("worker.instructions.md first") && !prompt.contains("this card's Worker"), "{prompt}");
    assert_eq!(card()["next_steps"]["worker"], "Fix the header row.");
    hook(&given.file_name().to_string_lossy(), r#"{"hook_event_name":"UserPromptSubmit","prompt":"go"}"#);
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let c = card();
        if c["next_steps"].as_object().is_none_or(|n| n.is_empty()) && told(&c).is_string() && told(&c) != old {
            break;
        }
        assert!(Instant::now() < deadline, "not told: {c}");
        std::thread::sleep(Duration::from_millis(100));
    }
    let new = std::fs::read_to_string(card_dir.join("worker.instructions.md")).unwrap();
    assert!(new.contains("keep a log.") && !new.contains("This card's instruction"), "{new}");

    drop(rt);
    drop(_daemon);
    for _ in 0..20 {
        if std::fs::remove_dir_all(&root).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

//! A column given to another agent (PLAN-47), end to end against a real daemon: one agent
//! plans and then does the work in the same conversation, told its new job when it moves,
//! and the column's own restrictions hold.
//!
//! Claude is a fake script (`TASKTRAIL_CLAUDE`) that logs its arguments and waits.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use tasktrail_client::conn::{self, Connected};
use tasktrail_proto::{AgentRole, BoardSetup, ClientKind, ClientMsg, DaemonMsg};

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

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

/// What `tasktrail hook` gets from Claude Code, for one session; what it answers.
fn hook(session: &str, json: &str) -> String {
    let mut child = Command::new(exe("tasktrail")).arg("hook").env("TASKTRAIL_SESSION", session).env("TASKTRAIL_GUARD", "1").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(json.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

async fn wait_calls(log: &Path, n: usize) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let c: Vec<String> = std::fs::read_to_string(log).unwrap_or_default().lines().map(String::from).collect();
        if c.len() >= n {
            return c;
        }
        assert!(Instant::now() < deadline, "fake claude ran {} times, expected {n}", c.len());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[test]
fn one_agent_plans_and_works_in_one_conversation() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-column-agent-{tag}"));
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
    std::fs::write(&fake, "@echo off\r\nif \"%1\"==\"--version\" goto version\r\nif \"%1\"==\"--help\" exit /b 0\r\necho %*>>\"%TASKTRAIL_FAKE_LOG%\"\r\nping -n 90 127.0.0.1 >nul\r\nexit /b 0\r\n:version\r\necho 2.1.353 (Claude Code)\r\n").unwrap();
    let data = root.join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("rules.toml"), "[[agent]]\nname = \"Builder\"\nafter = \"none\"\njob = \"Build with care.\"\n").unwrap();
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-column-agent-{tag}.sock"));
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

    let daemon = Daemon { child: Command::new(exe("tasktraild")).spawn().unwrap() };
    std::thread::sleep(Duration::from_millis(300));
    let out = Command::new(exe("tasktrail")).current_dir(&repo).arg("init").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let mut c = connect().await;
        c.link.send(ClientMsg::OpenProject { path: repo.display().to_string() });
        let DaemonMsg::ProjectOpened { project: view } = next(&mut c, "ProjectOpened", |m| matches!(m, DaemonMsg::ProjectOpened { .. })).await else { unreachable!() };
        let p = view.meta.id.clone();
        let builder = AgentRole::custom("Builder");
        for (board, name) in [("planning", "Planning"), ("wip", "Work in Progress")] {
            let setup = BoardSetup { agent: Some("Builder".into()), ..Default::default() };
            c.link.send(ClientMsg::SetBoard { project: p.clone(), board: board.into(), name: name.into(), setup });
            next(&mut c, "agent set", |m| matches!(m, DaemonMsg::BoardsChanged { boards, .. } if boards.iter().any(|b| b.id == board && b.agent() == Some(builder)))).await;
        }
        c.link.send(ClientMsg::CreateCard { project: p.clone(), title: "Build me".into(), story: "As a user I want X.".into(), request: None, id: None });
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "CardChanged", |m| matches!(m, DaemonMsg::CardChanged { .. })).await else { unreachable!() };
        let id = card.id.clone();

        // "The Planner" of that column is the Builder, with the Planner's job.
        c.link.send(ClientMsg::StartAgent { project: p.clone(), card: id.clone(), role: AgentRole::Planner, cols: 100, rows: 30 });
        let DaemonMsg::SessionStarted { info } = next(&mut c, "planning", |m| matches!(m, DaemonMsg::SessionStarted { .. })).await else { unreachable!() };
        assert_eq!(info.role, Some(builder));
        let talk = info.agent_session_id.clone().unwrap();
        wait_calls(&log, 1).await;
        let transcripts = claude_home.join("projects").join("app");
        std::fs::create_dir_all(&transcripts).unwrap();
        std::fs::write(transcripts.join(format!("{talk}.jsonl")), "{}\n").unwrap();
        std::fs::write(data.join("projects").join(&p).join("cards").join(&id).join("plan.md"), "1. Do X\n").unwrap();
        hook(&info.id, r#"{"hook_event_name":"Stop"}"#);

        // The work starts: the same agent goes on in the same conversation, told its new job.
        // Through the command line, which names the job's agent, not "the Worker".
        let out = Command::new(exe("tasktrail")).current_dir(&repo).args(["task", "approve", &id]).output().unwrap();
        let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success() && said.contains("Builder"), "{said}");
        let second = wait_calls(&log, 2).await.remove(1);
        assert!(second.contains(&format!("--resume {talk}")) && second.contains("prompt.md"), "{second}");
        let deadline = Instant::now() + Duration::from_secs(20);
        let prompt = loop {
            let found = std::fs::read_dir(data.join("daemon").join("sessions"))
                .unwrap()
                .flatten()
                .filter_map(|e| std::fs::read_to_string(e.path().join("prompt.md")).ok().map(|t| (e.file_name().to_string_lossy().to_string(), t)))
                .find(|(_, t)| t.starts_with("This task moved to another column"));
            if let Some(found) = found {
                break found;
            }
            assert!(Instant::now() < deadline, "never told its new job");
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        assert!(prompt.1.contains("feature/tt-1"), "{}", prompt.1);

        // The column's own restriction holds, whatever the agent may do.
        let mut rules = tasktrail_core::rules::RoleRules::default();
        rules.permissions.web = Some(false);
        let setup = BoardSetup { agent: Some("Builder".into()), rules: Some(Box::new(rules)), ..Default::default() };
        c.link.send(ClientMsg::SetBoard { project: p.clone(), board: "wip".into(), name: "Work in Progress".into(), setup });
        next(&mut c, "restricted", |m| matches!(m, DaemonMsg::BoardsChanged { boards, .. } if boards.iter().any(|b| b.id == "wip" && b.setup.rules.is_some()))).await;
        let said = hook(&prompt.0, r#"{"hook_event_name":"PreToolUse","tool_name":"WebFetch","tool_input":{"url":"https://example.com"}}"#);
        assert!(said.contains("Work in Progress column"), "{said}");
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

//! The Reviewer's browser and what each agent starts with, end to end: two Reviewers of an
//! app take turns, one that wants it back waits for its turn, only the task's own app and
//! the test hosts open, and the chosen browser, MCP servers and effort reach Claude Code.
//!
//! The CLI is a fake script (`TASKTRAIL_CLAUDE`) that waits.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use tasktrail_client::conn::{self, Connected};
use tasktrail_core::model::CardMeta;
use tasktrail_core::capabilities::{TestBrowser, Toggle};
use tasktrail_core::review::TestResult;
use tasktrail_proto::{Provider, AgentAction, AgentRole, ClientKind, ClientMsg, DaemonMsg, GlobalSettings, WorkChoice};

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

/// What `tasktrail hook` gets from the CLI, for one session.
fn hook(session: &str, json: &str) {
    let mut child = Command::new(exe("tasktrail")).arg("hook").env("TASKTRAIL_SESSION", session).stdin(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(json.as_bytes()).unwrap();
    assert!(child.wait().unwrap().success());
}

/// A fake CLI: its arguments go to `args-<pid>.txt`, what is typed in to `in-<pid>.txt`.
fn fake(root: &Path, name: &str) -> PathBuf {
    if cfg!(windows) {
        let path = root.join(format!("{name}.cmd"));
        std::fs::write(&path, "@echo off\r\nif \"%~1\"==\"--version\" (echo 2.1.355 & exit /b 0)\r\nif \"%~1\"==\"--help\" (echo --chrome --no-chrome --effort --strict-mcp-config --mcp-config --disable-slash-commands & exit /b 0)\r\necho %* > \"%FAKE_OUT%\\args-%RANDOM%%RANDOM%.txt\"\r\nping -n 90 127.0.0.1 >nul\r\n").unwrap();
        path
    } else {
        let path = root.join(format!("{name}.sh"));
        std::fs::write(&path, "#!/bin/sh\n[ \"$1\" = --version ] && echo 2.1.355 && exit 0\n[ \"$1\" = --help ] && echo --chrome --no-chrome --effort --strict-mcp-config --mcp-config --disable-slash-commands && exit 0\nprintf '%s\\n' \"$@\" > \"$FAKE_OUT/args-$$.txt\"\ncat > \"$FAKE_OUT/in-$$.txt\"\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        path
    }
}

/// The card, once `pred` holds for it.
async fn card_when(c: &mut Connected, project: &str, card: &str, what: &str, pred: impl Fn(&CardMeta) -> bool) -> CardMeta {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        c.link.send(ClientMsg::GetCard { project: project.into(), card: card.into() });
        let DaemonMsg::CardDetail { card: meta, .. } = next(c, "CardDetail", |m| matches!(m, DaemonMsg::CardDetail { .. })).await else { unreachable!() };
        if pred(&meta) {
            return meta;
        }
        assert!(Instant::now() < deadline, "{what}: {:?}", meta);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn daemon() -> Daemon {
    Daemon { child: Command::new(exe("tasktraild")).spawn().unwrap() }
}

/// The card's running session of a role.
async fn session_of(c: &mut Connected, card: &str, role: AgentRole) -> String {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        if let Some(id) = running(c, card, role).await {
            return id;
        }
        assert!(Instant::now() < deadline, "no {role:?} runs on {card}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn running(c: &mut Connected, card: &str, role: AgentRole) -> Option<String> {
    c.link.send(ClientMsg::ListSessions);
    let DaemonMsg::Sessions { list } = next(c, "Sessions", |m| matches!(m, DaemonMsg::Sessions { .. })).await else { unreachable!() };
    list.iter().find(|s| s.role == Some(role) && s.card.as_deref() == Some(card) && s.status.is_running()).map(|s| s.id.clone())
}

/// `tasktrail agent …` in a session, and the answer.
async fn say(c: &mut Connected, session: &str, action: AgentAction) -> (bool, String) {
    c.link.send(ClientMsg::AgentEvent { session: session.into(), action, stamp: None });
    match next(c, "AgentAnswer", |m| matches!(m, DaemonMsg::AgentAnswer { .. })).await {
        DaemonMsg::AgentAnswer { ok, text } => (ok, text),
        _ => unreachable!(),
    }
}

fn tested(result: TestResult, why: &str) -> AgentAction {
    AgentAction::Tested { result, why: why.into() }
}

const STOP: &str = r#"{"hook_event_name":"Stop"}"#;

/// The Worker of a new card says it is done, and the card comes to Review.
async fn to_review(c: &mut Connected, p: &str, title: &str) -> String {
    c.link.send(ClientMsg::CreateCard { project: p.into(), title: title.into(), story: "As CSV.".into(), request: None, id: None });
    let DaemonMsg::CardChanged { card, .. } = next(c, "CardChanged", |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.title == title)).await else { unreachable!() };
    let id = card.id;
    c.link.send(ClientMsg::StartWork { project: p.into(), card: id.clone(), choice: WorkChoice::New { source: "main".into(), branch: format!("feature/live@{}", id.to_lowercase()), prefix: "feature".into() } });
    next(c, "WorkDone", |m| matches!(m, DaemonMsg::WorkDone { .. })).await;
    c.link.send(ClientMsg::StartAgent { project: p.into(), card: id.clone(), role: AgentRole::Worker, cols: 100, rows: 30 });
    let worker = session_of(c, &id, AgentRole::Worker).await;
    let (ok, text) = say(c, &worker, AgentAction::Done).await;
    assert!(ok, "{text}");
    hook(&worker, STOP);
    card_when(c, p, &id, "it comes to Review", |m| m.home_board == "review").await;
    id
}

/// What the rule check answers to a browser call: the reason it was refused, or nothing.
fn opens(session: &str, url: &str) -> String {
    let mut child = Command::new(exe("tasktrail")).arg("hook").env("TASKTRAIL_SESSION", session).env("TASKTRAIL_GUARD", "1").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let call = serde_json::json!({"hook_event_name": "PreToolUse", "tool_name": "mcp__claude-in-chrome__navigate", "tool_input": {"url": url}});
    child.stdin.take().unwrap().write_all(call.to_string().as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    String::from_utf8_lossy(&out.stdout).to_string()
}

/// The arguments of the CLI that got this session id.
fn args_of(out: &Path, id: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        for f in std::fs::read_dir(out).unwrap().flatten() {
            let text = std::fs::read_to_string(f.path()).unwrap_or_default();
            if text.contains(id) {
                return text;
            }
        }
        assert!(Instant::now() < deadline, "no call with {id}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn reviewers_take_turns_in_the_browser() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-browser-{tag}"));
    let _ = std::fs::remove_dir_all(&root);
    let repo = root.join("app");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "t@example.com"]);
    git(&repo, &["config", "user.name", "t"]);
    std::fs::write(repo.join("README.md"), "app\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "first"]);
    let out = root.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let data = root.join("data");
    let claude_home = root.join("claude-home");
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-browser-{tag}.sock"));
    std::env::set_var("TASKTRAIL_DATA", &data);
    std::env::set_var("TASKTRAIL_PORT_REGISTRY", root.join("port-blocks.txt"));
    std::env::set_var("TASKTRAIL_VIVASYNC_CONFIG", root.join("vivasync.json"));
    std::env::set_var("TASKTRAIL_CLAUDE", fake(&root, "fake-claude"));
    std::env::set_var("TASKTRAIL_NO_TOAST", "1");
    std::env::set_var("TASKTRAIL_NO_OPEN", "1");
    std::env::set_var("TASKTRAIL_IDLE_EXIT", "60");
    std::env::set_var("CLAUDE_CONFIG_DIR", &claude_home);
    std::env::set_var("CODEX_HOME", root.join("codex-home"));
    std::env::set_var("FAKE_OUT", &out);

    std::fs::create_dir_all(&claude_home).unwrap();
    std::fs::write(claude_home.join(".claude.json"), r#"{"mcpServers":{"db":{"command":"db-server"},"mail":{"command":"mail-server","env":{"KEY":"secret-1"}}}}"#).unwrap();
    let _d = daemon();
    std::thread::sleep(Duration::from_millis(300));
    let init = Command::new(exe("tasktrail")).current_dir(&repo).arg("init").output().unwrap();
    assert!(init.status.success(), "{}", String::from_utf8_lossy(&init.stderr));

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let mut c = connect().await;
        c.link.send(ClientMsg::OpenProject { path: repo.display().to_string() });
        let DaemonMsg::ProjectOpened { project: view } = next(&mut c, "ProjectOpened", |m| matches!(m, DaemonMsg::ProjectOpened { .. })).await else { unreachable!() };
        let p = view.meta.id.clone();
        let mut settings = view.meta.settings.clone();
        settings.default_source = Some("main".into());
        settings.dev.command = Some("yarn dev -p {port}".into());
        settings.dev.test_hosts = vec!["login.example.com".into()];
        settings.capabilities.reviewer.effort = Some("high".into());
        c.link.send(ClientMsg::SetProjectSettings { project: p.clone(), settings: Box::new(settings.clone()) });
        next(&mut c, "settings saved", |m| matches!(m, DaemonMsg::ProjectChanged { project } if project.settings == settings)).await;
        let mut global = GlobalSettings::default();
        global.capabilities.planner.browser = Toggle::Off;
        global.capabilities.reviewer.mcp = vec!["db".into(), "playwright".into()];
        global.agents.max_workers = 0;
        global.agents.browser_turns = tasktrail_core::settings::BrowserTurns::SameDomain;
        c.link.send(ClientMsg::SetGlobalSettings { settings: Box::new(global.clone()) });
        next(&mut c, "global settings saved", |m| matches!(m, DaemonMsg::Config { settings, .. } if settings.capabilities == global.capabilities)).await;

        // A Planner without a browser: Claude Code isn't given one, and a call is refused.
        c.link.send(ClientMsg::CreateCard { project: p.clone(), title: "Planned".into(), story: "As CSV.".into(), request: None, id: None });
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "CardChanged", |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.title == "Planned")).await else { unreachable!() };
        // Its own effort, which the settings leave to the CLI.
        c.link.send(ClientMsg::SetCardEffort { project: p.clone(), card: card.id.clone(), role: AgentRole::Planner, provider: Provider::Claude, effort: Some("max".into()) });
        c.link.send(ClientMsg::StartAgent { project: p.clone(), card: card.id.clone(), role: AgentRole::Planner, cols: 100, rows: 30 });
        let planner = session_of(&mut c, &card.id, AgentRole::Planner).await;
        let planned = card_when(&mut c, &p, &card.id, "the Planner's run", |m| m.session(1).is_some()).await;
        let args = args_of(&out, &planned.session(1).unwrap().session_id);
        assert!(args.contains("--no-chrome") && args.contains("--effort max"), "{args}");
        assert!(opens(&planner, "http://localhost:1").contains("The browser is off for you"));

        // Two tasks in Review: the second Reviewer waits for the first one's testing.
        let a = to_review(&mut c, &p, "First").await;
        let first = session_of(&mut c, &a, AgentRole::Reviewer).await;
        let b = to_review(&mut c, &p, "Second").await;
        let waits = card_when(&mut c, &p, &b, "it waits", |m| m.waits.is_some()).await.waits.unwrap();
        assert_eq!(waits, format!("waits for the browser: {a}'s Reviewer is testing on localhost"));
        assert_eq!(running(&mut c, &b, AgentRole::Reviewer).await, None);

        // The first one's settings, and the servers it was given, no other's secrets.
        let card = card_when(&mut c, &p, &a, "the Reviewer's run", |m| m.sessions.iter().any(|s| s.role == AgentRole::Reviewer)).await;
        let run = card.sessions.iter().find(|s| s.role == AgentRole::Reviewer).unwrap();
        let args = args_of(&out, &run.session_id);
        let servers = data.join("daemon").join("sessions").join(&first).join("mcp.json");
        assert!(args.contains("--effort high") && args.contains("--strict-mcp-config") && args.contains("mcp.json") && !args.contains("chrome"), "{args}");
        let given = std::fs::read_to_string(&servers).unwrap();
        let given: serde_json::Value = serde_json::from_str(&given).unwrap();
        assert_eq!(given["mcpServers"].as_object().unwrap().keys().collect::<Vec<_>>(), ["db", "playwright"], "{given}");
        // Playwright is there for when Claude in Chrome isn't, and it is told so.
        assert!(given["mcpServers"]["playwright"]["args"].to_string().contains("--isolated"), "{given}");
        let prompt = args.split("Your full instructions are in ").nth(1).and_then(|t| t.split(": read that file").next()).map_or(args.clone(), |file| std::fs::read_to_string(file).unwrap());
        assert!(prompt.contains("test with Claude in Chrome") && prompt.contains("use the Playwright tools instead"), "{prompt}");
        assert_eq!(run.capabilities.as_ref().unwrap().effort.as_deref(), Some("high"));

        // Only the task's own app and the test hosts.
        let port = card.workspace.as_ref().unwrap().port.unwrap();
        assert_eq!(opens(&first, &format!("http://localhost:{port}/invoices")), "");
        assert_eq!(opens(&first, "https://login.example.com/start"), "");
        assert!(opens(&first, "https://app.example.com").contains("You may open only this task's app"));

        // It has tested: the second one starts. The first wants the browser again, and ends
        // its turn: it waits for that, not for the user.
        let (ok, text) = say(&mut c, &first, tested(TestResult::Passed, "")).await;
        assert!(ok, "{text}");
        let second = session_of(&mut c, &b, AgentRole::Reviewer).await;
        assert_eq!(card_when(&mut c, &p, &b, "no wait", |m| m.waits.is_none()).await.waits, None);
        assert!(opens(&first, &format!("http://localhost:{port}")).contains("Another task's Reviewer is testing in the browser now"));
        hook(&first, STOP);
        let waits = card_when(&mut c, &p, &a, "it waits for its turn", |m| m.waits.is_some()).await.waits.unwrap();
        assert_eq!(waits, format!("waits for the browser: {b}'s Reviewer is testing on localhost"));

        // The second is done testing: the first goes on, and has the browser.
        let (ok, text) = say(&mut c, &second, tested(TestResult::Failed, "")).await;
        assert!(ok, "{text}");
        card_when(&mut c, &p, &a, "its turn", |m| m.waits.is_none()).await;
        assert_eq!(opens(&first, &format!("http://localhost:{port}")), "");
        assert!(opens(&second, "https://login.example.com").contains("Another task's Reviewer"));

        // The first sends its card back: it stops, and the browser is the second one's.
        let review = "Verdict: changes needed\n\n```tasktrail-review\n{\"findings\":[{\"severity\":\"blocking\",\"problem\":\"No header\"}],\"verdict\":\"changes\"}\n```\n";
        std::fs::write(data.join("projects").join(&p).join("cards").join(&a).join("review.md"), review).unwrap();
        let (ok, text) = say(&mut c, &first, AgentAction::SendBack { to: "wip".into(), findings: Some(review.into()) }).await;
        assert!(ok, "{text}");
        hook(&first, STOP);
        card_when(&mut c, &p, &a, "back to the Worker", |m| m.home_board == "wip").await;
        let deadline = Instant::now() + Duration::from_secs(25);
        while !opens(&second, "https://login.example.com").is_empty() {
            assert!(Instant::now() < deadline, "the first one still has the browser");
            tokio::time::sleep(Duration::from_millis(500)).await;
        }

        // Its servers' file goes with its session.
        c.link.send(ClientMsg::KillSession { session: first.clone() });
        let deadline = Instant::now() + Duration::from_secs(10);
        while servers.exists() {
            assert!(Instant::now() < deadline, "the file with the servers is still there");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        // One in Playwright has a login of its own: it doesn't wait on the same domain.
        let mut own = settings.clone();
        own.capabilities.reviewer.test_browser = TestBrowser::Playwright;
        c.link.send(ClientMsg::SetProjectSettings { project: p.clone(), settings: Box::new(own) });
        let alone = to_review(&mut c, &p, "In Playwright").await;
        let session = session_of(&mut c, &alone, AgentRole::Reviewer).await;
        let card = card_when(&mut c, &p, &alone, "the Reviewer's run", |m| m.sessions.iter().any(|s| s.role == AgentRole::Reviewer)).await;
        let args = args_of(&out, &card.sessions.iter().find(|s| s.role == AgentRole::Reviewer).unwrap().session_id);
        assert!(args.contains("--no-chrome"), "{args}");
        let given = std::fs::read_to_string(data.join("daemon").join("sessions").join(&session).join("mcp.json")).unwrap();
        assert!(given.contains("--isolated") && !given.contains("--headless"), "a window to sign in in: {given}");
        assert!(opens(&session, "http://localhost:1").contains("The user chose Playwright"));

        // On the same domain in Chrome one waits, until the user lets them test together.
        c.link.send(ClientMsg::SetProjectSettings { project: p.clone(), settings: Box::new(settings.clone()) });
        let same = to_review(&mut c, &p, "Same domain").await;
        let waits = card_when(&mut c, &p, &same, "it waits", |m| m.waits.is_some()).await.waits.unwrap();
        assert_eq!(waits, format!("waits for the browser: {b}'s Reviewer is testing on localhost"));
        global.agents.browser_turns = tasktrail_core::settings::BrowserTurns::Together;
        c.link.send(ClientMsg::SetGlobalSettings { settings: Box::new(global.clone()) });
        let third = session_of(&mut c, &same, AgentRole::Reviewer).await;
        assert_eq!(opens(&third, "https://login.example.com"), "");
        assert_eq!(opens(&second, "https://login.example.com"), "");
    });
    let _ = std::fs::remove_dir_all(&root);
}

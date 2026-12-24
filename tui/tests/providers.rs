//! Agent providers (PLAN.md, section 19), end to end against a real daemon: a card's
//! agent runs on opencode or Codex, with that CLI's command line, model and hooks; Codex's
//! session id comes from its SessionStart hook; the daemon reports which CLIs are installed.
//!
//! opencode and Codex are fake scripts (`TASKTRAIL_OPENCODE`, `TASKTRAIL_CODEX`) that log
//! their arguments (and opencode's injected config) and wait.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use tasktrail_client::conn::{self, Connected};
use tasktrail_proto::{AgentRole, AgentStatus, ClientKind, ClientMsg, DaemonMsg, Provider};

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

/// What `tasktrail hook` gets from the CLI (or the opencode plugin), for one session.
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

/// The hook's answer to a permission request, as an agent TaskTrail started gets it.
fn asks(session: &str, guarded: bool, tool: &str, command: &str) -> String {
    let mut c = Command::new(exe("tasktrail"));
    c.arg("hook").env("TASKTRAIL_SESSION", session).env("TASKTRAIL_ANSWERS", "1").env_remove("TASKTRAIL_GUARD");
    if guarded {
        c.env("TASKTRAIL_GUARD", "1");
    }
    let mut child = c.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let payload = serde_json::json!({"hook_event_name": "PermissionRequest", "tool_name": tool, "tool_input": {"command": command}});
    child.stdin.take().unwrap().write_all(payload.to_string().as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    if text.trim().is_empty() {
        return "no answer".into();
    }
    let v: serde_json::Value = serde_json::from_str(text.trim()).unwrap();
    assert_eq!(v["hookSpecificOutput"]["hookEventName"], "PermissionRequest");
    v["hookSpecificOutput"]["decision"]["behavior"].as_str().unwrap().to_string()
}

async fn wait_log(log: &Path, has: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let text = std::fs::read_to_string(log).unwrap_or_default();
        if text.contains(has) {
            return text;
        }
        assert!(Instant::now() < deadline, "the fake never logged {has:?}; log:\n{text}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// A fake CLI: `--version`, `models` (opencode) and `app-server` (Codex's `model/list`)
/// answer at once; anything else is logged and waits.
fn fake(path: &Path, name: &str) {
    let script = format!(
        "@echo off\r\nif \"%1\"==\"--version\" goto version\r\nif \"%1\"==\"models\" goto models\r\nif \"%1\"==\"app-server\" goto server\r\n\
         echo {name} %*>>\"%TASKTRAIL_FAKE_LOG%\"\r\n\
         if defined OPENCODE_CONFIG_CONTENT echo CONFIG %OPENCODE_CONFIG_CONTENT%>>\"%TASKTRAIL_FAKE_LOG%\"\r\n\
         ping -n 30 127.0.0.1 >nul\r\nexit /b 0\r\n\
         :version\r\necho {name} 9.9\r\nexit /b 0\r\n\
         :models\r\necho openai/gpt-6\r\necho anthropic/claude-sonnet-5-5\r\nexit /b 0\r\n\
         :server\r\necho {{\"id\":1,\"result\":{{}}}}\r\n\
         echo {{\"id\":2,\"result\":{{\"data\":[{{\"model\":\"gpt-5.3-codex\",\"displayName\":\"GPT-5.3 Codex\",\"isDefault\":true}},{{\"model\":\"gpt-5.3\"}}]}}}}\r\nexit /b 0\r\n"
    );
    std::fs::write(path, script).unwrap();
}

#[test]
fn cards_run_their_agents_on_opencode_and_codex() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-providers-{tag}"));
    let _ = std::fs::remove_dir_all(&root);
    let repo = root.join("app");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "t@example.com"]);
    git(&repo, &["config", "user.name", "t"]);
    std::fs::write(repo.join("README.md"), "app\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "first"]);

    let log = root.join("calls.txt");
    let (opencode, codex) = (root.join("fake-opencode.cmd"), root.join("fake-codex.cmd"));
    fake(&opencode, "OPENCODE");
    fake(&codex, "CODEX");
    let data = root.join("data");
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-providers-{tag}.sock"));
    std::env::set_var("TASKTRAIL_DATA", &data);
    std::env::set_var("TASKTRAIL_PORT_REGISTRY", root.join("port-blocks.txt"));
    std::env::set_var("TASKTRAIL_VIVASYNC_CONFIG", root.join("vivasync.json"));
    std::env::set_var("TASKTRAIL_CLAUDE", root.join("no-claude-here.cmd"));
    // Claude Code's config (trust entries) stays in the test's folder, not in ~/.claude.json.
    std::env::set_var("CLAUDE_CONFIG_DIR", root.join("claude-home"));
    std::env::set_var("TASKTRAIL_OPENCODE", &opencode);
    std::env::set_var("TASKTRAIL_CODEX", &codex);
    std::env::set_var("TASKTRAIL_FAKE_LOG", &log);
    std::env::set_var("TASKTRAIL_NO_TOAST", "1");
    std::env::set_var("TASKTRAIL_NO_OPEN", "1");
    std::env::set_var("TASKTRAIL_IDLE_EXIT", "30");

    let _daemon = Daemon { child: Command::new(exe("tasktraild")).spawn().unwrap() };
    std::thread::sleep(Duration::from_millis(300));
    let out = Command::new(exe("tasktrail")).current_dir(&repo).arg("init").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let mut c = connect().await;
        c.link.send(ClientMsg::OpenProject { path: repo.display().to_string() });
        let DaemonMsg::ProjectOpened { project } = next(&mut c, "ProjectOpened", |m| matches!(m, DaemonMsg::ProjectOpened { .. })).await else {
            unreachable!()
        };
        let p = project.meta.id;

        // Which CLIs run here: both fakes, with opencode's model list; Claude is missing.
        c.link.send(ClientMsg::ListProviders { refresh: false });
        let DaemonMsg::Providers { list } = next(&mut c, "Providers", |m| matches!(m, DaemonMsg::Providers { .. })).await else { unreachable!() };
        let info = |p: Provider| list.iter().find(|i| i.provider == p).unwrap().clone();
        assert_eq!(info(Provider::Opencode).version.as_deref(), Some("OPENCODE 9.9"));
        assert_eq!(info(Provider::Opencode).models, ["openai/gpt-6", "anthropic/claude-sonnet-5-5"]);
        assert!(info(Provider::Codex).installed());
        assert_eq!(info(Provider::Codex).models, ["gpt-5.3-codex", "gpt-5.3"], "as Codex's model/list gives them");
        assert_eq!(info(Provider::Codex).labels["gpt-5.3-codex"], "GPT-5.3 Codex · Codex's default");
        assert!(!info(Provider::Claude).installed(), "{:?}", info(Provider::Claude));

        let card = |title: &str| ClientMsg::CreateCard { project: p.clone(), title: title.into(), story: "Do X.".into(), request: None, id: None };
        let changed = |m: &DaemonMsg| matches!(m, DaemonMsg::CardChanged { .. });

        // opencode: its own server, our session id, the model and the plugin in its config.
        c.link.send(card("On opencode"));
        let DaemonMsg::CardChanged { card: meta, .. } = next(&mut c, "CardChanged", changed).await else { unreachable!() };
        let oc = meta.id;
        c.link.send(ClientMsg::SetCardProvider { project: p.clone(), card: oc.clone(), role: AgentRole::Planner, provider: Some(Provider::Opencode) });
        c.link.send(ClientMsg::SetCardModel { project: p.clone(), card: oc.clone(), role: AgentRole::Planner, model: Some("openai/gpt-6".into()) });
        next(&mut c, "the model", |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.models.get(&AgentRole::Planner).is_some_and(|m| m == "openai/gpt-6"))).await;
        c.link.send(ClientMsg::StartAgent { project: p.clone(), card: oc.clone(), role: AgentRole::Planner, cols: 100, rows: 30 });
        let DaemonMsg::SessionStarted { info } = next(&mut c, "SessionStarted", |m| matches!(m, DaemonMsg::SessionStarted { .. })).await else { unreachable!() };
        assert_eq!(info.provider, Some(Provider::Opencode));
        let ses = info.agent_session_id.clone().unwrap();
        assert!(ses.starts_with("ses_"), "{ses}");
        let text = wait_log(&log, "CONFIG").await;
        assert!(text.contains(&format!("OPENCODE --standalone --session {ses} --prompt")), "{text}");
        assert!(text.contains("\"model\":\"openai/gpt-6\"") && text.contains("opencode-plugin"), "{text}");
        assert!(text.contains("external_directory"), "the card folder is allowed: {text}");
        let plugin = data.join("daemon").join("providers").join("opencode-plugin");
        assert!(plugin.join("index.mjs").is_file() && plugin.join("package.json").is_file());
        // The model picked became opencode's default for the Planner.
        c.link.send(ClientMsg::GetConfig);
        let DaemonMsg::Config { settings, .. } = next(&mut c, "Config", |m| matches!(m, DaemonMsg::Config { .. })).await else { unreachable!() };
        assert_eq!(settings.opencode.planner, "openai/gpt-6");
        assert_eq!(settings.models.planner, "opus", "Claude's default is untouched");

        // The plugin's events move the card as Claude's hooks do.
        hook(&info.id, r#"{"hook_event_name":"Notification","message":"needs your permission"}"#);
        next(&mut c, "waiting", |m| {
            matches!(m, DaemonMsg::CardChanged { card, .. } if card.agent(AgentRole::Planner).is_some_and(|a| a.status == AgentStatus::WaitingForInput && a.provider == Provider::Opencode))
        })
        .await;

        // Codex: its hooks as -c overrides, a typed model; its session id comes later.
        c.link.send(card("On Codex"));
        let DaemonMsg::CardChanged { card: meta, .. } = next(&mut c, "CardChanged", changed).await else { unreachable!() };
        let cx = meta.id;
        c.link.send(ClientMsg::SetCardProvider { project: p.clone(), card: cx.clone(), role: AgentRole::Planner, provider: Some(Provider::Codex) });
        c.link.send(ClientMsg::SetCardModel { project: p.clone(), card: cx.clone(), role: AgentRole::Planner, model: Some("gpt-5".into()) });
        next(&mut c, "the model", |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.models.get(&AgentRole::Planner).is_some_and(|m| m == "gpt-5"))).await;
        c.link.send(ClientMsg::StartAgent { project: p.clone(), card: cx.clone(), role: AgentRole::Planner, cols: 100, rows: 30 });
        let DaemonMsg::SessionStarted { info } = next(&mut c, "SessionStarted", |m| matches!(m, DaemonMsg::SessionStarted { .. })).await else { unreachable!() };
        assert_eq!((info.provider, info.agent_session_id.as_deref()), (Some(Provider::Codex), None));
        let text = wait_log(&log, "CODEX").await;
        let line = text.lines().find(|l| l.starts_with("CODEX")).unwrap();
        assert!(line.contains("-c \"hooks.SessionStart=") && line.contains("-c \"hooks.Stop=") && line.contains("-m gpt-5 --add-dir"), "{line}");
        assert!(!line.contains("resume"), "{line}");
        assert!(line.contains("approval_policy=") && line.contains("on-request"), "what it asks goes to the hook: {line}");

        // The hook answers by the Planner's rules; nobody waits at a prompt.
        assert_eq!(asks(&info.id, true, "Bash", "git status"), "allow");
        assert_eq!(asks(&info.id, true, "Bash", "npm install left-pad"), "deny");
        next(&mut c, "the refusal", |m| {
            matches!(m, DaemonMsg::SessionChanged { info: i } if i.id == info.id && i.status == AgentStatus::Working && i.last_event.as_deref().is_some_and(|e| e.starts_with("Stopped: npm install")))
        })
        .await;
        assert_eq!(asks(&info.id, true, "AskUserQuestion", ""), "no answer", "a question is the user's");
        assert_eq!(asks("no-such-session", true, "Bash", "git status"), "deny", "rules it can't read allow nothing");
        // Commit & log has no rules: only a removal that isn't clear is refused.
        assert_eq!(asks(&info.id, false, "Bash", "git commit -m x"), "allow");
        assert_eq!(asks(&info.id, false, "Bash", "rm -rf /"), "deny");

        hook(&info.id, r#"{"hook_event_name":"SessionStart","session_id":"019a-codex-thread","source":"startup"}"#);
        next(&mut c, "Codex's session id", |m| {
            matches!(m, DaemonMsg::CardChanged { card, .. } if card.id == cx && card.agent(AgentRole::Planner).is_some_and(|a| a.session_id == "019a-codex-thread" && a.provider == Provider::Codex))
        })
        .await;
        hook(&info.id, r#"{"hook_event_name":"PermissionRequest","tool_name":"Bash","tool_input":{"command":"rm -rf x"}}"#);
        next(&mut c, "asks permission", |m| {
            matches!(m, DaemonMsg::SessionChanged { info: i } if i.id == info.id && i.status == AgentStatus::WaitingForInput && i.last_event.as_deref() == Some("wants to use Bash: allow it?"))
        })
        .await;

        // Switching the card back to the default clears its model (names don't carry over).
        c.link.send(ClientMsg::SetCardProvider { project: p.clone(), card: cx.clone(), role: AgentRole::Planner, provider: None });
        next(&mut c, "back to the default", |m| {
            matches!(m, DaemonMsg::CardChanged { card, .. } if card.id == cx && card.providers.is_empty() && card.models.is_empty())
        })
        .await;
    });
    let _ = std::fs::remove_dir_all(&root);
}

//! The tokens a card's agents spent, end to end against a real daemon: a turn's end records
//! them, so a run cut short by a killed daemon has them; the next daemon reads the rest
//! from the transcript; `tasktrail usage` adds them up.
//!
//! The CLI is a fake script (`TASKTRAIL_CLAUDE`) that waits; the test writes its transcript.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use tasktrail_client::conn::{self, Connected};
use tasktrail_core::model::{AgentStatus, CardMeta, RunStart};
use tasktrail_proto::{AgentRole, ClientKind, ClientMsg, DaemonMsg};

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
        std::fs::write(&path, "@echo off\r\necho %* > \"%FAKE_OUT%\\args-%RANDOM%%RANDOM%.txt\"\r\nping -n 60 127.0.0.1 >nul\r\n").unwrap();
        path
    } else {
        let path = root.join(format!("{name}.sh"));
        std::fs::write(&path, "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$FAKE_OUT/args-$$.txt\"\ncat > \"$FAKE_OUT/in-$$.txt\"\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        path
    }
}

/// Now, as a transcript writes it.
fn stamp() -> String {
    let now = tasktrail_core::model::now();
    let t = tasktrail_core::model::utc_time(now);
    format!("{}T{}:{:02}Z", &t[..10], &t[11..16], now % 60)
}

/// One model call with a tool call.
fn call(id: &str, cached: u64) -> String {
    let line = serde_json::json!({"type": "assistant", "timestamp": stamp(), "message": {"id": id, "model": "opus", "role": "assistant",
        "content": [{"type": "tool_use", "id": format!("tool-{id}"), "name": "Read", "input": {}}],
        "usage": {"input_tokens": 10, "output_tokens": 5, "cache_read_input_tokens": cached, "cache_creation_input_tokens": 100}}});
    format!("{line}\n")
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
        assert!(Instant::now() < deadline, "{what}: {:?}", meta.sessions);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[test]
fn tokens_are_kept_per_turn_and_after_a_killed_daemon() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-usage-{tag}"));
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
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-usage-{tag}.sock"));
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

    let daemon = Daemon { child: Command::new(exe("tasktraild")).spawn().unwrap() };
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
        c.link.send(ClientMsg::SetProjectSettings { project: p.clone(), settings: Box::new(settings) });
        next(&mut c, "settings saved", |m| matches!(m, DaemonMsg::ProjectChanged { project } if project.settings.default_source.as_deref() == Some("main"))).await;
        c.link.send(ClientMsg::CreateCard { project: p.clone(), title: "Export invoices".into(), story: "As CSV.".into(), request: None, id: None });
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "CardChanged", |m| matches!(m, DaemonMsg::CardChanged { .. })).await else { unreachable!() };
        let id = card.id;
        c.link.send(ClientMsg::StartAgent { project: p.clone(), card: id.clone(), role: AgentRole::Planner, cols: 100, rows: 30 });
        let DaemonMsg::SessionStarted { info: planner } = next(&mut c, "Planner", |m| matches!(m, DaemonMsg::SessionStarted { info } if info.role == Some(AgentRole::Planner))).await else { unreachable!() };

        // Its first turn ends: the tokens so far are on the record while it still runs.
        let transcript = claude_home.join("projects").join("app").join("s.jsonl");
        std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        std::fs::write(&transcript, call("m1", 1000)).unwrap();
        hook(&planner.id, &serde_json::json!({"hook_event_name": "Stop", "transcript_path": transcript.display().to_string()}).to_string());
        let card = card_when(&mut c, &p, &id, "tokens at the turn's end", |m| m.session(1).is_some_and(|r| r.stats.is_some())).await;
        let run = card.session(1).unwrap();
        assert!(run.running());
        assert_eq!((run.start, run.round), (Some(RunStart::Fresh), Some(1)));
        assert_eq!((run.usage.unwrap().cache_read, run.stats.unwrap().first_context), (1000, 1110));

        // A second turn is cut short: the daemon is killed. The next one reads the rest.
        let more = format!("{}{}", std::fs::read_to_string(&transcript).unwrap(), call("m2", 2000));
        std::fs::write(&transcript, more).unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        drop(daemon);
        drop(c);
        let _daemon = Daemon { child: Command::new(exe("tasktraild")).spawn().unwrap() };
        let mut c = connect().await;
        c.link.send(ClientMsg::OpenProject { path: repo.display().to_string() });
        next(&mut c, "ProjectOpened", |m| matches!(m, DaemonMsg::ProjectOpened { .. })).await;
        let card = card_when(&mut c, &p, &id, "tokens after a restart", |m| m.session(1).and_then(|r| r.stats).is_some_and(|s| s.calls == 2)).await;
        let run = card.session(1).unwrap();
        assert_eq!(run.outcome, Some(AgentStatus::Interrupted));
        assert_eq!((run.usage.unwrap().cache_read, run.stats.unwrap().peak_context, run.stats.unwrap().tool_calls), (3000, 2110, 2));

        let usage = |args: &[&str]| {
            let out = Command::new(exe("tasktrail")).current_dir(&repo).arg("usage").args(args).output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).to_string()
        };
        let text = usage(&[&id]);
        assert!(text.lines().any(|l| l.starts_with("Planner") && l.contains("3k")), "{text}");
        assert!(usage(&["--by", "strategy"]).contains("fresh"));
        let rows: serde_json::Value = serde_json::from_str(&usage(&["--json"])).unwrap();
        assert_eq!(rows[0]["tokens"]["cache_read"], 3000);
    });
    let _ = std::fs::remove_dir_all(&root);
}

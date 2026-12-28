//! Claude's usage limit (PLAN-30.md, 30.17b), end to end against a real daemon: a
//! `StopFailure` on the rate limit marks two Workers limited, with the reset time from
//! their screens, in one notification; a `Stop` after it leaves them limited; a Commit &
//! log waits; at the reset the Workers are told to carry on and the Commit & log runs;
//! the task's time counts the limit as a wait.
//!
//! Claude is a fake script (`TASKTRAIL_CLAUDE`) that prints `say` when that file is there,
//! writes what is typed into it to a file, and waits.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use tasktrail_client::conn::{self, Connected};
use tasktrail_proto::{AgentRole, AgentStatus, ClientKind, ClientMsg, DaemonMsg, SessionInfo};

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
        std::fs::write(&path, "@echo off\r\necho %* > \"%FAKE_OUT%\\args-%RANDOM%%RANDOM%.txt\"\r\nif exist \"%FAKE_OUT%\\say\" type \"%FAKE_OUT%\\say\"\r\nping -n 150 127.0.0.1 >nul\r\n").unwrap();
        path
    } else {
        let path = root.join(format!("{name}.sh"));
        std::fs::write(&path, "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$FAKE_OUT/args-$$.txt\"\n[ -f \"$FAKE_OUT/say\" ] && cat \"$FAKE_OUT/say\"\ncat > \"$FAKE_OUT/in-$$.txt\"\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        path
    }
}

/// The first file in `dir` whose name starts with `prefix` and that holds `text`.
async fn file_with(dir: &Path, prefix: &str, text: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with(prefix) {
                if let Ok(t) = std::fs::read_to_string(e.path()) {
                    if t.contains(text) {
                        return t;
                    }
                }
            }
        }
        if Instant::now() > deadline {
            panic!("no {prefix} file with {text:?} in {}", dir.display());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}


/// A Worker session that runs and isn't `not`.
async fn new_worker(c: &mut Connected, not: &[String]) -> SessionInfo {
    let not = not.to_vec();
    match next(c, "a new Worker", move |m| {
        matches!(m, DaemonMsg::SessionStarted { info } | DaemonMsg::SessionChanged { info } if info.role == Some(AgentRole::Worker) && info.status.is_running() && !not.contains(&info.id))
    })
    .await
    {
        DaemonMsg::SessionStarted { info } | DaemonMsg::SessionChanged { info } => info,
        _ => unreachable!(),
    }
}



/// Plans a task and starts its Worker; returns the card and the Worker's session.
async fn planned_worker(c: &mut Connected, p: &str, data: &Path, title: &str) -> (String, SessionInfo) {
    c.link.send(ClientMsg::CreateCard { project: p.into(), title: title.into(), story: "Export them.".into(), request: None, id: None });
    let t = title.to_string();
    let DaemonMsg::CardChanged { card, .. } = next(c, "CardChanged", move |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.title == t)).await else { unreachable!() };
    let id = card.id;
    let card_dir = data.join("projects").join(p).join("cards").join(&id);
    c.link.send(ClientMsg::StartAgent { project: p.into(), card: id.clone(), role: AgentRole::Planner, cols: 100, rows: 30 });
    let wanted = id.clone();
    let DaemonMsg::SessionStarted { info: planner } = next(c, "Planner", move |m| matches!(m, DaemonMsg::SessionStarted { info } if info.role == Some(AgentRole::Planner) && info.card.as_deref() == Some(wanted.as_str()))).await else { unreachable!() };
    std::fs::write(card_dir.join("plan.md"), "1. Add the export\n").unwrap();
    c.link.send(ClientMsg::AgentEvent { session: planner.id.clone(), action: tasktrail_proto::AgentAction::Done, stamp: None });
    next(c, "AgentAnswer", |m| matches!(m, DaemonMsg::AgentAnswer { .. })).await;
    hook(&planner.id, r#"{"hook_event_name":"Stop"}"#);
    tokio::time::sleep(Duration::from_millis(500)).await;
    (id, planner)
}

async fn start_worker(c: &mut Connected, p: &str, card: &str, running: &[String]) -> SessionInfo {
    c.link.send(ClientMsg::StartAgent { project: p.into(), card: card.into(), role: AgentRole::Worker, cols: 100, rows: 30 });
    new_worker(c, running).await
}

async fn sessions(c: &mut Connected) -> Vec<SessionInfo> {
    c.link.send(ClientMsg::ListSessions);
    match next(c, "Sessions", |m| matches!(m, DaemonMsg::Sessions { .. })).await {
        DaemonMsg::Sessions { list } => list,
        _ => unreachable!(),
    }
}

#[test]
fn claudes_usage_limit_pauses_the_agents_until_the_reset() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-limit-{tag}"));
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
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-limit-{tag}.sock"));
    std::env::set_var("TASKTRAIL_DATA", &data);
    std::env::set_var("TASKTRAIL_PORT_REGISTRY", root.join("port-blocks.txt"));
    std::env::set_var("TASKTRAIL_VIVASYNC_CONFIG", root.join("vivasync.json"));
    std::env::set_var("TASKTRAIL_CLAUDE", fake(&root, "fake-claude"));
    std::env::set_var("TASKTRAIL_OPENCODE", root.join("no-opencode-here"));
    std::env::set_var("TASKTRAIL_NO_TOAST", "1");
    std::env::set_var("TASKTRAIL_NO_OPEN", "1");
    std::env::set_var("TASKTRAIL_IDLE_EXIT", "60");
    std::env::set_var("TASKTRAIL_LIMIT_GRACE", "1");
    std::env::set_var("CLAUDE_CONFIG_DIR", root.join("claude-home"));
    std::env::set_var("FAKE_OUT", &out);

    let _daemon = Daemon { child: Command::new(exe("tasktraild")).spawn().unwrap() };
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
        settings.commit.log_action = Some("/commit-log".into());
        settings.commit.auto = false;
        c.link.send(ClientMsg::SetProjectSettings { project: p.clone(), settings: Box::new(settings) });
        next(&mut c, "settings saved", |m| matches!(m, DaemonMsg::ProjectChanged { project } if project.settings.commit.log_action.is_some())).await;

        let (a, _) = planned_worker(&mut c, &p, &data, "Export invoices").await;
        let (b, _) = planned_worker(&mut c, &p, &data, "Export receipts").await;
        // From here on, Claude shows its limit message.
        std::fs::write(out.join("say"), "5-hour limit reached \u{2219} resets in 12s\n").unwrap();
        let wa = start_worker(&mut c, &p, &a, &[]).await;
        let wb = start_worker(&mut c, &p, &b, &[wa.id.clone()]).await;
        tokio::time::sleep(Duration::from_millis(800)).await;

        // The limit: both Workers are limited, with the reset read from their screens.
        let started = tasktrail_core::model::now();
        hook(&wa.id, r#"{"hook_event_name":"StopFailure","error":"rate_limit"}"#);
        let id = wa.id.clone();
        let DaemonMsg::SessionChanged { info } = next(&mut c, "limited", move |m| matches!(m, DaemonMsg::SessionChanged { info } if info.id == id && matches!(info.status, AgentStatus::Limited { .. }))).await else { unreachable!() };
        let AgentStatus::Limited { resets_at: Some(at), .. } = info.status else { panic!("{:?}", info.status) };
        assert!(at >= started + 10 && at <= started + 14, "resets in 12s: {at} from {started}");
        assert!(info.last_event.as_deref().is_some_and(|e| e.starts_with("Claude limit · resets in")), "{:?}", info.last_event);
        hook(&wb.id, r#"{"hook_event_name":"StopFailure","error":"rate_limit"}"#);
        next(&mut c, "two agents at the limit", |m| matches!(m, DaemonMsg::Limits { list } if list.len() == 1 && list[0].agents.len() == 2)).await;
        // A Stop after the limit isn't the end of the turn.
        hook(&wa.id, r#"{"hook_event_name":"Stop"}"#);
        tokio::time::sleep(Duration::from_millis(300)).await;
        let list = sessions(&mut c).await;
        assert!(list.iter().any(|s| s.id == wa.id && matches!(s.status, AgentStatus::Limited { .. })), "{list:?}");
        // One notification for both.
        let log = std::fs::read_to_string(data.join("daemon").join("daemon.log")).unwrap();
        assert_eq!(log.lines().filter(|l| l.contains("notification") && l.contains("agent(s) paused")).count(), 1, "{log}");
        // Commit & log waits for the reset.
        c.link.send(ClientMsg::CommitAndLog { project: p.clone(), card: a.clone(), cols: 100, rows: 30 });
        let DaemonMsg::Error { message } = next(&mut c, "error: Commit & log waits", |m| matches!(m, DaemonMsg::Error { .. })).await else { unreachable!() };
        assert!(message.contains("waits for Claude's usage limit"), "{message}");

        // The reset: the banner goes, the Workers are told to carry on, Commit & log runs.
        std::fs::remove_file(out.join("say")).unwrap();
        next(&mut c, "the limit is over", |m| matches!(m, DaemonMsg::Limits { list } if list.is_empty())).await;
        if cfg!(unix) {
            file_with(&out, "in-", "Your usage limit has reset: carry on where you stopped.").await;
        }
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let list = sessions(&mut c).await;
            if list.iter().any(|s| s.title.contains(tasktrail_proto::COMMIT_TITLE) && s.card.as_deref() == Some(a.as_str())) {
                break;
            }
            assert!(Instant::now() < deadline, "the Commit & log that waited runs at the reset: {list:?}");
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        // The task's time counts the limit as a wait. It ends when the Worker carries on:
        // TASKTRAIL_LIMIT_GRACE after the reset (where the unix check above doesn't wait
        // for that first, it may still be open now).
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            c.link.send(ClientMsg::GetCard { project: p.clone(), card: a.clone() });
            let DaemonMsg::CardDetail { card, .. } = next(&mut c, "CardDetail", |m| matches!(m, DaemonMsg::CardDetail { .. })).await else { unreachable!() };
            if card.waits_log.iter().any(|w| w.why == "the usage limit" && w.to.is_some()) {
                break;
            }
            assert!(Instant::now() < deadline, "the usage limit's wait never ended: {:?}", card.waits_log);
            tokio::time::sleep(Duration::from_millis(300)).await;
        }

        // Another limit, with hours to go. The user logs in to another account: it is over.
        let config = root.join("claude-home").join(".claude.json");
        let log_in = |id: &str| {
            let mut v: serde_json::Value = std::fs::read_to_string(&config).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_else(|| serde_json::json!({}));
            v["oauthAccount"] = serde_json::json!({"accountUuid": id, "organizationUuid": "org"});
            std::fs::write(&config, v.to_string()).unwrap();
        };
        log_in("first");
        hook(&wb.id, r#"{"hook_event_name":"StopFailure","error":"rate_limit","error_details":"5-hour limit reached, resets in 4h"}"#);
        next(&mut c, "limited again", |m| matches!(m, DaemonMsg::Limits { list } if list.len() == 1)).await;
        log_in("second");
        next(&mut c, "the new account has no limit", |m| matches!(m, DaemonMsg::Limits { list } if list.is_empty())).await;
        let _ = b;
    });
    let _ = std::fs::remove_dir_all(&root);
}

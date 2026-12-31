//! Build step 1 checklist (PLAN.md, section 7), end to end against a real daemon:
//! sessions outlive their window, hooks update status, notifications are skipped for the
//! session being watched, and the daemon exits by itself.
//!
//! Needs `tasktraild` built next to `tasktrail` (`cargo test` at the workspace root).

use std::path::PathBuf;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use tasktrail_client::conn::{self, Connected};
use tasktrail_client::term::TermView;
use tasktrail_proto::{AgentStatus, ClientKind, ClientMsg, DaemonMsg};

/// The tests set process-wide variables (pipe name, data folder), so they run one at a time.
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct Daemon {
    child: Child,
    data: PathBuf,
    _serial: std::sync::MutexGuard<'static, ()>,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = std::fs::remove_dir_all(&self.data);
    }
}

fn start_daemon(name: &str) -> Daemon {
    let serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_tasktrail")).with_file_name(if cfg!(windows) {
        "tasktraild.exe"
    } else {
        "tasktraild"
    });
    assert!(exe.exists(), "{} missing: run `cargo test` at the workspace root", exe.display());
    let data = std::env::temp_dir().join(format!("tasktrail-test-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&data).unwrap();
    // The client side of the test reads the same variables.
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-test-{name}-{}.sock", std::process::id()));
    std::env::set_var("TASKTRAIL_DATA", &data);
    let child = Command::new(exe)
        .env("TASKTRAIL_IDLE_EXIT", "2")
        .env("TASKTRAIL_NO_TOAST", "1")
        .spawn()
        .unwrap();
    Daemon { child, data, _serial: serial }
}

async fn connect(kind: ClientKind) -> Connected {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match conn::connect(kind, "test", false).await {
            Ok(c) => return c,
            Err(_) if Instant::now() < deadline => tokio::time::sleep(Duration::from_millis(20)).await,
            Err(e) => panic!("daemon not reachable: {e:#}"),
        }
    }
}

async fn next(c: &mut Connected, what: &str, pred: impl Fn(&DaemonMsg) -> bool) -> DaemonMsg {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let m = c.inbox.recv().await.expect("connection closed");
            if pred(&m) {
                return m;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

async fn screen_contains(c: &mut Connected, view: &mut TermView, text: &str) {
    while !view.text().contains(text) {
        match next(c, text, |m| matches!(m, DaemonMsg::TermGrid { .. } | DaemonMsg::TermRows { .. })).await {
            DaemonMsg::TermGrid { cols, rows, lines, cursor, .. } => view.set_full(cols, rows, lines, cursor),
            DaemonMsg::TermRows { rows, cursor, .. } => view.apply_rows(rows, cursor),
            _ => {}
        }
    }
}

#[cfg(windows)]
#[tokio::test(flavor = "current_thread")]
async fn sessions_outlive_windows_hooks_update_status_and_the_daemon_exits() {
    let mut daemon = start_daemon("step1");

    // 1-2. A front end starts a shell session and types into it.
    let mut a = connect(ClientKind::Ui).await;
    a.link.send(ClientMsg::StartSession {
        cmd: Some(vec!["cmd.exe".into(), "/q".into(), "/k".into(), "prompt $G".into()]),
        cwd: None,
        title: "shell".into(),
        cols: 100,
        rows: 30,
        project: None,
    });
    let DaemonMsg::SessionStarted { info } = next(&mut a, "session start", |m| matches!(m, DaemonMsg::SessionStarted { .. })).await else {
        unreachable!()
    };
    let id = info.id;
    a.link.send(ClientMsg::Attach { session: id.clone() });
    let mut view = TermView::default();
    screen_contains(&mut a, &mut view, ">").await;
    a.link.send(ClientMsg::TermInput { session: id.clone(), data: "echo hello-from-window-a\r".into() });
    screen_contains(&mut a, &mut view, "\nhello-from-window-a").await;

    // 3. Window A closes; the session keeps running, and window B sees the same screen.
    drop(a);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut b = connect(ClientKind::Ui).await;
    b.link.send(ClientMsg::ListSessions);
    let DaemonMsg::Sessions { list } = next(&mut b, "session list", |m| matches!(m, DaemonMsg::Sessions { .. })).await else {
        unreachable!()
    };
    assert_eq!(list.len(), 1);
    assert!(list[0].status.is_running(), "session stopped with its window: {:?}", list[0].status);
    b.link.send(ClientMsg::Attach { session: id.clone() });
    let mut view_b = TermView::default();
    screen_contains(&mut b, &mut view_b, "hello-from-window-a").await;

    // 4. A Claude Code hook reaches the daemon and updates the session for every window.
    let hook = |event: &str| {
        let exe = env!("CARGO_BIN_EXE_tasktrail");
        let mut child = Command::new(exe)
            .arg("hook")
            .env("TASKTRAIL_SESSION", &id)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        use std::io::Write;
        let payload = format!(r#"{{"hook_event_name":"{event}","message":"Claude needs your permission","tool_name":"Bash","tool_input":{{"command":"cargo test"}}}}"#);
        child.stdin.take().unwrap().write_all(payload.as_bytes()).unwrap();
        assert!(child.wait().unwrap().success());
    };
    hook("PreToolUse");
    let DaemonMsg::SessionChanged { info } = next(&mut b, "PreToolUse", |m| matches!(m, DaemonMsg::SessionChanged { .. })).await else {
        unreachable!()
    };
    assert_eq!(info.last_event.as_deref(), Some("Bash: cargo test"));
    hook("Notification");
    let DaemonMsg::SessionChanged { info } = next(&mut b, "Notification", |m| matches!(m, DaemonMsg::SessionChanged { info } if info.status == AgentStatus::WaitingForInput)).await else {
        unreachable!()
    };
    assert_eq!(info.last_event.as_deref(), Some("Claude needs your permission"));

    // `daemon status` lists what runs now, with its state.
    b.link.send(ClientMsg::Status);
    let DaemonMsg::Status(status) = next(&mut b, "status", |m| matches!(m, DaemonMsg::Status(_))).await else { unreachable!() };
    assert_eq!(status.running.len(), 1, "{:?}", status.running);
    assert_eq!((status.running[0].what.as_str(), status.running[0].state.as_str()), ("session \"shell\"", "waiting for you"));
    let out = Command::new(env!("CARGO_BIN_EXE_tasktrail")).args(["daemon", "status"]).output().unwrap();
    let out = String::from_utf8_lossy(&out.stdout);
    println!("--- daemon status ---\n{out}");
    assert!(out.contains("Running now (1):") && out.contains("session \"shell\"  waiting for you"), "{out}");

    // Watching the session: the next notification is skipped (the badge still updates).
    b.link.send(ClientMsg::Focus { session: Some(id.clone()) });
    b.link.send(ClientMsg::Ping { id: 1 });
    next(&mut b, "pong", |m| matches!(m, DaemonMsg::Pong { .. })).await;
    hook("Notification");
    next(&mut b, "second notification", |m| matches!(m, DaemonMsg::SessionChanged { .. })).await;
    let log = std::fs::read_to_string(daemon.data.join("daemon").join("daemon.log")).unwrap();
    assert_eq!(log.matches("notification suppressed").count(), 1, "{log}");
    assert_eq!(log.matches("notification skipped").count(), 1, "{log}");

    // 5. Nothing running and no window: the daemon exits by itself (idle exit set to 2 s).
    b.link.send(ClientMsg::KillSession { session: id.clone() });
    next(&mut b, "session exit", |m| matches!(m, DaemonMsg::SessionChanged { info } if !info.status.is_running())).await;
    // A hook that was still on its way then doesn't bring it back: a card whose agent looked
    // alive for good could not be archived.
    hook("Notification");
    b.link.send(ClientMsg::ListSessions);
    let DaemonMsg::Sessions { list } = next(&mut b, "sessions after a late hook", |m| matches!(m, DaemonMsg::Sessions { .. })).await else { unreachable!() };
    assert!(!list[0].status.is_running(), "a late hook revived an ended session: {:?}", list[0].status);
    // A finished session is left out of the list.
    b.link.send(ClientMsg::Status);
    let DaemonMsg::Status(status) = next(&mut b, "status after exit", |m| matches!(m, DaemonMsg::Status(_))).await else { unreachable!() };
    assert!(status.running.is_empty(), "{:?}", status.running);
    drop(b);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = daemon.child.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(Instant::now() < deadline, "daemon still running after the idle period");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Starts the real Claude CLI inside the daemon and checks its screen comes through.
/// Sends no prompt, so it uses no Claude usage. Run with `cargo test -- --ignored`.
#[cfg(windows)]
#[tokio::test(flavor = "current_thread")]
#[ignore = "starts the real Claude CLI"]
async fn claude_runs_in_a_daemon_session() {
    let daemon = start_daemon("claude");
    let mut c = connect(ClientKind::Ui).await;
    c.link.send(ClientMsg::StartSession {
        cmd: None,
        cwd: Some(daemon.data.display().to_string()),
        title: "claude".into(),
        cols: 120,
        rows: 40,
        project: None,
    });
    let DaemonMsg::SessionStarted { info } = next(&mut c, "session start", |m| matches!(m, DaemonMsg::SessionStarted { .. })).await else {
        unreachable!()
    };
    assert!(info.agent_session_id.is_some());
    c.link.send(ClientMsg::Attach { session: info.id.clone() });
    let mut view = TermView::default();
    // The first screen is the folder trust question or the prompt box; both say Claude.
    screen_contains(&mut c, &mut view, "Claude").await;
    let settings = daemon.data.join("daemon").join("sessions").join(&info.id).join("settings.json");
    assert!(settings.exists());
    println!("--- Claude's first screen ---\n{}", view.text().trim_end());
    c.link.send(ClientMsg::KillSession { session: info.id.clone() });
}

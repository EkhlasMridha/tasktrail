//! Switching a card's agent to another CLI (PLAN-30.md, 30.17a), end to end against a real
//! daemon: an idle Worker switched to opencode starts there at once with the hand-over; a
//! Worker in the middle of a turn switches only at its turn's end, and back on Claude it
//! resumes its first conversation with the catch-up typed in; `--now` cuts a turn off;
//! `tasktrail task switch` prints what the board shows.
//!
//! The CLIs are fake scripts (`TASKTRAIL_CLAUDE`, `TASKTRAIL_OPENCODE`) that write their
//! arguments, and what is typed into them, to files, then wait.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use tasktrail_client::conn::{self, Connected};
use tasktrail_proto::{AgentRole, ClientKind, ClientMsg, DaemonMsg, Provider, SessionInfo};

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

/// The prompt an agent session got: in its `prompt.md` on Windows (cmd.exe can't take it
/// on the command line), else on the fake's command line.
async fn prompt_of(data: &Path, out: &Path, session: &str, marker: &str) -> String {
    if cfg!(windows) {
        let path = data.join("daemon").join("sessions").join(session).join("prompt.md");
        std::fs::read_to_string(path).unwrap()
    } else {
        file_with(out, "args-", marker).await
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

async fn switched(c: &mut Connected) -> String {
    match next(c, "Switched", |m| matches!(m, DaemonMsg::Switched { .. })).await {
        DaemonMsg::Switched { text, .. } => text,
        _ => unreachable!(),
    }
}

/// An RFC 3339 time a little after now, as a transcript writes it.
fn stamp() -> String {
    let t = tasktrail_core::model::utc_time(tasktrail_core::model::now() + 1);
    format!("{}T{}:59Z", &t[..10], &t[11..16])
}

#[test]
fn a_worker_switches_cli_and_carries_its_work_over() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-switch-{tag}"));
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
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-switch-{tag}.sock"));
    std::env::set_var("TASKTRAIL_DATA", &data);
    std::env::set_var("TASKTRAIL_PORT_REGISTRY", root.join("port-blocks.txt"));
    std::env::set_var("TASKTRAIL_VIVASYNC_CONFIG", root.join("vivasync.json"));
    std::env::set_var("TASKTRAIL_CLAUDE", fake(&root, "fake-claude"));
    std::env::set_var("TASKTRAIL_OPENCODE", fake(&root, "fake-opencode"));
    std::env::set_var("TASKTRAIL_NO_TOAST", "1");
    std::env::set_var("TASKTRAIL_NO_OPEN", "1");
    std::env::set_var("TASKTRAIL_IDLE_EXIT", "60");
    std::env::set_var("CLAUDE_CONFIG_DIR", &claude_home);
    std::env::set_var("CODEX_HOME", root.join("codex-home"));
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
        c.link.send(ClientMsg::SetProjectSettings { project: p.clone(), settings: Box::new(settings) });
        next(&mut c, "settings saved", |m| matches!(m, DaemonMsg::ProjectChanged { project } if project.settings.default_source.as_deref() == Some("main"))).await;

        // A planned task, then its Worker on Claude.
        c.link.send(ClientMsg::CreateCard { project: p.clone(), title: "Export invoices".into(), story: "Export them as CSV.".into(), request: None, id: None });
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "CardChanged", |m| matches!(m, DaemonMsg::CardChanged { .. })).await else { unreachable!() };
        let id = card.id;
        let card_dir = data.join("projects").join(&p).join("cards").join(&id);
        c.link.send(ClientMsg::StartAgent { project: p.clone(), card: id.clone(), role: AgentRole::Planner, cols: 100, rows: 30 });
        let DaemonMsg::SessionStarted { info: planner } = next(&mut c, "Planner", |m| matches!(m, DaemonMsg::SessionStarted { info } if info.role == Some(AgentRole::Planner))).await else { unreachable!() };
        std::fs::write(card_dir.join("plan.md"), "1. Add the export\n").unwrap();
        c.link.send(ClientMsg::AgentEvent { session: planner.id.clone(), action: tasktrail_proto::AgentAction::Done, stamp: None });
        next(&mut c, "AgentAnswer", |m| matches!(m, DaemonMsg::AgentAnswer { .. })).await;
        hook(&planner.id, r#"{"hook_event_name":"Stop"}"#);
        tokio::time::sleep(Duration::from_millis(500)).await;
        c.link.send(ClientMsg::StartAgent { project: p.clone(), card: id.clone(), role: AgentRole::Worker, cols: 100, rows: 30 });
        let w1 = new_worker(&mut c, &[]).await;

        // Its turn: a transcript with a reply, a progress note and an uncommitted file.
        c.link.send(ClientMsg::GetCard { project: p.clone(), card: id.clone() });
        let DaemonMsg::CardDetail { card, .. } = next(&mut c, "CardDetail", |m| matches!(m, DaemonMsg::CardDetail { .. })).await else { unreachable!() };
        let claude_id = card.agent(AgentRole::Worker).unwrap().session_id.clone();
        let worktree = PathBuf::from(&card.workspace.as_ref().unwrap().worktree);
        let transcript = claude_home.join("projects").join("app").join(format!("{claude_id}.jsonl"));
        std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        let line = serde_json::json!({"type": "assistant", "timestamp": stamp(), "message": {"id": "m1", "role": "assistant", "content": [
            {"type": "text", "text": "Halfway: the export is written."}, {"type": "tool_use", "id": "t1", "name": "Write", "input": {"file_path": worktree.join("export.rs").display().to_string()}}]}});
        std::fs::write(&transcript, format!("{line}\n")).unwrap();
        std::fs::write(card_dir.join("worker.state.md"), "export written, tests next").unwrap();
        std::fs::write(worktree.join("new.txt"), "uncommitted\n").unwrap();
        let stop = serde_json::json!({"hook_event_name": "Stop", "transcript_path": transcript.display().to_string()}).to_string();
        hook(&w1.id, &stop);
        let context = card_dir.join("sessions").join("2.context.md");
        let deadline = Instant::now() + Duration::from_secs(10);
        while !std::fs::read_to_string(&context).is_ok_and(|t| t.contains("Halfway")) {
            assert!(Instant::now() < deadline, "the context file is written at the turn's end");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        // Idle, it switches to opencode at once, with the hand-over.
        c.link.send(ClientMsg::SwitchAgent { project: p.clone(), card: id.clone(), role: None, all: false, provider: Provider::Opencode, model: None, now: false });
        let text = switched(&mut c).await;
        assert!(text.contains("The Worker on") && text.contains("switched to opencode") && text.contains("starts there now"), "{text}");
        let o1 = new_worker(&mut c, &[w1.id.clone()]).await;
        let prompt = prompt_of(&data, &out, &o1.id, "Carrying on from Claude").await;
        for want in ["Carrying on from Claude", "the user switched it from Claude to opencode", "export written, tests next", "Halfway: the export is written.", "new.txt", "Files changed: export.rs"] {
            assert!(prompt.contains(want), "{want}: {prompt}");
        }

        // In the middle of a turn, back to Claude only when the turn ends.
        hook(&o1.id, r#"{"hook_event_name":"UserPromptSubmit"}"#);
        tokio::time::sleep(Duration::from_millis(300)).await;
        c.link.send(ClientMsg::SwitchAgent { project: p.clone(), card: id.clone(), role: Some(AgentRole::Worker), all: false, provider: Provider::Claude, model: None, now: false });
        let text = switched(&mut c).await;
        assert!(text.contains("in the middle of a turn") && text.contains("when the turn ends"), "{text}");
        tokio::time::sleep(Duration::from_millis(800)).await;
        c.link.send(ClientMsg::ListSessions);
        let DaemonMsg::Sessions { list } = next(&mut c, "Sessions", |m| matches!(m, DaemonMsg::Sessions { .. })).await else { unreachable!() };
        assert!(list.iter().any(|s| s.id == o1.id && s.status.is_running()), "it still runs until its turn ends");
        hook(&o1.id, r#"{"hook_event_name":"Stop"}"#);
        let c2 = new_worker(&mut c, &[w1.id.clone(), o1.id.clone()]).await;
        // Its first conversation is resumed, and what happened meanwhile is typed in.
        let args = file_with(&out, "args-", "--resume").await;
        assert!(args.contains(&claude_id), "{args}");
        if cfg!(unix) {
            let typed = file_with(&out, "in-", "now you are back on Claude").await;
            assert!(typed.contains("TaskTrail switched you to opencode for a while"), "{typed}");
        }

        // --now cuts the turn off.
        hook(&c2.id, r#"{"hook_event_name":"UserPromptSubmit"}"#);
        tokio::time::sleep(Duration::from_millis(300)).await;
        c.link.send(ClientMsg::SwitchAgent { project: p.clone(), card: id.clone(), role: Some(AgentRole::Worker), all: false, provider: Provider::Opencode, model: None, now: true });
        let text = switched(&mut c).await;
        assert!(text.contains("cutting its turn off"), "{text}");
        new_worker(&mut c, &[w1.id.clone(), o1.id.clone(), c2.id.clone()]).await;
        // Back on opencode, whose conversation is there: the catch-up says the turn was cut off.
        if cfg!(unix) {
            let typed = file_with(&out, "in-", "now you are back on opencode").await;
            assert!(typed.contains("Its last turn on Claude was cut off in the middle"), "{typed}");
        }

        // From the command line, an agent that isn't running switches for its next start.
        let cli = Command::new(exe("tasktrail")).current_dir(&repo).args(["task", "switch", &id, "opencode", "--role", "reviewer"]).output().unwrap();
        let said = String::from_utf8_lossy(&cli.stdout);
        assert!(cli.status.success(), "{said}{}", String::from_utf8_lossy(&cli.stderr));
        assert!(said.contains("The Reviewer on") && said.contains("switched to opencode") && said.contains("its next start is there"), "{said}");
        c.link.send(ClientMsg::GetCard { project: p.clone(), card: id.clone() });
        let DaemonMsg::CardDetail { card, timeline, .. } = next(&mut c, "CardDetail", |m| matches!(m, DaemonMsg::CardDetail { .. })).await else { unreachable!() };
        assert_eq!(card.providers.get(&AgentRole::Reviewer), Some(&Provider::Opencode));
        assert!(card.switches.get(&AgentRole::Reviewer).is_some_and(|s| s.pending), "its next start gets the hand-over");
        assert!(timeline.iter().any(|t| t.detail.contains("Worker: switched from Claude to opencode (you)")), "{timeline:?}");
    });
    let _ = std::fs::remove_dir_all(&root);
}

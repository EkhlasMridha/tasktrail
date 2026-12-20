//! Honest agent statuses, checks after the Worker's turn, agent time and missing
//! worktrees, end to end against a real daemon (Claude is a fake script that waits).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use tasktrail_client::conn::{self, Connected};
use tasktrail_proto::{AgentRole, AgentStatus, CheckState, ClientKind, ClientMsg, DaemonMsg, ProjectView, WorkChoice};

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

#[test]
fn worker_status_checks_time_and_missing_worktrees() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-step12-{tag}"));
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
    std::fs::write(&fake, "@echo off\r\necho %*>>\"%TASKTRAIL_FAKE_LOG%\"\r\nping -n 60 127.0.0.1 >nul\r\n").unwrap();
    let data = root.join("data");
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-step12-{tag}.sock"));
    std::env::set_var("TASKTRAIL_DATA", &data);
    std::env::set_var("TASKTRAIL_PORT_REGISTRY", root.join("port-blocks.txt"));
    std::env::set_var("TASKTRAIL_VIVASYNC_CONFIG", root.join("vivasync.json"));
    std::env::set_var("TASKTRAIL_CLAUDE", &fake);
    // Claude Code's config (trust entries) stays in the test's folder, not in ~/.claude.json.
    std::env::set_var("CLAUDE_CONFIG_DIR", root.join("claude-home"));
    std::env::set_var("TASKTRAIL_FAKE_LOG", &log);
    std::env::set_var("TASKTRAIL_NO_TOAST", "1");
    std::env::set_var("TASKTRAIL_NO_OPEN", "1");
    std::env::set_var("TASKTRAIL_IDLE_EXIT", "30");
    // The Reviewer waits this long for a Commit & log run that doesn't end.
    std::env::set_var("TASKTRAIL_COMMIT_WAIT_SECS", "2");

    let _daemon = start_daemon();
    let out = Command::new(exe("tasktrail")).current_dir(&repo).arg("init").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let mut c = connect().await;
        let view = open(&mut c, &repo).await;
        let p = view.meta.id.clone();
        // Checks that fail, sent back to the Worker once.
        let mut settings = view.meta.settings.clone();
        settings.checks.command = Some("echo lint: a.ts has an error && exit 1".into());
        settings.commit.log_action = Some("/commit-log".into());
        settings.checks.retries = 1;
        c.link.send(ClientMsg::SetProjectSettings { project: p.clone(), settings: Box::new(settings) });
        next(&mut c, "settings saved", |m| matches!(m, DaemonMsg::ProjectChanged { project } if project.settings.checks.retries == 1)).await;

        c.link.send(ClientMsg::CreateCard { project: p.clone(), title: "Check me".into(), story: "Do it.".into(), request: None, id: None });
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "CardChanged", |m| matches!(m, DaemonMsg::CardChanged { .. })).await else { unreachable!() };
        let id = card.id;
        let card_dir = data.join("projects").join(&p).join("cards").join(&id);

        // The worktree, then the Worker: "starting" until its first hook.
        let choice = WorkChoice::New { source: "main".into(), branch: "feature/check-me".into(), prefix: "feature".into() };
        c.link.send(ClientMsg::StartWork { project: p.clone(), card: id.clone(), choice });
        // The worktree is made; the Worker waits for the user to start it.
        next(&mut c, "WorkDone", |m| matches!(m, DaemonMsg::WorkDone { .. })).await;
        c.link.send(ClientMsg::StartAgent { project: p.clone(), card: id.clone(), role: AgentRole::Worker, cols: 100, rows: 30 });
        let DaemonMsg::SessionStarted { info: worker } = next(&mut c, "Worker", |m| {
            matches!(m, DaemonMsg::SessionStarted { info } if info.role == Some(AgentRole::Worker))
        })
        .await
        else {
            unreachable!()
        };
        assert_eq!(worker.status, AgentStatus::Starting, "no hook yet: not working");
        wait_calls(&log, 1).await;
        // It leaves committing to Commit & log.
        let prompt = std::fs::read_to_string(data.join("daemon").join("sessions").join(&worker.id).join("prompt.md")).unwrap();
        assert!(prompt.contains("Don't commit") && prompt.contains("/commit-log"), "{prompt}");
        let mine = id.clone();
        let agent_is = move |status: AgentStatus| {
            let id = mine.clone();
            move |m: &DaemonMsg| matches!(m, DaemonMsg::CardChanged { card, .. } if card.id == id && card.agent(AgentRole::Worker).is_some_and(|a| a.status == status))
        };
        hook(&worker.id, r#"{"hook_event_name":"UserPromptSubmit","prompt":"go"}"#);
        next(&mut c, "Worker working", agent_is(AgentStatus::Working)).await;
        // A second of work, to see it on the card.
        tokio::time::sleep(Duration::from_millis(1100)).await;

        // It says it is done and its turn ends: its time is on the card, the checks run on
        // Work in Progress and fail, and the failure goes back to it once.
        c.link.send(ClientMsg::AgentEvent { session: worker.id.clone(), action: tasktrail_proto::AgentAction::Done, stamp: None });
        let DaemonMsg::AgentAnswer { ok, text } = next(&mut c, "AgentAnswer", |m| matches!(m, DaemonMsg::AgentAnswer { .. })).await else { unreachable!() };
        assert!(ok, "{text}");
        hook(&worker.id, r#"{"hook_event_name":"Stop"}"#);
        let mine = id.clone();
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "checks failed", move |m| {
            matches!(m, DaemonMsg::CardChanged { card, .. } if card.id == mine && card.checks.as_ref().is_some_and(|k| k.state == CheckState::Failed))
        })
        .await
        else {
            unreachable!()
        };
        assert!(card.worked_secs >= 1, "worked {}", card.worked_secs);
        let checks = card.checks.unwrap();
        assert!(checks.summary.contains("a.ts has an error"), "{}", checks.summary);
        assert!(std::fs::read_to_string(card_dir.join("checks.log")).unwrap().contains("$ echo lint"));
        let timeline = || std::fs::read_to_string(card_dir.join("timeline.jsonl")).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !timeline().contains("sent back to the Worker (1 of 1)") {
            assert!(Instant::now() < deadline, "{}", timeline());
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        // By hand (V), with checks that pass.
        let mut settings = view.meta.settings.clone();
        settings.checks.command = Some("exit 0".into());
        settings.commit.log_action = Some("/commit-log".into());
        c.link.send(ClientMsg::SetProjectSettings { project: p.clone(), settings: Box::new(settings) });
        next(&mut c, "settings saved", |m| matches!(m, DaemonMsg::ProjectChanged { project } if project.settings.checks.command.as_deref() == Some("exit 0"))).await;
        c.link.send(ClientMsg::RunChecks { project: p.clone(), card: id.clone() });
        let mine = id.clone();
        next(&mut c, "checks passed", move |m| {
            matches!(m, DaemonMsg::CardChanged { card, .. } if card.id == mine && card.checks.as_ref().is_some_and(|k| k.state == CheckState::Passed))
        })
        .await;
        assert!(!calls(&log).iter().any(|l| l.contains("/commit-log")), "checks run by hand don't commit");

        // A turn that passes with changes: Commit & log runs on sonnet, given the task id.
        let tree = std::path::PathBuf::from(card.workspace.as_ref().unwrap().worktree.clone());
        std::fs::write(tree.join("feature.txt"), "done\n").unwrap();
        hook(&worker.id, r#"{"hook_event_name":"UserPromptSubmit","prompt":"again"}"#);
        c.link.send(ClientMsg::AgentEvent { session: worker.id.clone(), action: tasktrail_proto::AgentAction::Done, stamp: None });
        let DaemonMsg::AgentAnswer { ok, text } = next(&mut c, "AgentAnswer", |m| matches!(m, DaemonMsg::AgentAnswer { .. })).await else { unreachable!() };
        assert!(ok, "{text}");
        hook(&worker.id, r#"{"hook_event_name":"Stop"}"#);
        let deadline = Instant::now() + Duration::from_secs(15);
        let commit_call = loop {
            if let Some(l) = calls(&log).into_iter().find(|l| l.contains("/commit-log")) {
                break l;
            }
            assert!(Instant::now() < deadline, "no Commit & log: {:?}", calls(&log));
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        assert!(commit_call.contains(&format!("/commit-log {id}")) && commit_call.contains("--model sonnet"), "{commit_call}");
        assert!(timeline().contains("Commit & log (after the Worker)"), "{}", timeline());
        // The card says the Reviewer waits for it; the run never ends (the fake waits), so
        // the Reviewer starts anyway after the wait, and the note goes.
        let deadline = Instant::now() + Duration::from_secs(40);
        while !timeline().contains("the Reviewer starts anyway") {
            assert!(Instant::now() < deadline, "the Reviewer kept waiting: {}", timeline());
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            c.link.send(ClientMsg::GetCard { project: p.clone(), card: id.clone() });
            let DaemonMsg::CardDetail { card, .. } = next(&mut c, "CardDetail", |m| matches!(m, DaemonMsg::CardDetail { .. })).await else { unreachable!() };
            let reviewer = card.agent(AgentRole::Reviewer).map(|a| a.status.clone());
            if reviewer.is_some() && card.waits.is_none() {
                break;
            }
            assert!(Instant::now() < deadline, "no Reviewer or the note stays: {reviewer:?} {:?}", card.waits);
            tokio::time::sleep(Duration::from_millis(200)).await;
        }

        // Commit & log commits and its turn ends: nothing is left to commit, so its session
        // closes and the card stops saying it commits.
        c.link.send(ClientMsg::ListSessions);
        let DaemonMsg::Sessions { list } = next(&mut c, "Sessions", |m| matches!(m, DaemonMsg::Sessions { .. })).await else { unreachable!() };
        let run = list.iter().find(|s| tasktrail_proto::is_commit_session(s) && s.status.is_running()).expect("the Commit & log run").id.clone();
        git(&tree, &["add", "."]);
        git(&tree, &["commit", "-q", "-m", "feature"]);
        hook(&run, r#"{"hook_event_name":"Stop"}"#);
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            c.link.send(ClientMsg::ListSessions);
            let DaemonMsg::Sessions { list } = next(&mut c, "Sessions", |m| matches!(m, DaemonMsg::Sessions { .. })).await else { unreachable!() };
            if list.iter().find(|s| s.id == run).is_some_and(|s| !s.status.is_running()) {
                break;
            }
            assert!(Instant::now() < deadline, "the finished Commit & log run keeps running");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }

        // The worktree folder goes away: the card says so, and w makes it again.
        // On Ready to merge no agent works (PLAN.md 27), so none starts and remakes the
        // folder meanwhile (the Reviewer would, once Commit & log ends).
        c.link.send(ClientMsg::MoveCard { project: p.clone(), card: id.clone(), board: "ready".into(), index: None });
        let mine = id.clone();
        next(&mut c, "card on Ready to merge", move |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.id == mine && card.home_board == "ready")).await;
        // Every session in the worktree stops first (Windows keeps a folder in use). Some
        // are stopping already (the Reviewer, as the card left Review): ask until none runs.
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            c.link.send(ClientMsg::ListSessions);
            let DaemonMsg::Sessions { list } = next(&mut c, "Sessions", |m| matches!(m, DaemonMsg::Sessions { .. })).await else { unreachable!() };
            let running: Vec<_> = list.iter().filter(|s| s.card.as_deref() == Some(id.as_str()) && s.status.is_running()).map(|s| s.id.clone()).collect();
            if running.is_empty() {
                break;
            }
            assert!(Instant::now() < deadline, "sessions still run: {running:?}");
            for sid in running {
                c.link.send(ClientMsg::KillSession { session: sid });
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        let deadline = Instant::now() + Duration::from_secs(20);
        while tree.exists() {
            let _ = std::fs::remove_dir_all(&tree);
            assert!(Instant::now() < deadline, "the worktree folder stays locked");
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        // The checks refuse to run, and the card says the folder is gone (the folder watcher
        // would too, on its own time: it looks once a minute).
        c.link.send(ClientMsg::RunChecks { project: p.clone(), card: id.clone() });
        let DaemonMsg::Error { message } = next(&mut c, "error: folder gone", |m| matches!(m, DaemonMsg::Error { .. })).await else { unreachable!() };
        assert!(message.contains("is gone") && message.contains("w makes it again"), "{message}");
        c.link.send(ClientMsg::GetCard { project: p.clone(), card: id.clone() });
        let DaemonMsg::CardDetail { card: flagged, .. } = next(&mut c, "CardDetail", |m| matches!(m, DaemonMsg::CardDetail { .. })).await else { unreachable!() };
        assert!(flagged.workspace.as_ref().is_some_and(|w| w.missing), "missing not flagged");
        // Starting the Worker makes it again from the branch by itself, then the Worker runs.
        c.link.send(ClientMsg::StartAgent { project: p.clone(), card: id.clone(), role: AgentRole::Worker, cols: 80, rows: 24 });
        let DaemonMsg::Notice { text } = next(&mut c, "remaking notice", |m| matches!(m, DaemonMsg::Notice { text } if text.contains("making it again"))).await else { unreachable!() };
        assert!(text.contains("the Worker starts after"), "{text}");
        next(&mut c, "WorkDone", |m| matches!(m, DaemonMsg::WorkDone { .. })).await;
        assert!(tree.join("README.md").exists(), "made again from the branch");
        assert!(timeline().contains("made again from the task branch"));
        let mine = id.clone();
        next(&mut c, "Worker started", move |m| matches!(m, DaemonMsg::SessionStarted { info } if info.card.as_deref() == Some(mine.as_str()) && info.role == Some(AgentRole::Worker))).await;
        c.link.send(ClientMsg::GetCard { project: p.clone(), card: id.clone() });
        let DaemonMsg::CardDetail { card, .. } = next(&mut c, "CardDetail", |m| matches!(m, DaemonMsg::CardDetail { .. })).await else { unreachable!() };
        assert!(!card.workspace.unwrap().missing);
        // Quick start remembers the choices made.
        c.link.send(ClientMsg::OpenProject { path: repo.display().to_string() });
        let DaemonMsg::ProjectOpened { project } = next(&mut c, "ProjectOpened", |m| matches!(m, DaemonMsg::ProjectOpened { .. })).await else { unreachable!() };
        assert_eq!((project.meta.last_prefix.as_deref(), project.meta.last_source.as_deref()), (Some("feature"), Some("main")));
    });

    drop(rt);
    drop(_daemon);
    for _ in 0..20 {
        if std::fs::remove_dir_all(&root).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

//! What a killed daemon must not lose, end to end: a verdict given before its turn ended,
//! checks that were running, and the Reviewer's findings on their way to the Worker. The
//! card still goes from the Worker through its checks to Review and back by itself. Also
//! what an approval needs: this round's review, with an approving verdict.
//!
//! The CLI is a fake script (`TASKTRAIL_CLAUDE`) that waits.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use tasktrail_client::conn::{self, Connected};
use tasktrail_core::model::{CardMeta, CheckState};
use tasktrail_proto::{AgentAction, AgentRole, ClientKind, ClientMsg, DaemonMsg};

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
        std::fs::write(&path, "@echo off\r\nif \"%~1\"==\"--version\" (echo 2.1.355 & exit /b 0)\r\nif \"%~1\"==\"--help\" exit /b 0\r\necho %* > \"%FAKE_OUT%\\args-%RANDOM%%RANDOM%.txt\"\r\nping -n 90 127.0.0.1 >nul\r\n").unwrap();
        path
    } else {
        let path = root.join(format!("{name}.sh"));
        std::fs::write(&path, "#!/bin/sh\n[ \"$1\" = --version ] && echo 2.1.355 && exit 0\n[ \"$1\" = --help ] && exit 0\nprintf '%s\\n' \"$@\" > \"$FAKE_OUT/args-$$.txt\"\ncat > \"$FAKE_OUT/in-$$.txt\"\n").unwrap();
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

/// Kills the daemon, once what it wrote is on disk, and starts another on the same data.
async fn restart(old: Daemon, repo: &Path) -> (Daemon, Connected) {
    tokio::time::sleep(Duration::from_millis(500)).await;
    drop(old);
    let new = daemon();
    let mut c = connect().await;
    c.link.send(ClientMsg::OpenProject { path: repo.display().to_string() });
    next(&mut c, "ProjectOpened", |m| matches!(m, DaemonMsg::ProjectOpened { .. })).await;
    (new, c)
}

/// The card's running session of a role.
async fn session_of(c: &mut Connected, role: AgentRole) -> String {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        c.link.send(ClientMsg::ListSessions);
        let DaemonMsg::Sessions { list } = next(c, "Sessions", |m| matches!(m, DaemonMsg::Sessions { .. })).await else { unreachable!() };
        if let Some(s) = list.iter().find(|s| s.role == Some(role) && s.status.is_running()) {
            return s.id.clone();
        }
        assert!(Instant::now() < deadline, "no {role:?} runs: {list:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// `tasktrail agent …` in a session, and the answer.
async fn say(c: &mut Connected, session: &str, action: AgentAction) -> (bool, String) {
    c.link.send(ClientMsg::AgentEvent { session: session.into(), action, stamp: None });
    match next(c, "AgentAnswer", |m| matches!(m, DaemonMsg::AgentAnswer { .. })).await {
        DaemonMsg::AgentAnswer { ok, text } => (ok, text),
        _ => unreachable!(),
    }
}

#[test]
fn a_killed_daemon_loses_no_step_of_the_workflow() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-restart-{tag}"));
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
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-restart-{tag}.sock"));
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

    let d = daemon();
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
        // Long enough to kill the daemon while they run.
        settings.checks.command = Some(if cfg!(windows) { "ping -n 5 127.0.0.1 >nul" } else { "sleep 4" }.into());
        c.link.send(ClientMsg::SetProjectSettings { project: p.clone(), settings: Box::new(settings) });
        next(&mut c, "settings saved", |m| matches!(m, DaemonMsg::ProjectChanged { project } if project.settings.checks.command.is_some())).await;
        c.link.send(ClientMsg::CreateCard { project: p.clone(), title: "Export invoices".into(), story: "As CSV.".into(), request: None, id: None });
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "CardChanged", |m| matches!(m, DaemonMsg::CardChanged { .. })).await else { unreachable!() };
        let id = card.id;
        let dir = data.join("projects").join(&p).join("cards").join(&id);

        // Planned, then the Worker starts; it is told where the Planner's conversation is.
        c.link.send(ClientMsg::StartAgent { project: p.clone(), card: id.clone(), role: AgentRole::Planner, cols: 100, rows: 30 });
        let planner = session_of(&mut c, AgentRole::Planner).await;
        std::fs::write(dir.join("plan.md"), "1. Add the export\n").unwrap();
        assert!(say(&mut c, &planner, AgentAction::Done).await.0);
        hook(&planner, r#"{"hook_event_name":"Stop"}"#);
        card_when(&mut c, &p, &id, "the plan is ready", |m| m.waits.is_some() && m.plan_seen.is_some() && m.verdict.is_none()).await;
        c.link.send(ClientMsg::StartAgent { project: p.clone(), card: id.clone(), role: AgentRole::Worker, cols: 100, rows: 30 });
        let worker = session_of(&mut c, AgentRole::Worker).await;
        let prompt = prompt_of(&data, &out, &worker, "You are the Worker").await;
        assert!(prompt.contains(&format!("context {id} --role planner")), "{prompt}");

        // The Worker is done, but the daemon dies before its turn ends: the next one
        // carries it out, and dies while the checks run; the one after runs them again.
        let card = card_when(&mut c, &p, &id, "a worktree", |m| m.workspace.is_some()).await;
        let tree = PathBuf::from(&card.workspace.unwrap().worktree);
        std::fs::write(tree.join("export.txt"), "csv\n").unwrap();
        git(&tree, &["add", "."]);
        git(&tree, &["commit", "-q", "-m", "export"]);
        let (ok, text) = say(&mut c, &worker, AgentAction::Done).await;
        assert!(ok, "{text}");
        let (d, mut c) = restart(d, &repo).await;
        let card = card_when(&mut c, &p, &id, "the checks run", |m| m.checks.as_ref().is_some_and(|k| k.state == CheckState::Running)).await;
        assert!(card.verdict.is_none() && card.home_board == "wip", "{card:?}");
        let (d, mut c) = restart(d, &repo).await;
        let card = card_when(&mut c, &p, &id, "it goes to Review", |m| m.home_board == "review").await;
        let checks = card.checks.unwrap();
        assert!(checks.state == CheckState::Passed && checks.fingerprint.is_some() && checks.command.is_some(), "{checks:?}");

        // The Reviewer starts by itself. What doesn't approve: no review, one that asks for
        // changes, one from before the card came to Review.
        let reviewer = session_of(&mut c, AgentRole::Reviewer).await;
        let review = dir.join("review.md");
        assert!(say(&mut c, &reviewer, AgentAction::Approve).await.1.contains("no review yet"));
        std::fs::write(&review, "Verdict: changes needed\n\n- The header row is missing.\n").unwrap();
        let (ok, text) = say(&mut c, &reviewer, AgentAction::Approve).await;
        assert!(!ok && text.contains("changes needed"), "{text}");
        std::fs::write(&review, "Verdict: approve\n").unwrap();
        let old = std::time::SystemTime::now() - Duration::from_secs(3600);
        std::fs::File::options().write(true).open(&review).unwrap().set_modified(old).unwrap();
        let (ok, text) = say(&mut c, &reviewer, AgentAction::Approve).await;
        assert!(!ok && text.contains("earlier round"), "{text}");

        // It sends the card back, and the daemon dies before the turn ends: the findings
        // still reach the Worker, once.
        let findings = "Verdict: changes needed\n\n- The header row is missing.\n".to_string();
        let (ok, text) = say(&mut c, &reviewer, AgentAction::SendBack { to: "wip".into(), findings: Some(findings) }).await;
        assert!(ok, "{text}");
        let (d, mut c) = restart(d, &repo).await;
        let worker = session_of(&mut c, AgentRole::Worker).await;
        let card = card_when(&mut c, &p, &id, "the findings were given", |m| m.home_board == "wip" && m.next_steps.is_empty()).await;
        assert_eq!(card.review_rounds, 1);
        let shown = Command::new(exe("tasktrail")).args(["channel", &id, "--only", "findings", "--project", &p]).output().unwrap();
        assert!(String::from_utf8_lossy(&shown.stdout).contains("header row"), "{shown:?}");
        let prompt = prompt_of(&data, &out, &worker, "sent").await;
        assert!(prompt.contains("back to you") && prompt.contains("channel --only findings"), "{prompt}");
        drop(d);
    });
    let _ = std::fs::remove_dir_all(&root);
}

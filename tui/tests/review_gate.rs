//! The review gate, end to end: nothing reaches Ready to merge without a passed test phase
//! on exactly the code that moves on, and with it the card still goes there by itself.
//!
//! The CLI is a fake script (`TASKTRAIL_CLAUDE`) that waits.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use tasktrail_client::conn::{self, Connected};
use tasktrail_core::model::{CardMeta, CheckState};
use tasktrail_core::review::{self, Phase, TestResult};
use tasktrail_core::rules;
use tasktrail_core::settings::{ProjectSettings, ReviewGate};
use tasktrail_proto::{AgentAction, AgentRole, ClientKind, ClientMsg, DaemonMsg, WorkChoice};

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

const GOOD: &str = "Verdict: approve\n\nFine.\n\n```tasktrail-review\n{\"criteria\":[{\"text\":\"Exports CSV\",\"result\":\"passed\",\"evidence\":\"ran it\",\"command\":\"exit 0\"}],\"findings\":[],\"verdict\":\"approve\"}\n```\n";

fn tested(result: TestResult, why: &str) -> AgentAction {
    AgentAction::Tested { result, why: why.into() }
}

const STOP: &str = r#"{"hook_event_name":"Stop"}"#;

/// Saves the project's settings, and waits until the daemon has them.
async fn save(c: &mut Connected, p: &str, settings: &ProjectSettings) {
    c.link.send(ClientMsg::SetProjectSettings { project: p.into(), settings: Box::new(settings.clone()) });
    next(c, "settings saved", |m| matches!(m, DaemonMsg::ProjectChanged { project } if project.settings == *settings)).await;
}

/// The Worker commits a file, says it is done, and the card comes to Review.
async fn work(c: &mut Connected, p: &str, id: &str, tree: &Path, file: &str) -> String {
    let worker = session_of(c, AgentRole::Worker).await;
    std::fs::write(tree.join(file), "x\n").unwrap();
    git(tree, &["add", "."]);
    git(tree, &["commit", "-q", "-m", file]);
    let (ok, text) = say(c, &worker, AgentAction::Done).await;
    assert!(ok, "{text}");
    hook(&worker, STOP);
    card_when(c, p, id, "it comes to Review", |m| m.home_board == "review").await;
    session_of(c, AgentRole::Reviewer).await
}

#[test]
fn only_tested_code_reaches_ready_to_merge() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-gate-{tag}"));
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
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-gate-{tag}.sock"));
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
        settings.checks.command = Some("exit 0".into());
        c.link.send(ClientMsg::SetProjectSettings { project: p.clone(), settings: Box::new(settings.clone()) });
        next(&mut c, "settings saved", |m| matches!(m, DaemonMsg::ProjectChanged { project } if project.settings.checks.command.is_some())).await;
        c.link.send(ClientMsg::CreateCard { project: p.clone(), title: "Export invoices".into(), story: "As CSV.".into(), request: None, id: None });
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "CardChanged", |m| matches!(m, DaemonMsg::CardChanged { .. })).await else { unreachable!() };
        let id = card.id;
        let dir = data.join("projects").join(&p).join("cards").join(&id);

        let guard = |session: &str| std::fs::read_to_string(data.join("daemon").join("sessions").join(session).join("guard.json")).unwrap();
        let timeline = || std::fs::read_to_string(dir.join("timeline.jsonl")).unwrap();
        let review = dir.join("review.md");
        c.link.send(ClientMsg::StartWork { project: p.clone(), card: id.clone(), choice: WorkChoice::New { source: "main".into(), branch: "feature/export".into(), prefix: "feature".into() } });
        next(&mut c, "WorkDone", |m| matches!(m, DaemonMsg::WorkDone { .. })).await;
        c.link.send(ClientMsg::StartAgent { project: p.clone(), card: id.clone(), role: AgentRole::Worker, cols: 100, rows: 30 });
        let tree = PathBuf::from(&card_when(&mut c, &p, &id, "a worktree", |m| m.workspace.is_some()).await.workspace.unwrap().worktree);

        // Round 1. The prompt names the files, not the diff, and the guard holds it back.
        let reviewer = work(&mut c, &p, &id, &tree, "export.txt").await;
        let prompt = prompt_of(&data, &out, &reviewer, "You are the Reviewer").await;
        assert!(prompt.contains("export.txt") && prompt.contains("agent tested --result passed") && !prompt.contains("main...HEAD"), "{prompt}");
        assert!(guard(&reviewer).contains("test first"));
        // A finished review isn't enough without testing.
        let send = |text: &str| AgentAction::Send { text: text.into(), add: false };
        assert!(say(&mut c, &reviewer, send(GOOD)).await.0);
        let (ok, text) = say(&mut c, &reviewer, AgentAction::Approve).await;
        assert!(!ok && text.contains("testing isn't recorded"), "{text}");
        assert!(!say(&mut c, &reviewer, send(" \n")).await.0, "an empty review isn't one");
        // It can't test: the card waits for the user.
        assert!(!say(&mut c, &reviewer, tested(TestResult::Blocked, " ")).await.0, "it says why");
        assert!(say(&mut c, &reviewer, tested(TestResult::Blocked, "no login")).await.0);
        hook(&reviewer, STOP);
        card_when(&mut c, &p, &id, "blocked", |m| m.waits.as_deref().is_some_and(|w| w.contains("no login"))).await;
        // Passed: the answer has the diff and the form, and the guard lets the diff through.
        hook(&reviewer, r#"{"hook_event_name":"UserPromptSubmit","prompt":"logged in"}"#);
        let (ok, text) = say(&mut c, &reviewer, tested(TestResult::Passed, "")).await;
        assert!(ok && text.contains("...HEAD") && text.contains("```tasktrail-review"), "{text}");
        assert!(!guard(&reviewer).contains("test first"));
        // A review without its block is refused, with the form.
        std::fs::write(&review, "Verdict: approve\n").unwrap();
        let (ok, text) = say(&mut c, &reviewer, AgentAction::Approve).await;
        assert!(!ok && text.contains("no ```tasktrail-review``` block") && text.contains("\"criteria\""), "{text}");

        // The checks changed since the Worker's: they run once more before the card moves,
        // and a failure goes back to the Worker.
        std::fs::write(&review, GOOD).unwrap();
        settings.checks.command = Some("echo broken here&& exit 3".into());
        save(&mut c, &p, &settings).await;
        let (ok, text) = say(&mut c, &reviewer, AgentAction::Approve).await;
        assert!(ok && text.contains("runs the project's checks"), "{text}");
        hook(&reviewer, STOP);
        card_when(&mut c, &p, &id, "back to the Worker", |m| m.home_board == "wip" && m.review_rounds == 1).await;
        assert!(std::fs::read_to_string(dir.join("findings.json")).unwrap().contains("broken here"));
        settings.checks.command = Some("exit 0".into());
        save(&mut c, &p, &settings).await;

        // Round 2 starts at testing. A file nobody committed, made after the tests.
        let worker = session_of(&mut c, AgentRole::Worker).await;
        let (ok, text) = say(&mut c, &worker, send("what I did")).await;
        assert!(!ok && text.contains("nothing to send"), "only what a role hands over goes on the channel: {text}");
        let reviewer = work(&mut c, &p, &id, &tree, "header.txt").await;
        assert!(guard(&reviewer).contains("test first"), "each round tests first");
        assert!(say(&mut c, &reviewer, send(GOOD)).await.0);
        assert!(say(&mut c, &reviewer, tested(TestResult::Passed, "")).await.0);
        std::fs::write(tree.join("left.txt"), "x").unwrap();
        let (ok, text) = say(&mut c, &reviewer, AgentAction::Approve).await;
        assert!(!ok && text.contains("changed after you tested") && text.contains("left.txt"), "{text}");
        assert!(guard(&reviewer).contains("test first"), "back at testing");
        std::fs::remove_file(tree.join("left.txt")).unwrap();

        // The code changes between the approval and the turn's end: the card stays, and
        // the Reviewer is told.
        assert!(say(&mut c, &reviewer, tested(TestResult::Passed, "")).await.0);
        // The review and the verdict in one command, through the shells agents have.
        std::fs::remove_file(&review).unwrap();
        let program = exe("tasktrail").display().to_string().replace('\\', "/");
        // Windows may find WSL's bash first; the agents use Git's.
        let git_home = Command::new("git").arg("--exec-path").output().unwrap();
        let bash = PathBuf::from(String::from_utf8_lossy(&git_home.stdout).trim()).join("../../../bin/bash.exe");
        let bash = if cfg!(windows) { bash.display().to_string() } else { "bash".to_string() };
        let mut shells = vec![(bash, vec!["-c".to_string(), format!("\"{program}\" agent approve --review - <<'TTEND'\n{GOOD}TTEND")])];
        if cfg!(windows) {
            shells.push(("powershell".to_string(), vec!["-NoProfile".into(), "-Command".into(), format!("@'\n{GOOD}\n'@ | & '{program}' agent approve --review -")]));
        }
        for (shell, args) in shells {
            let (session, program) = (reviewer.clone(), shell.clone());
            let out = tokio::task::spawn_blocking(move || Command::new(program).args(args).env("TASKTRAIL_SESSION", session).output().unwrap()).await.unwrap();
            let text = String::from_utf8_lossy(&out.stdout).to_string();
            assert!(out.status.success() && text.contains("Noted") && !text.contains("checks"), "{shell}: {out:?}");
            assert!(!text.contains("on the card's channel"), "one answer, to the verdict: {text}");
            assert_eq!(tasktrail_core::channel::latest(&dir, tasktrail_core::channel::Topic::Review).unwrap().0.trim(), GOOD.trim(), "{shell}");
        }
        std::fs::write(tree.join("late.txt"), "x").unwrap();
        git(&tree, &["add", "."]);
        git(&tree, &["commit", "-q", "-m", "late"]);
        hook(&reviewer, STOP);
        let card = card_when(&mut c, &p, &id, "the approval doesn't hold", |m| m.verdict.is_none() && m.review.as_ref().is_some_and(|r| r.again == 1)).await;
        assert_eq!((card.home_board.as_str(), card.review.unwrap().phase), ("review", Phase::Testing));
        assert!(timeline().contains("the card didn't move on"), "{}", timeline());

        // Tested again and approved; the daemon dies before the turn ends. The next one
        // runs the checks on the new code and moves the card on by itself.
        assert!(say(&mut c, &reviewer, tested(TestResult::Passed, "")).await.0);
        let (ok, text) = say(&mut c, &reviewer, AgentAction::Approve).await;
        assert!(ok && text.contains("runs the project's checks"), "{text}");
        let (d, mut c) = restart(d, &repo).await;
        let card = card_when(&mut c, &p, &id, "ready to merge", |m| m.home_board == "ready").await;
        assert_eq!(review::status_line(&card).as_deref(), Some("tested and approved"));
        assert_eq!(card.checks.unwrap().state, CheckState::Passed);
        let kept = std::fs::read_to_string(dir.join("reviews").join("2.json")).unwrap();
        assert!(kept.contains("Exports CSV") && kept.contains("\"verified\"") && kept.contains("\"round\": 2"), "{kept}");

        // A commit after the approval shows on the card.
        std::fs::write(tree.join("after.txt"), "x").unwrap();
        git(&tree, &["add", "."]);
        git(&tree, &["commit", "-q", "-m", "after"]);
        let card = card_when(&mut c, &p, &id, "changed since review", |m| m.review.as_ref().is_some_and(|r| r.changed)).await;
        assert_eq!(review::warning(&card), Some("changed since review"));

        // An agent of the user's works after Review. It changes the code: the card goes
        // back to Review by itself; once that code is approved too, it goes on.
        let docs = AgentRole::custom("Docs");
        let mut own = rules::RulesFile::default();
        own.agents.push(rules::CustomAgent::new("Docs", "review"));
        c.link.send(ClientMsg::SetRules { project: Some(p.clone()), rules: Box::new(own) });
        next(&mut c, "its board", |m| matches!(m, DaemonMsg::BoardsChanged { boards, .. } if boards.iter().any(|b| b.name == "Docs"))).await;
        c.link.send(ClientMsg::MoveCard { project: p.clone(), card: id.clone(), board: "wip".into(), index: None });
        let reviewer = work(&mut c, &p, &id, &tree, "more.txt").await;
        std::fs::write(&review, GOOD).unwrap();
        assert!(say(&mut c, &reviewer, tested(TestResult::Passed, "")).await.0);
        assert!(say(&mut c, &reviewer, AgentAction::Approve).await.0);
        hook(&reviewer, STOP);
        card_when(&mut c, &p, &id, "on to Docs", |m| m.home_board == docs.board()).await;
        let writer = session_of(&mut c, docs).await;
        std::fs::write(tree.join("docs.md"), "x").unwrap();
        git(&tree, &["add", "."]);
        git(&tree, &["commit", "-q", "-m", "docs"]);
        assert!(say(&mut c, &writer, AgentAction::Done).await.0);
        hook(&writer, STOP);
        card_when(&mut c, &p, &id, "back to Review", |m| m.home_board == "review" && m.review_rounds == 1).await;
        let reviewer = session_of(&mut c, AgentRole::Reviewer).await;
        std::fs::write(&review, GOOD).unwrap();
        assert!(say(&mut c, &reviewer, tested(TestResult::Passed, "")).await.0);
        assert!(say(&mut c, &reviewer, AgentAction::Approve).await.0);
        hook(&reviewer, STOP);
        card_when(&mut c, &p, &id, "on to Docs again", |m| m.home_board == docs.board()).await;
        let writer = session_of(&mut c, docs).await;
        assert!(say(&mut c, &writer, AgentAction::Done).await.0);
        hook(&writer, STOP);
        card_when(&mut c, &p, &id, "ready again", |m| m.home_board == "ready").await;

        // On warn, a review of this round that approves is enough; the timeline says what
        // was missing. Failed tests still go back with their findings.
        // The task's own choice wins over the project's, either way.
        settings.review_gate = ReviewGate::Warn;
        save(&mut c, &p, &settings).await;
        c.link.send(ClientMsg::SetCardGate { project: p.clone(), card: id.clone(), gate: Some(ReviewGate::Enforce) });
        c.link.send(ClientMsg::MoveCard { project: p.clone(), card: id.clone(), board: "wip".into(), index: None });
        let reviewer = work(&mut c, &p, &id, &tree, "warn.txt").await;
        let (ok, text) = say(&mut c, &reviewer, tested(TestResult::Failed, "")).await;
        assert!(ok && text.contains("Don't review the code this round") && text.contains("send-back"), "{text}");
        assert!(say(&mut c, &reviewer, AgentAction::SendBack { to: "wip".into(), findings: Some("The total is wrong.".into()) }).await.0);
        hook(&reviewer, STOP);
        card_when(&mut c, &p, &id, "sent back", |m| m.home_board == "wip").await;
        let last = std::fs::read_dir(dir.join("reviews")).unwrap().count();
        let kept = std::fs::read_to_string(dir.join("reviews").join(format!("{last}.json"))).unwrap();
        assert!(kept.contains("The total is wrong.") && kept.contains("\"testing\": \"failed\""), "a review without a block is one finding: {kept}");
        let reviewer = work(&mut c, &p, &id, &tree, "fixed.txt").await;
        std::fs::write(&review, "Verdict: approve\n").unwrap();
        let (ok, text) = say(&mut c, &reviewer, AgentAction::Approve).await;
        assert!(!ok && text.contains("testing isn't recorded"), "{text}");
        assert!(guard(&reviewer).contains("test first"));
        settings.review_gate = ReviewGate::Enforce;
        save(&mut c, &p, &settings).await;
        c.link.send(ClientMsg::SetCardGate { project: p.clone(), card: id.clone(), gate: Some(ReviewGate::Warn) });
        card_when(&mut c, &p, &id, "its own gate", |m| m.review_gate == Some(ReviewGate::Warn)).await;
        assert!(!guard(&reviewer).contains("test first"), "it counts at once, for the running Reviewer too");
        assert!(say(&mut c, &reviewer, AgentAction::Approve).await.0);
        hook(&reviewer, STOP);
        card_when(&mut c, &p, &id, "on to Docs with a warning", |m| m.home_board == docs.board()).await;
        assert!(timeline().contains("review gate on warn, although testing isn't recorded"), "{}", timeline());
        drop(d);
    });
    let _ = std::fs::remove_dir_all(&root);
}

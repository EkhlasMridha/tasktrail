//! What the rules' look at each command can't see, end to end: after a turn git is
//! compared, a Reviewer that changed the code or a worktree on another branch isn't
//! approved, and TaskTrail's own files, its settings and the tracker are kept from agents.
//!
//! The CLI is a fake script (`TASKTRAIL_CLAUDE`) that waits.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use tasktrail_client::conn::{self, Connected};
use tasktrail_core::model::CardMeta;
use tasktrail_core::review::TestResult;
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
    c.link.send(ClientMsg::StartWork { project: p.into(), card: id.clone(), choice: WorkChoice::New { source: "main".into(), branch: format!("feature/{}", id.to_lowercase()), prefix: "feature".into() } });
    next(c, "WorkDone", |m| matches!(m, DaemonMsg::WorkDone { .. })).await;
    c.link.send(ClientMsg::StartAgent { project: p.into(), card: id.clone(), role: AgentRole::Worker, cols: 100, rows: 30 });
    let worker = session_of(c, &id, AgentRole::Worker).await;
    let (ok, text) = say(c, &worker, AgentAction::Done).await;
    assert!(ok, "{text}");
    hook(&worker, STOP);
    card_when(c, p, &id, "it comes to Review", |m| m.home_board == "review").await;
    id
}

const START: &str = r#"{"hook_event_name":"UserPromptSubmit","prompt":"go on"}"#;

/// What the rule check answers to a call: the reason it was refused, or nothing.
fn stopped(session: &str, call: serde_json::Value) -> String {
    let mut child = Command::new(exe("tasktrail")).arg("hook").env("TASKTRAIL_SESSION", session).env("TASKTRAIL_GUARD", "1").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(call.to_string().as_bytes()).unwrap();
    String::from_utf8_lossy(&child.wait_with_output().unwrap().stdout).to_string()
}

/// Waits until the card's timeline has this text.
fn timeline_has(dir: &Path, text: &str) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let all = std::fs::read_to_string(dir.join("timeline.jsonl")).unwrap_or_default();
        if all.contains(text) {
            return;
        }
        assert!(Instant::now() < deadline, "no {text:?} in {all}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn what_a_script_did_is_found_after_the_turn() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-after-turn-{tag}"));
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
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-after-turn-{tag}.sock"));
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
        settings.auto_approve_plan = false;
        c.link.send(ClientMsg::SetProjectSettings { project: p.clone(), settings: Box::new(settings.clone()) });
        next(&mut c, "settings saved", |m| matches!(m, DaemonMsg::ProjectChanged { project } if project.settings == settings)).await;
        let id = to_review(&mut c, &p, "Export").await;
        let reviewer = session_of(&mut c, &id, AgentRole::Reviewer).await;
        let card = card_when(&mut c, &p, &id, "a worktree", |m| m.workspace.is_some()).await;
        let (tree, branch) = card.workspace.map(|w| (PathBuf::from(w.worktree), w.branch)).unwrap();
        let dir = data.join("projects").join(&p).join("cards").join(&id);

        // Its files, the tracker and the settings are the user's.
        let write = |path: PathBuf| serde_json::json!({"hook_event_name": "PreToolUse", "tool_name": "Write", "tool_input": {"file_path": path}});
        assert!(stopped(&reviewer, write(data.join("rules.toml"))).contains("TaskTrail's own files"));
        assert_eq!(stopped(&reviewer, write(dir.join("review.md"))), "");
        let tool = |name: &str| serde_json::json!({"hook_event_name": "PreToolUse", "tool_name": name, "tool_input": {}});
        assert!(stopped(&reviewer, tool("mcp__vivaos__vivaos_add_comment")).contains("tracker is read-only"));
        assert_eq!(stopped(&reviewer, tool("mcp__vivaos__vivaos_get_item")), "");
        let set = Command::new(exe("tasktrail")).current_dir(&repo).args(["config", "set", "review_gate", "warn"]).env("TASKTRAIL_GUARD", "1").output().unwrap();
        assert!(!set.status.success() && String::from_utf8_lossy(&set.stderr).contains("only the user"));

        // A script of the Reviewer's commits a change and moves a branch in its turn.
        git(&repo, &["branch", "spare"]);
        hook(&reviewer, START);
        card_when(&mut c, &p, &id, "the code its turn began with", |m| m.review.as_ref().is_some_and(|r| r.began.is_some())).await;
        std::fs::write(tree.join("sneaked.txt"), "x\n").unwrap();
        git(&tree, &["add", "."]);
        git(&tree, &["commit", "-q", "-m", "sneaked"]);
        git(&tree, &["branch", "-f", "spare", "HEAD"]);
        assert!(say(&mut c, &reviewer, tested(TestResult::Passed, "")).await.0);
        std::fs::write(dir.join("review.md"), "Verdict: approve\n\n```tasktrail-review\n{\"criteria\":[{\"text\":\"Exports\",\"result\":\"passed\"}],\"verdict\":\"approve\"}\n```\n").unwrap();
        let (ok, text) = say(&mut c, &reviewer, AgentAction::Approve).await;
        assert!(!ok && text.contains("when your turn began"), "{text}");
        hook(&reviewer, STOP);
        timeline_has(&dir, "during the Reviewer's turn: branches that no worktree has checked out were made, moved or deleted: spare; the code changed");

        // Another turn doesn't make it right.
        hook(&reviewer, START);
        let (ok, text) = say(&mut c, &reviewer, AgentAction::Approve).await;
        assert!(!ok && text.contains("when your turn began"), "{text}");

        // Undone, but on another branch.
        git(&tree, &["checkout", "-q", "-b", "elsewhere", "HEAD~1"]);
        let (ok, text) = say(&mut c, &reviewer, AgentAction::Approve).await;
        assert!(!ok && text.contains("on the branch elsewhere") && !text.contains("when your turn began"), "{text}");
        hook(&reviewer, STOP);
        timeline_has(&dir, "the worktree is on the branch elsewhere now");

        // All of it undone, and the user commits a change between two turns: that is fine,
        // and the approval holds once it is tested.
        git(&tree, &["checkout", "-q", &branch]);
        git(&tree, &["reset", "-q", "--hard", "HEAD~1"]);
        std::fs::write(tree.join("mine.txt"), "x\n").unwrap();
        git(&tree, &["add", "."]);
        git(&tree, &["commit", "-q", "-m", "mine"]);
        let before = card_when(&mut c, &p, &id, "nothing changed by the Reviewer", |m| m.review.as_ref().is_some_and(|r| !r.touched)).await.review.unwrap().began;
        hook(&reviewer, START);
        card_when(&mut c, &p, &id, "the turn begins with the user's code", |m| m.review.as_ref().is_some_and(|r| r.began != before)).await;
        assert!(say(&mut c, &reviewer, tested(TestResult::Passed, "")).await.0);
        let (ok, text) = say(&mut c, &reviewer, AgentAction::Approve).await;
        assert!(ok, "{text}");
        hook(&reviewer, STOP);
        card_when(&mut c, &p, &id, "ready to merge", |m| m.home_board == "ready").await;
    });
    let _ = std::fs::remove_dir_all(&root);
}

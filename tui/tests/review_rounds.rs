//! A card's findings over its review rounds, end to end: they keep their ids, the Worker
//! gets only the open ones, results stay while their files don't change, and a finding
//! that two tries didn't fix waits for the user. Each round starts by itself: a resumed
//! agent's conversation begins with its next step, a running one gets it typed in.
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
        std::fs::write(&path, "@echo off\r\nif \"%~1\"==\"--version\" (echo 2.1.355 & exit /b 0)\r\nif \"%~1\"==\"--help\" exit /b 0\r\nif \"%~1\"==\"-p\" goto ask\r\necho %* > \"%FAKE_OUT%\\args-%RANDOM%%RANDOM%.txt\"\r\nset \"IN=%FAKE_OUT%\\in-%RANDOM%%RANDOM%.txt\"\r\npowershell -NoProfile -Command \"while ($null -ne ($l = [Console]::In.ReadLine())) { Add-Content -Encoding UTF8 -Path $env:IN -Value $l }\"\r\nexit /b 0\r\n:ask\r\necho %* > \"%FAKE_OUT%\\ask-args.txt\"\r\nfindstr \"^\" > \"%FAKE_OUT%\\ask-in.txt\"\r\necho {\"result\":\"The sum leaves out the tax\",\"usage\":{\"input_tokens\":1200,\"output_tokens\":7}}\r\n").unwrap();
        path
    } else {
        let path = root.join(format!("{name}.sh"));
        std::fs::write(&path, "#!/bin/sh\n[ \"$1\" = --version ] && echo 2.1.355 && exit 0\n[ \"$1\" = --help ] && exit 0\n[ \"$1\" = -p ] && echo \"$@\" > \"$FAKE_OUT/ask-args.txt\" && cat > \"$FAKE_OUT/ask-in.txt\" && echo '{\"result\":\"The sum leaves out the tax\",\"usage\":{\"input_tokens\":1200,\"output_tokens\":7}}' && exit 0\nprintf '%s\\n' \"$@\" > \"$FAKE_OUT/args-$$.txt\"\ncat > \"$FAKE_OUT/in-$$.txt\"\n").unwrap();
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

/// A file in `dir` whose name starts with `prefix` and whose text has all of `parts`.
async fn file_with(dir: &Path, prefix: &str, parts: &[&str]) -> String {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let texts: Vec<String> = std::fs::read_dir(dir).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with(prefix)).filter_map(|e| std::fs::read_to_string(e.path()).ok()).collect();
        if let Some(t) = texts.iter().find(|t| parts.iter().all(|p| t.contains(p))) {
            return t.clone();
        }
        assert!(Instant::now() < deadline, "no {prefix} file with {parts:?}: {texts:#?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// What a resumed session was started with: its arguments, or the file they name (Windows,
/// where the fake CLI runs through cmd.exe).
async fn resumed_with(data: &Path, out: &Path, session: &str, conversation: &str, text: &str) {
    let file = data.join("daemon").join("sessions").join(session).join("prompt.md");
    if file.exists() {
        file_with(out, "args-", &["--resume", conversation, "prompt.md"]).await;
        let prompt = std::fs::read_to_string(&file).unwrap();
        assert!(prompt.contains(text), "{prompt}");
    } else {
        file_with(out, "args-", &["--resume", conversation, text]).await;
    }
}

/// Claude Code saved the conversations of the card's agents, so they are resumed.
fn save_conversations(claude_home: &Path, card: &CardMeta) {
    let dir = claude_home.join("projects").join("app");
    std::fs::create_dir_all(&dir).unwrap();
    for a in &card.agents {
        std::fs::write(dir.join(format!("{}.jsonl", a.session_id)), "{}\n").unwrap();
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

fn tested(result: TestResult, why: &str) -> AgentAction {
    AgentAction::Tested { result, why: why.into() }
}

const STOP: &str = r#"{"hook_event_name":"Stop"}"#;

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

/// The Reviewer tests, writes its review with this block, and sends the card back.
async fn sends_back(c: &mut Connected, session: &str, dir: &Path, block: &str) -> (bool, String) {
    let review = format!("Verdict: changes needed\n\nSee below.\n\n```tasktrail-review\n{block}\n```\n");
    std::fs::write(dir.join("review.md"), &review).unwrap();
    say(c, session, AgentAction::SendBack { to: "wip".into(), findings: Some(review) }).await
}

#[test]
fn findings_keep_their_ids_until_they_are_fixed_or_accepted() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-rounds-{tag}"));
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
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-rounds-{tag}.sock"));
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
        c.link.send(ClientMsg::SetProjectSettings { project: p.clone(), settings: Box::new(settings.clone()) });
        next(&mut c, "settings saved", |m| matches!(m, DaemonMsg::ProjectChanged { project } if project.settings.default_source.is_some())).await;
        c.link.send(ClientMsg::CreateCard { project: p.clone(), title: "Export invoices".into(), story: "As CSV.".into(), request: None, id: None });
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "CardChanged", |m| matches!(m, DaemonMsg::CardChanged { .. })).await else { unreachable!() };
        let id = card.id;
        let dir = data.join("projects").join(&p).join("cards").join(&id);

        let list = || tasktrail_core::findings::Ledger::read(&dir, true).unwrap().list("TT").unwrap_or_default();
        let record = |n: u32| std::fs::read_to_string(dir.join("reviews").join(format!("{n}.json"))).unwrap();
        c.link.send(ClientMsg::StartWork { project: p.clone(), card: id.clone(), choice: WorkChoice::New { source: "main".into(), branch: "feature/export".into(), prefix: "feature".into() } });
        next(&mut c, "WorkDone", |m| matches!(m, DaemonMsg::WorkDone { .. })).await;
        c.link.send(ClientMsg::StartAgent { project: p.clone(), card: id.clone(), role: AgentRole::Worker, cols: 100, rows: 30 });
        let tree = PathBuf::from(&card_when(&mut c, &p, &id, "a worktree", |m| m.workspace.is_some()).await.workspace.unwrap().worktree);

        // Round 1: three findings, two results that name their files.
        let reviewer = work(&mut c, &p, &id, &tree, "export.txt").await;
        std::fs::write(tree.join("other.txt"), "x\n").unwrap();
        git(&tree, &["add", "."]);
        git(&tree, &["commit", "-q", "-m", "other"]);
        assert!(say(&mut c, &reviewer, tested(TestResult::Passed, "")).await.0);
        let one = r#"{"criteria":[{"text":"Exports CSV","result":"passed","evidence":"ran it","files":["export.txt"]},{"text":"Prints","result":"passed","evidence":"saw it","files":["other.txt"]}],
            "findings":[{"severity":"blocking","file":"header.txt","problem":"No header","fix":"Add it"},{"severity":"blocking","problem":"The total is wrong"},{"severity":"minor","problem":"A name"}],"verdict":"changes"}"#;
        assert!(sends_back(&mut c, &reviewer, &dir, one).await.0);
        save_conversations(&claude_home, &card_when(&mut c, &p, &id, "both ran", |m| m.agents.len() == 2).await);
        hook(&reviewer, STOP);
        let card = card_when(&mut c, &p, &id, "back once", |m| m.home_board == "wip" && m.review_rounds == 1).await;
        assert_eq!(card.open_findings, ["F1", "F2", "F3"]);
        assert!(list().contains("## F1 · blocking · header.txt") && list().contains("What to do: Add it") && list().contains("## F3 · minor"), "{}", list());

        // The Worker's conversation goes on with the findings, without a key pressed.
        let talk = |role: AgentRole| card.agent(role).unwrap().session_id.clone();
        let worker = session_of(&mut c, AgentRole::Worker).await;
        resumed_with(&data, &out, &worker, &talk(AgentRole::Worker), "sent").await;
        file_with(&out, "args-", &["back to you (review round 1 of 3)"]).await;

        // It asks the Reviewer, once the user lets it: a copy of the Reviewer's conversation
        // answers, and the card stays where it is.
        let ask = |to: &str| AgentAction::Ask { to: to.into(), question: "Which total does F2 mean?".into() };
        let (ok, text) = say(&mut c, &worker, ask("reviewer")).await;
        assert!(!ok && text.contains("don't let the Worker ask the Reviewer") && text.contains("nobody"), "{text}");
        for (key, value) in [("ask.links", "[\"worker > reviewer\"]"), ("ask.per_run", "1")] {
            let set = Command::new(exe("tasktrail")).current_dir(&repo).args(["config", "set", "--global", key, value]).output().unwrap();
            assert!(set.status.success(), "{}", String::from_utf8_lossy(&set.stderr));
        }
        let (ok, text) = say(&mut c, &worker, ask("planner")).await;
        assert!(!ok && text.contains("It may ask: reviewer"), "{text}");
        let (ok, text) = say(&mut c, &worker, ask("reviewer")).await;
        assert!(ok && text.contains("The Reviewer answers:") && text.contains("leaves out the tax"), "{text}");
        let args = file_with(&out, "ask-args", &["--resume", &talk(AgentRole::Reviewer), "--fork-session", "--no-session-persistence"]).await;
        assert!(args.contains("--tools"), "{args}");
        file_with(&out, "ask-in", &["The Worker asks:", "Which total does F2 mean?"]).await;
        let (ok, text) = say(&mut c, &worker, ask("reviewer")).await;
        assert!(!ok && text.contains("the most the user allows"), "{text}");
        let shown = Command::new(exe("tasktrail")).args(["channel", &id, "--only", "questions", "--project", &p]).output().unwrap();
        let shown = String::from_utf8_lossy(&shown.stdout).to_string();
        assert!(shown.contains("To the Reviewer: Which total") && shown.contains("To the Worker: The sum leaves out the tax"), "{shown}");
        assert_eq!(card_when(&mut c, &p, &id, "nothing moved", |_| true).await.home_board, "wip");

        // Round 2: `other.txt` changes, so only the export's result is kept. Every open
        // finding needs a word; the fixed one leaves the Worker's list. The daemon dies
        // before the turn ends: nothing is lost, and no id is given twice.
        let reviewer = work(&mut c, &p, &id, &tree, "header.txt").await;
        resumed_with(&data, &out, &reviewer, &talk(AgentRole::Reviewer), "The Worker has worked on your findings (review round 2").await;
        std::fs::write(tree.join("other.txt"), "y\n").unwrap();
        git(&tree, &["commit", "-q", "-a", "-m", "other again"]);
        let (ok, text) = say(&mut c, &reviewer, tested(TestResult::Passed, "")).await;
        assert!(ok && text.contains(r#"{"id": "F1""#) && text.contains(r#"{"id": "F3""#), "{text}");
        let (ok, text) = sends_back(&mut c, &reviewer, &dir, r#"{"earlier":[{"id":"F1","result":"fixed"}],"verdict":"changes"}"#).await;
        assert!(!ok && text.contains("became of F2, F3") && text.contains("```tasktrail-review"), "{text}");
        let two = r#"{"criteria":[{"text":"Prints","result":"failed","evidence":"blank page","files":["other.txt"]}],
            "earlier":[{"id":"F1","result":"fixed"},{"id":"F2","result":"open","evidence":"off by one"},{"id":"F3","result":"open"}],
            "findings":[{"severity":"blocking","problem":"The page is blank","criterion":"Prints"}],"verdict":"changes"}"#;
        assert!(sends_back(&mut c, &reviewer, &dir, two).await.0);
        let (d, mut c) = restart(d, &repo).await;
        let card = card_when(&mut c, &p, &id, "back twice", |m| m.home_board == "wip" && m.review_rounds == 2).await;
        assert_eq!(card.open_findings, ["F2", "F3", "F4"]);
        assert!(!list().contains("F1") && !list().contains("No header") && list().contains("off by one") && list().contains("- Prints: blank page"), "{}", list());
        let kept: serde_json::Value = serde_json::from_str(&record(2)).unwrap();
        let from = |n: usize| (kept["criteria"][n]["text"].as_str().unwrap(), kept["criteria"][n]["carried_from"].as_u64());
        assert_eq!((from(0), from(1)), (("Prints", None), ("Exports CSV", Some(1))), "{kept:#}");

        // Round 3: a finding two tries didn't fix stops the rounds, with the rest kept.
        let reviewer = work(&mut c, &p, &id, &tree, "page.txt").await;
        assert!(say(&mut c, &reviewer, tested(TestResult::Passed, "")).await.0);
        let three = r#"{"criteria":[{"text":"Prints","result":"passed","files":["other.txt","page.txt"]}],"earlier":[{"id":"F2","result":"open"},{"id":"F3","result":"fixed"},{"id":"F4","result":"fixed"}],"verdict":"changes"}"#;
        let (ok, text) = sends_back(&mut c, &reviewer, &dir, three).await;
        assert!(!ok && text.contains("tried to fix F2 2 times"), "{text}");
        hook(&reviewer, STOP);
        let card = card_when(&mut c, &p, &id, "it waits", |m| m.brake && m.waits.is_some()).await;
        assert_eq!((card.home_board.as_str(), card.open_findings.as_slice()), ("review", ["F2".to_string()].as_slice()));
        assert!(card.waits.unwrap().contains("F2 still open after 2 tries"));

        // The user takes it as it is: the Reviewer goes on by itself, and the card is
        // approved. The results that still hold needn't be listed.
        let cli = |args: &[&str], agent: bool| {
            let mut cmd = Command::new(exe("tasktrail"));
            cmd.current_dir(&repo).arg("task").args(args).env_remove("TASKTRAIL_CARD");
            if agent {
                cmd.env("TASKTRAIL_CARD", &id);
            }
            let out = cmd.output().unwrap();
            (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
        };
        let (ok, text) = cli(&["findings", &id, "--accept", "F2"], true);
        assert!(!ok && text.contains("only the user"), "{text}");
        let (ok, text) = cli(&["findings", &id, "--accept", "F9"], false);
        assert!(!ok && text.contains("open: F2"), "{text}");
        let (ok, text) = cli(&["findings", &id, "--accept", "f2"], false);
        assert!(ok && text.contains("F2 is accepted"), "{text}");
        let (ok, text) = cli(&["findings", &id], false);
        assert!(ok && text.contains("accepted by you") && text.contains("The page is blank") && text.lines().count() >= 4, "{text}");
        let card = card_when(&mut c, &p, &id, "it goes on", |m| !m.brake && m.waits.is_none() && m.next_steps.is_empty()).await;
        assert!(card.open_findings.is_empty() && list().is_empty(), "{:?}", card.open_findings);
        // It still ran: its next step is typed in, and Enter pressed.
        file_with(&out, "in-", &["The user accepts F2 as it is"]).await;

        // The branch is rebased before its next turn: earlier results don't count, whatever files
        // they name.
        std::fs::write(repo.join("main.txt"), "x").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "on main"]);
        git(&tree, &["rebase", "-q", "main"]);
        hook(&reviewer, r#"{"hook_event_name":"UserPromptSubmit","prompt":"go on"}"#);
        let good = |criteria: &str| std::fs::write(dir.join("review.md"), format!("Verdict: approve\n\n```tasktrail-review\n{{\"criteria\":[{criteria}],\"verdict\":\"approve\"}}\n```\n")).unwrap();
        let (ok, text) = say(&mut c, &reviewer, tested(TestResult::Passed, "")).await;
        assert!(ok && text.contains("The branch was rebased") && !text.contains("\"earlier\""), "{text}");
        good(r#"{"text":"Prints","result":"passed"}"#);
        let (ok, text) = say(&mut c, &reviewer, AgentAction::Approve).await;
        assert!(!ok && text.contains("\"Exports CSV\" has no result in this round"), "{text}");
        good(r#"{"text":"Prints","result":"passed"},{"text":"exports csv","result":"passed"}"#);
        let (ok, text) = say(&mut c, &reviewer, AgentAction::Approve).await;
        assert!(ok, "{text}");
        hook(&reviewer, STOP);
        card_when(&mut c, &p, &id, "ready to merge", |m| m.home_board == "ready" && m.review_rounds == 0).await;
        drop(d);
    });
    let _ = std::fs::remove_dir_all(&root);
}

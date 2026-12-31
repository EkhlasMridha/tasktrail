//! How the Worker's first start on a card is chosen, end to end against a real daemon: with
//! `adaptive` it carries on a small Planner conversation, and starts one of its own when that
//! is large, on another model, or the plan was changed by hand. Later it always resumes its
//! own session.
//!
//! The CLI is a fake script (`TASKTRAIL_CLAUDE`) that waits; the test writes its transcripts.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use tasktrail_client::conn::{self, Connected};
use tasktrail_core::model::{AgentStatus, CardMeta, RunStart};
use tasktrail_core::settings::WorkerStart;
use tasktrail_proto::{AgentRole, ClientKind, ClientMsg, DaemonMsg, GlobalSettings};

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

const KEEP: &str = "Keep the public API as it is.";
fn compacted() -> String {
    format!("{}\n", serde_json::json!({"type": "system", "subtype": "compact_boundary", "timestamp": stamp()}))
}

/// What a hook answers.
fn answer(session: &str, payload: serde_json::Value) -> String {
    let mut child = Command::new(exe("tasktrail")).arg("hook").env("TASKTRAIL_SESSION", session).env("TASKTRAIL_GUARD", "1").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(payload.to_string().as_bytes()).unwrap();
    String::from_utf8_lossy(&child.wait_with_output().unwrap().stdout).to_string()
}

/// The app under test.
struct World {
    c: Connected,
    project: String,
    data: PathBuf,
    transcripts: PathBuf,
}

/// A card's Worker, as it first started.
struct Began {
    card: String,
    dir: PathBuf,
    planner: String,
    worker: tasktrail_proto::SessionInfo,
    planner_prompt: String,
    prompt: String,
}

impl World {
    /// Saves the settings and waits until the daemon has them.
    async fn settings(&mut self, s: &GlobalSettings) {
        self.c.link.send(ClientMsg::SetGlobalSettings { settings: Box::new(s.clone()) });
        let want = s.agents;
        next(&mut self.c, "settings saved", |m| matches!(m, DaemonMsg::Config { settings, .. } if settings.agents.worker_start == want.worker_start && settings.agents.continue_below == want.continue_below)).await;
    }

    async fn start(&mut self, card: &str, role: AgentRole) -> tasktrail_proto::SessionInfo {
        self.c.link.send(ClientMsg::StartAgent { project: self.project.clone(), card: card.into(), role: role.clone(), cols: 100, rows: 30 });
        let m = next(&mut self.c, "SessionStarted", |m| {
            matches!(m, DaemonMsg::SessionStarted { info } | DaemonMsg::SessionChanged { info } if info.role == Some(role.clone()) && info.card.as_deref() == Some(card) && info.status.is_running())
        })
        .await;
        let (DaemonMsg::SessionStarted { info } | DaemonMsg::SessionChanged { info }) = m else { unreachable!() };
        info
    }

    fn prompt(&self, session: &str) -> String {
        std::fs::read_to_string(self.data.join("daemon").join("sessions").join(session).join("prompt.md")).unwrap()
    }

    /// A card is planned, its Planner's last call reading `context` tokens; its Worker starts.
    async fn began(&mut self, title: &str, context: u64, worker_model: &str, edit: bool) -> Began {
        let p = self.project.clone();
        self.c.link.send(ClientMsg::CreateCard { project: p.clone(), title: title.into(), story: "As CSV.".into(), request: None, id: None });
        let m = next(&mut self.c, "CardChanged", |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.title == title)).await;
        let DaemonMsg::CardChanged { card, .. } = m else { unreachable!() };
        let id = card.id;
        let dir = self.data.join("projects").join(&p).join("cards").join(&id);
        self.c.link.send(ClientMsg::SetCardPrompt { project: p.clone(), card: id.clone(), prompt: tasktrail_core::prompt::with_words(KEEP), template: None });
        card_when(&mut self.c, &p, &id, "its instruction", |m| m.prompt.is_some()).await;
        let planner = self.start(&id, AgentRole::Planner).await;
        let uuid = planner.agent_session_id.clone().unwrap();
        std::fs::write(dir.join("plan.md"), "1. Do X\n").unwrap();
        // Its largest call isn't its last: only the last one is the size it is carried on at.
        let transcript = self.transcripts.join(format!("{uuid}.jsonl"));
        std::fs::write(&transcript, format!("{}{}{}", call("m1", 190_000), if title == "Compacted" { compacted() } else { String::new() }, call("m2", context))).unwrap();
        hook(&planner.id, &serde_json::json!({"hook_event_name": "Stop", "transcript_path": transcript.display().to_string()}).to_string());
        card_when(&mut self.c, &p, &id, "the plan was read", |m| m.plan_seen.is_some()).await;
        if edit {
            std::fs::write(dir.join("plan.md"), "1. Do Y\n").unwrap();
            // Another idle event, as when its CLI is closed: the edit isn't its own work.
            hook(&planner.id, r#"{"hook_event_name":"Stop"}"#);
        }
        self.c.link.send(ClientMsg::SetCardModel { project: p.clone(), card: id.clone(), role: AgentRole::Worker, model: Some(worker_model.into()) });
        card_when(&mut self.c, &p, &id, "the Worker's model", |m| m.models.get(&AgentRole::Worker).is_some_and(|m| m == worker_model)).await;
        // Approved: the card moves on, and the Planner's CLI is closed.
        let worker = self.start(&id, AgentRole::Worker).await;
        Began { planner_prompt: self.prompt(&planner.id), prompt: self.prompt(&worker.id), card: id, dir, planner: uuid, worker }
    }

    /// How the card's `n`th session started, and why.
    async fn run(&mut self, card: &str, n: u32) -> (Option<RunStart>, String) {
        let p = self.project.clone();
        let m = card_when(&mut self.c, &p, card, "its session", |m| m.session(n).is_some()).await;
        let r = m.session(n).unwrap();
        (r.start, r.start_reason.clone().unwrap_or_default())
    }
}

#[test]
fn the_worker_carries_on_the_planner_only_when_the_rules_say_so() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-worker-start-{tag}"));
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
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-worker-start-{tag}.sock"));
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
        let transcripts = claude_home.join("projects").join("app");
        std::fs::create_dir_all(&transcripts).unwrap();
        let mut w = World { c, project: p, data: data.clone(), transcripts };
        let mut s = GlobalSettings::default();
        assert_eq!(s.agents.worker_start, Some(WorkerStart::Always), "the default");
        s.agents.max_workers = 0;
        s.agents.worker_start = Some(WorkerStart::Adaptive);
        w.settings(&s).await;

        // Small, on the same model, the plan as it was written: carried on.
        let small = w.began("Small", 50_000, "opus", false).await;
        assert_eq!(small.worker.agent_session_id.as_deref(), Some(small.planner.as_str()));
        assert_eq!(w.run(&small.card, 2).await, (Some(RunStart::ContinuedPlanner), "the Planner's context is 50k, within 100k".into()));
        assert!(small.prompt.starts_with("Your work as this card's Planner is over."), "{}", small.prompt);
        assert!(small.planner_prompt.contains("## Handover"), "the Worker may not see its conversation: {}", small.planner_prompt);

        // The card's instruction is in that conversation already: said, not repeated.
        assert!(small.planner_prompt.contains(KEEP) && !small.prompt.contains(KEEP) && small.prompt.contains("still hold"), "{}", small.prompt);
        // Compacted later, it is told who it is, and where all of it is.
        let told = answer(&small.worker.id, serde_json::json!({"hook_event_name": "SessionStart", "source": "compact", "session_id": small.planner}));
        let told: serde_json::Value = serde_json::from_str(&told).unwrap();
        let told = told["hookSpecificOutput"]["additionalContext"].as_str().unwrap();
        assert!(told.contains("still the Worker") && told.contains("worker.prompt.md") && told.contains("agent done"), "{told}");
        let all = std::fs::read_to_string(small.dir.join("worker.prompt.md")).unwrap();
        assert!(all.contains(KEEP) && all.contains("You are the Worker"), "{all}");
        assert_eq!(answer(&small.worker.id, serde_json::json!({"hook_event_name": "SessionStart", "source": "resume", "session_id": small.planner})), "");
        // Compacted before: the instruction may be gone, so it is given again.
        let compacted = w.began("Compacted", 50_000, "opus", false).await;
        assert!(compacted.prompt.starts_with("Your work as this card's Planner is over.") && compacted.prompt.contains(KEEP), "{}", compacted.prompt);

        // Large: a conversation of its own, with the brief and where the Planner's is.
        let large = w.began("Large", 150_000, "opus", false).await;
        assert_ne!(large.worker.agent_session_id.as_deref(), Some(large.planner.as_str()));
        assert_eq!(w.run(&large.card, 2).await, (Some(RunStart::Fresh), "the Planner's context is 150k, above 100k".into()));
        assert!(large.prompt.contains("## The brief\n\n1. Do X") && large.prompt.contains("--role planner") && !large.prompt.contains("Planner is over"), "{}", large.prompt);
        let timeline = std::fs::read_to_string(large.dir.join("timeline.jsonl")).unwrap();
        assert!(timeline.contains("in a conversation of its own: the Planner's context is 150k, above 100k"), "{timeline}");

        // Another model, and a plan changed by hand.
        let model = w.began("Model", 50_000, "haiku", false).await;
        let (start, why) = w.run(&model.card, 2).await;
        assert!(start == Some(RunStart::Fresh) && why.contains("another model"), "{start:?} {why}");
        let edited = w.began("Edited", 50_000, "opus", true).await;
        let (start, why) = w.run(&edited.card, 2).await;
        assert!(start == Some(RunStart::Fresh) && why.contains("changed by hand"), "{start:?} {why}");
        assert!(edited.prompt.contains("Do Y"), "{}", edited.prompt);

        // A Worker that ran before resumes its own session, whatever its size.
        let own = large.worker.agent_session_id.clone().unwrap();
        std::fs::write(w.transcripts.join(format!("{own}.jsonl")), call("w1", 190_000)).unwrap();
        w.c.link.send(ClientMsg::KillSession { session: large.worker.id.clone() });
        let p = w.project.clone();
        card_when(&mut w.c, &p, &large.card, "the Worker ended", |m| m.session(2).is_some_and(|r| !r.running()) && m.agent(AgentRole::Worker).is_some_and(|a| a.status != AgentStatus::Working)).await;
        let again = w.start(&large.card, AgentRole::Worker).await;
        assert_eq!(again.agent_session_id, Some(own));
        assert_eq!(w.run(&large.card, 3).await, (Some(RunStart::Resumed), String::new()));

        // Always: carried on, however large, and the plan needs no handover.
        s.agents.worker_start = Some(WorkerStart::Always);
        w.settings(&s).await;
        let always = w.began("Always", 150_000, "haiku", false).await;
        assert_eq!(w.run(&always.card, 2).await, (Some(RunStart::ContinuedPlanner), "the settings say always".into()));
        assert!(!always.planner_prompt.contains("## Handover"), "{}", always.planner_prompt);
        assert!(!always.prompt.contains(KEEP), "{}", always.prompt);
        s.agents.worker_start = Some(WorkerStart::Never);
        w.settings(&s).await;
        let never = w.began("Never", 50_000, "opus", false).await;
        assert_eq!(w.run(&never.card, 2).await.0, Some(RunStart::Fresh));

        let out = Command::new(exe("tasktrail")).current_dir(&repo).args(["usage", "--compare"]).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        assert!(out.status.success() && text.contains("No planned task has reached"), "{text}{}", String::from_utf8_lossy(&out.stderr));
    });
    let _ = std::fs::remove_dir_all(&root);
}

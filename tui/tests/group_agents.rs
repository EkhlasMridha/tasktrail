//! Agents at once, end to end against a real daemon (PLAN.md, 51): at most `agents.max_workers`
//! agents of any kind run together and the rest start by themselves as places come free; the
//! cards of one parent in one worktree run each agent one by one, in one conversation.
//!
//! The CLI is a fake script (`TASKTRAIL_CLAUDE`) that waits; the test writes its transcripts.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use tasktrail_client::conn::{self, Connected};
use tasktrail_core::jobs::DeleteParts;
use tasktrail_core::model::{AgentAction, AgentStatus, CardMeta, RunStart, SessionRecord};
use tasktrail_proto::{AgentRole, ClientKind, ClientMsg, DaemonMsg, GlobalSettings, SessionInfo, WorkChoice};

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

/// What a hook answers.
fn answer(session: &str, payload: serde_json::Value) -> String {
    let mut child = Command::new(exe("tasktrail")).arg("hook").env("TASKTRAIL_SESSION", session).env("TASKTRAIL_GUARD", "1").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(payload.to_string().as_bytes()).unwrap();
    String::from_utf8_lossy(&child.wait_with_output().unwrap().stdout).to_string()
}

async fn say(c: &mut Connected, session: &str, action: AgentAction) -> (bool, String) {
    c.link.send(ClientMsg::AgentEvent { session: session.into(), action, stamp: None });
    match next(c, "AgentAnswer", |m| matches!(m, DaemonMsg::AgentAnswer { .. })).await {
        DaemonMsg::AgentAnswer { ok, text } => (ok, text),
        _ => unreachable!(),
    }
}

/// The app under test.
struct World {
    c: Connected,
    project: String,
    data: PathBuf,
    claude: PathBuf,
}

impl World {
    fn dir(&self, card: &str) -> PathBuf {
        self.data.join("projects").join(&self.project).join("cards").join(card)
    }

    fn card(&self, card: &str) -> CardMeta {
        let file = self.dir(card).join("card.json");
        for _ in 0..50 {
            if let Some(c) = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok()) {
                return c;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("{} not read", file.display());
    }

    async fn when(&mut self, card: &str, what: &str, pred: impl Fn(&CardMeta) -> bool) -> CardMeta {
        let deadline = Instant::now() + Duration::from_secs(25);
        loop {
            let c = self.card(card);
            if pred(&c) {
                return c;
            }
            assert!(Instant::now() < deadline, "{card}, {what}: waits {:?}, agents {:?}, sessions {:?}", c.waits, c.agents, c.sessions);
            // Read meanwhile, so an error is seen.
            while let Ok(Some(m)) = tokio::time::timeout(Duration::from_millis(50), self.c.inbox.recv()).await {
                if let DaemonMsg::Error { message } = m {
                    panic!("daemon error while waiting for {what}: {message}");
                }
            }
        }
    }

    async fn max(&mut self, n: u32) {
        let mut s = GlobalSettings::default();
        s.agents.max_workers = n;
        self.c.link.send(ClientMsg::SetGlobalSettings { settings: Box::new(s) });
        next(&mut self.c, "settings saved", |m| matches!(m, DaemonMsg::Config { settings, .. } if settings.agents.max_workers == n)).await;
    }

    async fn make(&mut self, title: &str) -> String {
        self.c.link.send(ClientMsg::CreateCard { project: self.project.clone(), title: title.into(), story: "Do it.".into(), request: None, id: None });
        let DaemonMsg::CardChanged { card, .. } = next(&mut self.c, "CardChanged", |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.title == title)).await else { unreachable!() };
        card.id
    }

    /// Asks for an agent; it may have to wait.
    fn ask(&self, card: &str, role: AgentRole) {
        self.c.link.send(ClientMsg::StartAgent { project: self.project.clone(), card: card.into(), role, cols: 100, rows: 30 });
    }

    /// The card's `role` runs: its run, and its session.
    async fn runs(&mut self, card: &str, role: AgentRole) -> (SessionRecord, SessionInfo) {
        let c = self.when(card, &format!("{} runs", role.name()), |c| c.sessions.last().is_some_and(|s| s.role == role && s.running())).await;
        self.c.link.send(ClientMsg::ListSessions);
        let DaemonMsg::Sessions { list } = next(&mut self.c, "Sessions", |m| matches!(m, DaemonMsg::Sessions { .. })).await else { unreachable!() };
        let info = list.into_iter().find(|s| s.card.as_deref() == Some(card) && s.role == Some(role) && s.status.is_running()).expect("its session");
        (c.sessions.last().unwrap().clone(), info)
    }

    /// Its agent waits.
    async fn queued(&mut self, card: &str, role: AgentRole) -> CardMeta {
        self.when(card, &format!("{} waits", role.name()), |c| c.agent(role).is_some_and(|a| a.status == AgentStatus::Queued)).await
    }

    fn prompt(&self, s: &SessionInfo) -> String {
        std::fs::read_to_string(self.data.join("daemon").join("sessions").join(&s.id).join("prompt.md")).unwrap()
    }

    fn transcript(&self, card: &str, id: &str) -> PathBuf {
        let tree = self.card(card).workspace.unwrap().worktree;
        let folder: String = tree.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
        self.claude.join("projects").join(folder).join(format!("{id}.jsonl"))
    }

    /// The agent had its conversation, and its CLI ends.
    async fn ends(&mut self, card: &str, s: &SessionInfo) {
        let file = self.transcript(card, s.agent_session_id.as_deref().unwrap());
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::OpenOptions::new().create(true).append(true).open(&file).unwrap().write_all(b"{}\n").unwrap();
        self.c.link.send(ClientMsg::KillSession { session: s.id.clone() });
        self.when(card, "its run ended", |c| c.sessions.iter().all(|r| !r.running())).await;
    }
}

fn new_branch(branch: &str) -> WorkChoice {
    WorkChoice::New { source: "main".into(), branch: branch.into(), prefix: "feature".into() }
}

#[test]
fn three_at_once_and_a_group_shares_each_agent() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-group-agents-{tag}"));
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
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-group-agents-{tag}.sock"));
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
        settings.dev.command = Some("yarn dev -p {port}".into());
        c.link.send(ClientMsg::SetProjectSettings { project: p.clone(), settings: Box::new(settings) });
        next(&mut c, "settings saved", |m| matches!(m, DaemonMsg::ProjectChanged { project } if project.settings.default_source.as_deref() == Some("main"))).await;
        let mut w = World { c, project: p.clone(), data: data.clone(), claude: claude_home.clone() };
        w.max(3).await;
        let (planner, worker, reviewer) = (AgentRole::Planner, AgentRole::Worker, AgentRole::Reviewer);

        // Five cards of their own, Planners and Workers: three run, whichever they are.
        let mut five = Vec::new();
        for (i, role) in [planner, worker, planner, worker, planner].into_iter().enumerate() {
            let id = w.make(&format!("Own {i}")).await;
            if role == worker {
                w.c.link.send(ClientMsg::StartWork { project: p.clone(), card: id.clone(), choice: new_branch(&format!("feature/own-{i}")) });
                next(&mut w.c, "WorkDone", |m| matches!(m, DaemonMsg::WorkDone { .. })).await;
            }
            w.ask(&id, role);
            if i < 3 {
                w.runs(&id, role).await;
            } else {
                w.queued(&id, role).await;
            }
            five.push((id, role));
        }
        let running = |w: &World| five.iter().filter(|(id, _)| w.card(id).sessions.iter().any(|s| s.running())).count();
        assert_eq!(running(&w), 3);
        // One ends: the next in line starts by itself, the last still waits.
        let (_, first) = w.runs(&five[0].0, planner).await;
        w.ends(&five[0].0, &first).await;
        w.runs(&five[3].0, worker).await;
        w.queued(&five[4].0, planner).await;
        assert_eq!(running(&w), 3);
        // The setting is raised: it starts at once.
        w.max(4).await;
        w.runs(&five[4].0, planner).await;
        assert_eq!(running(&w), 4);
        // A Worker that had to wait carries on its Planner's conversation all the same.
        w.max(1).await;
        w.ask(&five[0].0, worker);
        w.queued(&five[0].0, worker).await;
        for (id, role) in five[1..].iter().cloned() {
            let (_, s) = w.runs(&id, role).await;
            w.ends(&id, &s).await;
        }
        let (run, s) = w.runs(&five[0].0, worker).await;
        assert_eq!((run.start, &run.session_id), (Some(RunStart::ContinuedPlanner), first.agent_session_id.as_ref().unwrap()), "{:?}", run.start_reason);
        w.ends(&five[0].0, &s).await;
        w.max(3).await;

        // Three parts of one task in one worktree.
        let top = w.make("The task").await;
        let mut parts = Vec::new();
        for title in ["Part X", "Part Y", "Part Z"] {
            let id = w.make(title).await;
            w.c.link.send(ClientMsg::LinkCard { project: p.clone(), card: id.clone(), parent: Some(top.clone()), needs: None });
            w.when(&id, "its parent", |c| c.parent.is_some()).await;
            parts.push(id);
        }
        let [x, y, z] = <[String; 3]>::try_from(parts).unwrap();
        // Making the worktree starts the Planner there: X's runs, the others' wait for it although two places are free.
        for (id, choice) in [(&x, new_branch("feature/task")), (&y, WorkChoice::Share { card: x.clone() }), (&z, WorkChoice::Share { card: x.clone() })] {
            w.c.link.send(ClientMsg::MoveCard { project: p.clone(), card: id.clone(), board: "planning".into(), index: None });
            w.when(id, "on Planning", |c| c.home_board == "planning").await;
            w.c.link.send(ClientMsg::PrepareWork { project: p.clone(), card: id.clone(), choice, cols: 100, rows: 30 });
            if *id == x {
                w.runs(id, planner).await;
            } else {
                w.queued(id, planner).await;
                w.when(id, "what it waits for", |c| c.waits.as_deref().is_some_and(|t| t.contains("in line") && t.contains("(shared worktree)"))).await;
            }
        }
        let mut talks = Vec::new();
        for role in [planner, worker, reviewer] {
            let mut talk = String::new();
            if role != planner {
                for id in [&x, &y, &z] {
                    w.ask(id, role);
                    if *id == x {
                        w.runs(id, role).await;
                    } else {
                        w.queued(id, role).await;
                    }
                }
            }
            // A card in another worktree doesn't wait for them, nor behind the ones that wait:
            // there are places free. Nor does its Reviewer wait for X's to be done in the browser.
            if role != planner {
                let other = five[if role == worker { 1 } else { 3 }].0.clone();
                w.ask(&other, role);
                let (_, s) = w.runs(&other, role).await;
                let timeline = std::fs::read_to_string(w.dir(&other).join("timeline.jsonl")).unwrap();
                assert!(role == worker || !timeline.contains("Reviewer queued"), "{timeline}");
                assert!(w.card(&x).sessions.iter().any(|s| s.running()) && w.card(&y).agent(role).unwrap().status == AgentStatus::Queued);
                w.ends(&other, &s).await;
            }
            for (id, title, before) in [(&x, "Part X", None), (&y, "Part Y", Some(&x)), (&z, "Part Z", Some(&y))] {
                let (run, s) = w.runs(id, role).await;
                let alone = [&x, &y, &z].iter().filter(|c| w.card(c).sessions.iter().any(|s| s.running())).count();
                assert_eq!(alone, 1, "one by one");
                let prompt = w.prompt(&s);
                assert!(prompt.contains(title), "{prompt}");
                match before {
                    None => {
                        assert_eq!(run.start, Some(RunStart::Fresh), "{:?}", run.start_reason);
                        talk = run.session_id.clone();
                    }
                    Some(before) => {
                        assert_eq!((run.start, &run.session_id), (Some(RunStart::Shared), &talk), "{role:?} {:?}", run.start_reason);
                        assert!(prompt.starts_with(&format!("Your work on {before} in this conversation is over.")), "{prompt}");
                    }
                }
                w.ends(id, &s).await;
            }
            talks.push(talk);
        }
        assert!(talks[0] != talks[1] && talks[1] != talks[2] && talks[0] != talks[2], "each agent has its own: {talks:?}");

        // X's Reviewer again: its conversation was about Y and Z since, and it is told so.
        w.ask(&x, reviewer);
        let (run, s) = w.runs(&x, reviewer).await;
        assert_eq!((run.start, &run.session_id), (Some(RunStart::Resumed), &talks[2]));
        let resumed = |s: &SessionInfo| answer(&s.id, serde_json::json!({"hook_event_name": "SessionStart", "source": "resume", "session_id": talks[2]}));
        let told = resumed(&s);
        assert!(told.contains(&format!("you are back on {x}")) && told.contains("reviewer.prompt.md"), "{told}");
        let hooks = std::fs::read_to_string(data.join("daemon").join("sessions").join(&s.id).join("settings.json")).unwrap();
        assert!(hooks.contains("compact|resume"), "{hooks}");
        w.ends(&x, &s).await;
        // Once more, with nothing in between: nothing to tell.
        w.ask(&x, reviewer);
        let (_, s) = w.runs(&x, reviewer).await;
        assert_eq!(resumed(&s), "");
        // It sends X back: its Worker's findings say which card they are about.
        let (ok, text) = say(&mut w.c, &s.id, AgentAction::SendBack { to: "wip".into(), findings: Some("The total is wrong.".into()) }).await;
        assert!(ok, "{text}");
        answer(&s.id, serde_json::json!({"hook_event_name": "Stop"}));
        let (run, s) = w.runs(&x, worker).await;
        assert_eq!((run.start, &run.session_id), (Some(RunStart::Resumed), &talks[1]));
        let prompt = w.prompt(&s);
        assert!(prompt.starts_with(&format!("From TaskTrail: you are back on {x} \"Part X\" as its Worker")) && prompt.contains("findings"), "{prompt}");
        w.ends(&x, &s).await;

        // Z is deleted with its sessions: the others still have their conversations.
        w.c.link.send(ClientMsg::DeleteCard { project: p.clone(), card: z.clone(), parts: DeleteParts { sessions: true, ..Default::default() } });
        let gone = w.dir(&z);
        let deadline = Instant::now() + Duration::from_secs(20);
        while gone.exists() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(!gone.exists(), "Z is deleted");
        tokio::time::sleep(Duration::from_secs(2)).await;
        for talk in &talks {
            assert!(w.transcript(&x, talk).is_file(), "{talk}");
        }
    });
    let _ = std::fs::remove_dir_all(&root);
}

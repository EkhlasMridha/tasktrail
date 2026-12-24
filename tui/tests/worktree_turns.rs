//! Agents of cards working in one folder take turns (PLAN-36), end to end against a real
//! daemon: a card sharing another's worktree, and two cards in the main checkout, wait for
//! the one working there; the project setting `worktree_agents` lets them run together.
//! Runs on Windows and Linux (the fake Claude is a .cmd or a shell script).

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use tasktrail_client::conn::{self, Connected};
use tasktrail_proto::{AgentRole, ClientKind, ClientMsg, DaemonMsg, ProjectView, WorkChoice};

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

fn fake_claude(root: &Path) -> PathBuf {
    if cfg!(windows) {
        let fake = root.join("fake-claude.cmd");
        std::fs::write(&fake, "@echo off\r\necho %*>>\"%TASKTRAIL_FAKE_LOG%\"\r\nping -n 60 127.0.0.1 >nul\r\n").unwrap();
        fake
    } else {
        let fake = root.join("fake-claude");
        std::fs::write(&fake, "#!/bin/sh\necho \"$*\" >> \"$TASKTRAIL_FAKE_LOG\"\nsleep 60\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        fake
    }
}

fn running(card: String) -> impl Fn(&DaemonMsg) -> bool {
    move |m| matches!(m, DaemonMsg::SessionChanged { info } | DaemonMsg::SessionStarted { info } if info.card.as_deref() == Some(card.as_str()) && info.role == Some(AgentRole::Worker) && info.status.is_running())
}

#[test]
fn agents_in_one_worktree_take_turns_unless_the_project_says_together() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-turns-{tag}"));
    let _ = std::fs::remove_dir_all(&root);
    let repo = root.join("app");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "t@example.com"]);
    git(&repo, &["config", "user.name", "t"]);
    std::fs::write(repo.join("README.md"), "app\n").unwrap();
    std::fs::write(repo.join(".gitignore"), ".env*\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "first"]);

    let log = root.join("claude-calls.txt");
    let fake = fake_claude(&root);
    let data = root.join("data");
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-turns-{tag}.sock"));
    std::env::set_var("TASKTRAIL_DATA", &data);
    std::env::set_var("TASKTRAIL_PORT_REGISTRY", root.join("port-blocks.txt"));
    std::env::set_var("TASKTRAIL_VIVASYNC_CONFIG", root.join("vivasync.json"));
    std::env::set_var("TASKTRAIL_CLAUDE", &fake);
    std::env::set_var("CLAUDE_CONFIG_DIR", root.join("claude-home"));
    std::env::set_var("TASKTRAIL_FAKE_LOG", &log);
    std::env::set_var("TASKTRAIL_NO_TOAST", "1");
    std::env::set_var("TASKTRAIL_NO_OPEN", "1");
    std::env::set_var("TASKTRAIL_IDLE_EXIT", "30");

    let _daemon = start_daemon();
    let out = Command::new(exe("tasktrail")).current_dir(&repo).arg("init").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let mut c = connect().await;
        let view = open(&mut c, &repo).await;
        let p = view.meta.id.clone();
        assert_eq!(view.meta.settings.worktree_agents, 1, "one by one is the default");

        // No Worker limit: only the worktree keeps agents waiting here.
        c.link.send(ClientMsg::GetConfig);
        let DaemonMsg::Config { mut settings, .. } = next(&mut c, "Config", |m| matches!(m, DaemonMsg::Config { .. })).await else { unreachable!() };
        settings.agents.max_workers = 0;
        c.link.send(ClientMsg::SetGlobalSettings { settings: Box::new(settings) });
        next(&mut c, "no limit", |m| matches!(m, DaemonMsg::Config { settings, .. } if settings.agents.max_workers == 0)).await;

        let make = async |c: &mut Connected, title: &str, choice: Option<WorkChoice>| -> String {
            c.link.send(ClientMsg::CreateCard { project: p.clone(), title: title.into(), story: "Do it.".into(), request: None, id: None });
            let t = title.to_string();
            let DaemonMsg::CardChanged { card, .. } = next(c, "CardChanged", move |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.title == t)).await else { unreachable!() };
            if let Some(choice) = choice {
                c.link.send(ClientMsg::StartWork { project: p.clone(), card: card.id.clone(), choice });
                next(c, "WorkDone", |m| matches!(m, DaemonMsg::WorkDone { .. })).await;
            }
            card.id
        };
        // A has a worktree; B shares it. C and D work in the main checkout.
        let a = make(&mut c, "A", Some(WorkChoice::New { source: "main".into(), branch: "feature/a".into(), prefix: "feature".into() })).await;
        let b = make(&mut c, "B", Some(WorkChoice::Share { card: a.clone() })).await;
        // Sharing gives the folder its number, kept in the project.
        let tags = tasktrail_core::store::Store::new(data.clone()).load_meta(&p).unwrap().worktree_tags;
        assert_eq!((tags.last, tags.by_path.len()), (1, 1), "{tags:?}");
        let cc = make(&mut c, "C", Some(WorkChoice::Existing { branch: "main".into(), use_primary: true })).await;
        let d = make(&mut c, "D", Some(WorkChoice::Existing { branch: "main".into(), use_primary: true })).await;
        let start = |card: &str| ClientMsg::StartAgent { project: p.clone(), card: card.into(), role: AgentRole::Worker, cols: 100, rows: 30 };
        let card_json = |id: &str| std::fs::read_to_string(data.join("projects").join(&p).join("cards").join(id).join("card.json")).unwrap();

        // A's Worker works in the shared worktree: B's waits for it.
        c.link.send(start(&a));
        let DaemonMsg::SessionStarted { info: worker_a } = next(&mut c, "A's Worker", running(a.clone())).await else { unreachable!() };
        c.link.send(start(&b));
        let DaemonMsg::AgentQueued { card, .. } = next(&mut c, "B queued", |m| matches!(m, DaemonMsg::AgentQueued { .. })).await else { unreachable!() };
        assert_eq!(card, b);
        assert!(card_json(&b).contains("waits for"), "B's card says what it waits for: {}", card_json(&b));

        assert!(card_json(&b).contains("1st in line for its worktree"), "B's turn: {}", card_json(&b));

        // E has a worktree of its own, made for planning and never worked in. Moved to
        // Work in Progress, it joins A's worktree instead: its own goes, and its Worker
        // waits its turn, 2nd in line after B.
        let e = make(&mut c, "E", None).await;
        let choice = WorkChoice::New { source: "main".into(), branch: "feature/e".into(), prefix: "feature".into() };
        // As for a Planner (it can't start on To do here, so the worktree stays unused).
        c.link.send(ClientMsg::PrepareWork { project: p.clone(), card: e.clone(), choice, cols: 100, rows: 30 });
        next(&mut c, "E's worktree", |m| matches!(m, DaemonMsg::WorkDone { .. })).await;
        let own_tree = std::path::PathBuf::from(&serde_json::from_str::<serde_json::Value>(&card_json(&e)).unwrap()["workspace"]["worktree"].as_str().unwrap().to_string());
        assert!(own_tree.is_dir(), "E's own worktree was made");
        // Not while it has changes there.
        std::fs::write(own_tree.join("README.md"), "changed\n").unwrap();
        c.link.send(ClientMsg::StartWork { project: p.clone(), card: e.clone(), choice: WorkChoice::Share { card: a.clone() } });
        next(&mut c, "error: uncommitted changes", |m| matches!(m, DaemonMsg::Error { message } if message.contains("uncommitted changes"))).await;
        git(&own_tree, &["checkout", "--", "README.md"]);
        c.link.send(ClientMsg::StartWork { project: p.clone(), card: e.clone(), choice: WorkChoice::Share { card: a.clone() } });
        let DaemonMsg::WorkDone { notes, .. } = next(&mut c, "E joined", |m| matches!(m, DaemonMsg::WorkDone { .. })).await else { unreachable!() };
        assert!(notes.iter().any(|n| n.contains("joined")), "{notes:?}");
        let deadline = Instant::now() + Duration::from_secs(20);
        while own_tree.exists() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(!own_tree.exists(), "E's unused worktree is removed");
        let joined = serde_json::from_str::<serde_json::Value>(&card_json(&e)).unwrap();
        assert_eq!(joined["workspace"]["branch"], "feature/a");
        c.link.send(start(&e));
        let deadline = Instant::now() + Duration::from_secs(20);
        while !card_json(&e).contains("2nd in line for its worktree") && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(card_json(&e).contains("2nd in line for its worktree"), "E waits behind B: {}", card_json(&e));
        // The branch goes right after the folder (`git branch -D` after `git worktree remove`).
        let branch_left = || {
            let out = Command::new("git").arg("-C").arg(&repo).args(["branch", "--list", "feature/e"]).output().unwrap();
            !String::from_utf8_lossy(&out.stdout).trim().is_empty()
        };
        let deadline = Instant::now() + Duration::from_secs(20);
        while branch_left() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(!branch_left(), "its unused branch goes too");

        // In the main checkout too: D waits for C.
        c.link.send(start(&cc));
        let DaemonMsg::SessionStarted { info: worker_c } = next(&mut c, "C's Worker", running(cc.clone())).await else { unreachable!() };
        c.link.send(start(&d));
        let DaemonMsg::AgentQueued { card, .. } = next(&mut c, "D queued", |m| matches!(m, DaemonMsg::AgentQueued { .. })).await else { unreachable!() };
        assert_eq!(card, d);

        // C's Worker goes: D starts in its place (no hand-over check in the main checkout).
        c.link.send(ClientMsg::KillSession { session: worker_c.id.clone() });
        let DaemonMsg::SessionChanged { info: worker_d } = next(&mut c, "D's Worker", running(d.clone())).await else { unreachable!() };

        // The project lets them work together: B starts beside A at once.
        let mut settings = view.meta.settings.clone();
        settings.worktree_agents = 0;
        c.link.send(ClientMsg::SetProjectSettings { project: p.clone(), settings: Box::new(settings) });
        let DaemonMsg::SessionChanged { info: worker_b } = next(&mut c, "B's Worker beside A's", running(b.clone())).await else { unreachable!() };
        let DaemonMsg::SessionChanged { info: worker_e } = next(&mut c, "E's Worker too", running(e.clone())).await else { unreachable!() };
        assert!(!card_json(&b).contains("waits for"), "the wait is taken off: {}", card_json(&b));
        next(&mut c, "queue empty", |m| matches!(m, DaemonMsg::Queue { list } if list.is_empty())).await;

        // And C starts beside D in the main checkout.
        c.link.send(start(&cc));
        let DaemonMsg::SessionStarted { info: worker_c } = next(&mut c, "C beside D", running(cc.clone())).await else { unreachable!() };

        for s in [worker_a, worker_b, worker_c, worker_d, worker_e] {
            c.link.send(ClientMsg::KillSession { session: s.id.clone() });
        }
    });
    let _ = std::fs::remove_dir_all(&root);
}

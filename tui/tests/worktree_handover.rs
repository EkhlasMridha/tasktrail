//! One by one in a shared worktree: the next card's agent starts by itself once the last
//! one's work is committed; a cache left there by a tool holds nobody up.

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
fn the_next_card_starts_once_the_work_is_committed() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-handover-{tag}"));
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
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-handover-{tag}.sock"));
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
        let a = make(&mut c, "A", Some(WorkChoice::New { source: "main".into(), branch: "feature/a".into(), prefix: "feature".into() })).await;
        let b = make(&mut c, "B", Some(WorkChoice::Share { card: a.clone() })).await;
        let start = |card: &str| ClientMsg::StartAgent { project: p.clone(), card: card.into(), role: AgentRole::Worker, cols: 100, rows: 30 };
        let card_json = |id: &str| std::fs::read_to_string(data.join("projects").join(&p).join("cards").join(id).join("card.json")).unwrap();
        let tree = PathBuf::from(serde_json::from_str::<serde_json::Value>(&card_json(&a)).unwrap()["workspace"]["worktree"].as_str().unwrap());

        c.link.send(start(&a));
        let DaemonMsg::SessionStarted { info: worker_a } = next(&mut c, "A's Worker", running(a.clone())).await else { unreachable!() };
        c.link.send(start(&b));
        next(&mut c, "B queued", |m| matches!(m, DaemonMsg::AgentQueued { .. })).await;

        // A's agent goes and leaves work behind: B waits for that file, and says which.
        std::fs::write(tree.join("page.tsx"), "x\n").unwrap();
        std::fs::write(tree.join("tsconfig.tsbuildinfo"), "{}\n").unwrap();
        c.link.send(ClientMsg::KillSession { session: worker_a.id.clone() });
        let deadline = Instant::now() + Duration::from_secs(20);
        while !card_json(&b).contains("uncommitted changes: page.tsx (shared") {
            assert!(Instant::now() < deadline, "{}", card_json(&b));
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        // A goes on with its own work: it doesn't line up behind B, which waits on that.
        c.link.send(start(&a));
        let DaemonMsg::SessionStarted { info: again } = next(&mut c, "A's Worker again", running(a.clone())).await else { unreachable!() };
        c.link.send(ClientMsg::KillSession { session: again.id.clone() });
        next(&mut c, "it stopped", |m| matches!(m, DaemonMsg::SessionChanged { info } if info.id == again.id && !info.status.is_running())).await;

        // Nor when it has to queue after B, for a place.
        let other = make(&mut c, "C", Some(WorkChoice::New { source: "main".into(), branch: "feature/c".into(), prefix: "feature".into() })).await;
        c.link.send(start(&other));
        let DaemonMsg::SessionStarted { info: worker_c } = next(&mut c, "C's Worker", running(other.clone())).await else { unreachable!() };
        let limit = async |c: &mut Connected, n: u32| {
            c.link.send(ClientMsg::GetConfig);
            let DaemonMsg::Config { mut settings, .. } = next(c, "Config", |m| matches!(m, DaemonMsg::Config { .. })).await else { unreachable!() };
            settings.agents.max_workers = n;
            c.link.send(ClientMsg::SetGlobalSettings { settings: Box::new(settings) });
            next(c, "the limit", move |m| matches!(m, DaemonMsg::Config { settings, .. } if settings.agents.max_workers == n)).await;
        };
        limit(&mut c, 1).await;
        c.link.send(start(&a));
        next(&mut c, "A queued", |m| matches!(m, DaemonMsg::AgentQueued { .. })).await;
        c.link.send(ClientMsg::KillSession { session: worker_c.id.clone() });
        let DaemonMsg::SessionChanged { info: from_queue } = next(&mut c, "A's Worker from the queue", running(a.clone())).await else { unreachable!() };
        assert!(card_json(&b).contains("uncommitted changes: page.tsx (shared"), "{}", card_json(&b));
        c.link.send(ClientMsg::KillSession { session: from_queue.id.clone() });
        next(&mut c, "it stopped", |m| matches!(m, DaemonMsg::SessionChanged { info } if info.id == from_queue.id && !info.status.is_running())).await;
        limit(&mut c, 0).await;

        // It is committed: B starts by itself, whatever cache a tool left there.
        git(&tree, &["add", "page.tsx"]);
        git(&tree, &["commit", "-q", "-m", "page"]);
        let DaemonMsg::SessionChanged { info: worker_b } = next(&mut c, "B's Worker by itself", running(b.clone())).await else { unreachable!() };
        assert!(tree.join("tsconfig.tsbuildinfo").exists());
        c.link.send(ClientMsg::KillSession { session: worker_b.id.clone() });
    });
    let _ = std::fs::remove_dir_all(&root);
}

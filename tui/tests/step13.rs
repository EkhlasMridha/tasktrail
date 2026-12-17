//! The Worker limit and card priorities (PLAN.md, section 22), end to end against a real
//! daemon: with one Worker at once, others wait on their cards in priority order, then
//! first come; a slot that frees starts the next; a card can leave the queue.
//! Windows only, like the other end-to-end tests (the fake Claude is a .cmd script).

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use tasktrail_client::conn::{self, Connected};
use tasktrail_proto::{AgentRole, ClientKind, ClientMsg, DaemonMsg, Priority, ProjectView, WorkChoice};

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

#[test]
fn workers_wait_for_a_slot_by_priority_then_first_come() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-step13-{tag}"));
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
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-step13-{tag}.sock"));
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

    let _daemon = start_daemon();
    let out = Command::new(exe("tasktrail")).current_dir(&repo).arg("init").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let mut c = connect().await;
        let view = open(&mut c, &repo).await;
        let p = view.meta.id.clone();

        // One Worker at once.
        c.link.send(ClientMsg::GetConfig);
        let DaemonMsg::Config { mut settings, .. } = next(&mut c, "Config", |m| matches!(m, DaemonMsg::Config { .. })).await else { unreachable!() };
        assert_eq!(settings.agents.max_workers, 3, "the default");
        settings.agents.max_workers = 1;
        c.link.send(ClientMsg::SetGlobalSettings { settings: Box::new(settings) });
        next(&mut c, "limit saved", |m| matches!(m, DaemonMsg::Config { settings, .. } if settings.agents.max_workers == 1)).await;

        // Three cards with worktrees: A, B, C.
        let mut ids = Vec::new();
        for (title, branch) in [("A", "feature/a"), ("B", "feature/b"), ("C", "feature/c")] {
            c.link.send(ClientMsg::CreateCard { project: p.clone(), title: title.into(), story: "Do it.".into(), request: None, id: None });
            let t = title.to_string();
            let DaemonMsg::CardChanged { card, .. } = next(&mut c, "CardChanged", move |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.title == t)).await else { unreachable!() };
            let choice = WorkChoice::New { source: "main".into(), branch: branch.into(), prefix: "feature".into() };
            c.link.send(ClientMsg::StartWork { project: p.clone(), card: card.id.clone(), choice });
            next(&mut c, "WorkDone", |m| matches!(m, DaemonMsg::WorkDone { .. })).await;
            ids.push(card.id);
        }
        let (a, b, cc) = (ids[0].clone(), ids[1].clone(), ids[2].clone());
        let start = |card: &str| ClientMsg::StartAgent { project: p.clone(), card: card.into(), role: AgentRole::Worker, cols: 100, rows: 30 };

        // A starts; B and C wait, first come first served.
        c.link.send(start(&a));
        let DaemonMsg::SessionStarted { info: worker_a } = next(&mut c, "A's Worker", |m| matches!(m, DaemonMsg::SessionStarted { .. })).await else { unreachable!() };
        assert_eq!(worker_a.card.as_deref(), Some(a.as_str()));
        c.link.send(start(&b));
        let DaemonMsg::AgentQueued { card, position, limit, .. } = next(&mut c, "B queued", |m| matches!(m, DaemonMsg::AgentQueued { .. })).await else { unreachable!() };
        assert_eq!((card.as_str(), position, limit), (b.as_str(), 1, 1));
        c.link.send(start(&cc));
        let DaemonMsg::AgentQueued { card, position, .. } = next(&mut c, "C queued", |m| matches!(m, DaemonMsg::AgentQueued { .. })).await else { unreachable!() };
        assert_eq!((card.as_str(), position), (cc.as_str(), 2));
        // Asking again doesn't queue it twice.
        c.link.send(start(&cc));
        let DaemonMsg::AgentQueued { position, .. } = next(&mut c, "C still 2nd", |m| matches!(m, DaemonMsg::AgentQueued { .. })).await else { unreachable!() };
        assert_eq!(position, 2);
        let card_json = |id: &str| std::fs::read_to_string(data.join("projects").join(&p).join("cards").join(id).join("card.json")).unwrap();
        assert!(card_json(&cc).contains("queued"), "the card shows its Worker queued: {}", card_json(&cc));

        // C gets high priority: it goes ahead of B.
        c.link.send(ClientMsg::SetCardPriority { project: p.clone(), card: cc.clone(), priority: Priority::High });
        let first = cc.clone();
        next(&mut c, "C first", move |m| matches!(m, DaemonMsg::Queue { list } if list.first().is_some_and(|q| q.card == first && q.position == 1) && list.len() == 2)).await;

        // A's Worker goes: C starts in its slot.
        c.link.send(ClientMsg::KillSession { session: worker_a.id.clone() });
        let started = cc.clone();
        let DaemonMsg::SessionChanged { info: worker_c } = next(&mut c, "C's Worker", move |m| {
            matches!(m, DaemonMsg::SessionChanged { info } if info.card.as_deref() == Some(started.as_str()) && info.role == Some(AgentRole::Worker) && info.status.is_running())
        })
        .await
        else {
            unreachable!()
        };
        let only_b = b.clone();
        next(&mut c, "B alone in the queue", move |m| matches!(m, DaemonMsg::Queue { list } if list.len() == 1 && list[0].card == only_b)).await;

        // B leaves the queue: nothing of it was started, so its card has no Worker record.
        c.link.send(ClientMsg::LeaveQueue { project: p.clone(), card: b.clone() });
        let left = b.clone();
        next(&mut c, "B back as it was", move |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.id == left && card.agent(AgentRole::Worker).is_none())).await;
        next(&mut c, "queue empty", |m| matches!(m, DaemonMsg::Queue { list } if list.is_empty())).await;
        let timeline = std::fs::read_to_string(data.join("projects").join(&p).join("cards").join(&b).join("timeline.jsonl")).unwrap();
        assert!(timeline.contains("Worker queued") && timeline.contains("left the queue"), "{timeline}");

        // The priority is kept on the card.
        let saved = card_json(&cc);
        assert!(saved.contains(r#""priority": "high""#) || saved.contains(r#""priority":"high""#), "{saved}");

        // No limit: B starts at once.
        c.link.send(ClientMsg::GetConfig);
        let DaemonMsg::Config { mut settings, .. } = next(&mut c, "Config", |m| matches!(m, DaemonMsg::Config { .. })).await else { unreachable!() };
        settings.agents.max_workers = 0;
        c.link.send(ClientMsg::SetGlobalSettings { settings: Box::new(settings) });
        c.link.send(start(&b));
        next(&mut c, "B's Worker", |m| matches!(m, DaemonMsg::SessionStarted { .. })).await;

        c.link.send(ClientMsg::KillSession { session: worker_c.id.clone() });
    });
    let _ = std::fs::remove_dir_all(&root);
}

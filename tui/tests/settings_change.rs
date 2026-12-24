//! Changing one setting at a time, end to end against a real daemon: two windows don't
//! overwrite each other, the same field changed twice is refused, and only that project
//! or the global settings change (PLAN-46).

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use serde_json::json;
use tasktrail_client::conn::{self, Connected};
use tasktrail_proto::{ClientKind, ClientMsg, DaemonMsg, ProjectView};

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

async fn open(c: &mut Connected, repo: &Path) -> ProjectView {
    c.link.send(ClientMsg::OpenProject { path: repo.display().to_string() });
    match next(c, "ProjectOpened", |m| matches!(m, DaemonMsg::ProjectOpened { .. })).await {
        DaemonMsg::ProjectOpened { project } => project,
        _ => unreachable!(),
    }
}

/// Sends one change and returns why it was refused, if it was.
async fn change(c: &mut Connected, project: Option<&str>, path: &str, was: serde_json::Value, value: serde_json::Value, request: u64) -> Option<String> {
    c.link.send(ClientMsg::ChangeSetting { project: project.map(Into::into), path: path.into(), was, value, request });
    match next(c, "SettingSaved", |m| matches!(m, DaemonMsg::SettingSaved { request: r, .. } if *r == request)).await {
        DaemonMsg::SettingSaved { error, .. } => error,
        _ => unreachable!(),
    }
}

fn repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    for args in [&["init", "-q", "-b", "main"][..], &["-c", "user.email=t@example.com", "-c", "user.name=t", "commit", "-q", "--allow-empty", "-m", "first"]] {
        let out = Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }
}

#[test]
fn one_setting_at_a_time() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-settings-{tag}"));
    let _ = std::fs::remove_dir_all(&root);
    let (shop, blog) = (root.join("shop"), root.join("blog"));
    repo(&shop);
    repo(&blog);
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-settings-{tag}.sock"));
    std::env::set_var("TASKTRAIL_DATA", root.join("data"));
    std::env::set_var("TASKTRAIL_PORT_REGISTRY", root.join("port-blocks.txt"));
    std::env::set_var("TASKTRAIL_VIVASYNC_CONFIG", root.join("vivasync.json"));
    std::env::set_var("CLAUDE_CONFIG_DIR", root.join("claude-home"));
    std::env::set_var("TASKTRAIL_NO_TOAST", "1");
    std::env::set_var("TASKTRAIL_NO_OPEN", "1");
    std::env::set_var("TASKTRAIL_IDLE_EXIT", "30");

    let daemon = Daemon { child: Command::new(exe("tasktraild")).spawn().unwrap() };
    std::thread::sleep(Duration::from_millis(300));
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let (mut one, mut two) = (connect().await, connect().await);
        for dir in [&shop, &blog] {
            one.link.send(ClientMsg::InitProject { path: dir.display().to_string() });
            next(&mut one, "ProjectInitialized", |m| matches!(m, DaemonMsg::ProjectInitialized { .. })).await;
        }
        let p = open(&mut one, &shop).await.meta.id;
        open(&mut two, &shop).await;

        // Both windows saw the defaults; each changes a different field, and both stay.
        assert_eq!(change(&mut one, Some(&p), "/worktree_agents", json!(1), json!(2), 1).await, None);
        assert_eq!(change(&mut two, Some(&p), "/review_rounds", json!(3), json!(5), 1).await, None);
        // The same field, from the value the second window saw before: refused.
        let why = change(&mut two, Some(&p), "/worktree_agents", json!(1), json!(0), 2).await.unwrap();
        assert!(why.contains("changed meanwhile, to 2"), "{why}");
        // What the whole settings refuse is refused here too.
        let why = change(&mut one, Some(&p), "/commit/tag", json!("{id}: "), json!("TAG "), 3).await;
        assert!(why.is_some(), "a commit tag without the id was saved");
        assert!(change(&mut one, Some(&p), "/no/such", json!(1), json!(2), 4).await.unwrap().contains("no setting"));

        let kept = open(&mut connect().await, &shop).await.meta.settings;
        assert_eq!((kept.worktree_agents, kept.review_rounds), (2, 5));
        assert!(kept.commit.tag.contains("{id}"));
        let other = open(&mut connect().await, &blog).await.meta.settings;
        assert_eq!((other.worktree_agents, other.review_rounds), (1, 3), "the other project is untouched");

        // The all-projects limit is its own setting.
        assert_eq!(change(&mut one, None, "/agents/max_workers", json!(3), json!(4), 5).await, None);
        one.link.send(ClientMsg::GetConfig);
        let DaemonMsg::Config { settings, .. } = next(&mut one, "Config", |m| matches!(m, DaemonMsg::Config { .. })).await else { unreachable!() };
        assert_eq!(settings.agents.max_workers, 4);
        // Every Config is followed by what waits for a restart.
        next(&mut one, "RestartPending", |m| matches!(m, DaemonMsg::RestartPending { .. })).await;
    });
    // And it is what a new daemon reads.
    drop(daemon);
    let daemon = Daemon { child: Command::new(exe("tasktraild")).spawn().unwrap() };
    rt.block_on(async {
        let kept = open(&mut connect().await, &shop).await.meta.settings;
        assert_eq!((kept.worktree_agents, kept.review_rounds), (2, 5));
    });
    drop(daemon);
    let _ = std::fs::remove_dir_all(&root);
}

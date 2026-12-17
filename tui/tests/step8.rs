//! Build step 8, end to end against a real daemon: a merge that would bring other tasks'
//! work asks first and can bring only the task's own commits; a merged card reopens with
//! its worktree made again, and its placements show the newer commits.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use tasktrail_client::conn::{self, Connected};
use tasktrail_proto::{CardMeta, CardStage, ClientKind, ClientMsg, DaemonMsg, MergeMode, PlacementState, ProjectView, WorkChoice};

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
    tokio::time::timeout(Duration::from_secs(60), async {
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

/// Waits until the card's placement in `branch` matches.
async fn placed(c: &mut Connected, what: &str, branch: &str, pred: impl Fn(&PlacementState) -> bool) -> CardMeta {
    match next(c, what, |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.placement(branch).is_some_and(|p| pred(&p.state)))).await {
        DaemonMsg::CardChanged { card, .. } => card,
        _ => unreachable!(),
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn commit(dir: &Path, file: &str, text: &str, msg: &str) {
    std::fs::write(dir.join(file), text).unwrap();
    git(dir, &["add", file]);
    git(dir, &["commit", "-q", "-m", msg]);
}

#[test]
fn own_commits_only_and_reopen() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-step8-{tag}"));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let origin = root.join("origin.git");
    git(&root, &["init", "-q", "--bare", "-b", "main", &origin.display().to_string()]);
    let repo = root.join("app");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "t@example.com"]);
    git(&repo, &["config", "user.name", "t"]);
    git(&repo, &["config", "core.autocrlf", "false"]);
    git(&repo, &["remote", "add", "origin", &origin.display().to_string()]);
    commit(&repo, "a.txt", "one\n", "first");
    // dev holds another task's work that isn't approved for main.
    git(&repo, &["branch", "dev"]);
    git(&repo, &["checkout", "-q", "dev"]);
    commit(&repo, "other.txt", "other\n", "#TT-OTHER1: unapproved report");
    git(&repo, &["checkout", "-q", "main"]);
    git(&repo, &["push", "-q", "origin", "main", "dev"]);

    let fake = root.join("fake-claude.cmd");
    std::fs::write(&fake, "@echo off\r\n").unwrap();
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-step8-{tag}.sock"));
    std::env::set_var("TASKTRAIL_DATA", root.join("data"));
    std::env::set_var("TASKTRAIL_PORT_REGISTRY", root.join("port-blocks.txt"));
    std::env::set_var("TASKTRAIL_VIVASYNC_CONFIG", root.join("vivasync.json"));
    std::env::set_var("TASKTRAIL_CLAUDE", &fake);
    // Claude Code's config (trust entries) stays in the test's folder, not in ~/.claude.json.
    std::env::set_var("CLAUDE_CONFIG_DIR", root.join("claude-home"));
    std::env::set_var("TASKTRAIL_NO_TOAST", "1");
    std::env::set_var("TASKTRAIL_NO_OPEN", "1");
    std::env::set_var("TASKTRAIL_IDLE_EXIT", "30");

    let _daemon = Daemon { child: Command::new(exe("tasktraild")).spawn().unwrap() };
    std::thread::sleep(Duration::from_millis(300));
    let tt = |args: &[&str]| {
        let out = Command::new(exe("tasktrail")).current_dir(&repo).args(args).output().unwrap();
        assert!(out.status.success(), "tasktrail {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    tt(&["init"]);
    tt(&["board", "add", "dev", "--stage", "dev"]);
    tt(&["board", "add", "main", "--stage", "staging"]);

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let mut c = connect().await;
        c.link.send(ClientMsg::OpenProject { path: repo.display().to_string() });
        let DaemonMsg::ProjectOpened { project } = next(&mut c, "ProjectOpened", |m| matches!(m, DaemonMsg::ProjectOpened { .. })).await else {
            unreachable!()
        };
        let ProjectView { meta, .. } = project;
        let p = meta.id;
        c.link.send(ClientMsg::CreateCard { project: p.clone(), title: "Login form".into(), story: String::new(), request: None, id: None });
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "CardChanged", |m| matches!(m, DaemonMsg::CardChanged { .. })).await else {
            unreachable!()
        };
        let id = card.id;
        let choice = WorkChoice::New { source: "dev".into(), branch: "feature/login".into(), prefix: "feature".into() };
        c.link.send(ClientMsg::StartWork { project: p.clone(), card: id.clone(), choice });
        next(&mut c, "WorkDone", |m| matches!(m, DaemonMsg::WorkDone { .. })).await;
        let tree = root.join("app.feature-login");
        commit(&tree, "login.txt", "form\n", &format!("#{id}: login form"));
        commit(&tree, "login.txt", "form v2\n", "untagged follow-up");
        let fork = git(&repo, &["rev-parse", "dev"]);

        // Into dev (its source): nothing foreign comes along, so it merges right away.
        c.link.send(ClientMsg::MoveCard { project: p.clone(), card: id.clone(), board: "dest:dev".into(), index: None });
        placed(&mut c, "merged into dev", "dev", |s| matches!(s, PlacementState::Merged { .. })).await;

        // Into main: dev's other work would come too, so it asks.
        c.link.send(ClientMsg::MoveCard { project: p.clone(), card: id.clone(), board: "dest:main".into(), index: None });
        let DaemonMsg::MergeChoice { own, other, branch, .. } = next(&mut c, "MergeChoice", |m| matches!(m, DaemonMsg::MergeChoice { .. })).await else {
            unreachable!()
        };
        assert_eq!(branch, "main");
        assert_eq!(other.iter().map(|c| c.subject.as_str()).collect::<Vec<_>>(), ["#TT-OTHER1: unapproved report"]);
        assert_eq!(own.len(), 2, "{own:?}");
        assert_eq!(git(&repo, &["log", "-1", "--format=%s", "main"]), "first", "nothing merged before the choice");

        c.link.send(ClientMsg::MergeCard { project: p.clone(), card: id.clone(), board: "dest:main".into(), mode: MergeMode::OwnCommits, with: vec![] });
        let card = placed(&mut c, "own commits merged into main", "main", |s| matches!(s, PlacementState::Merged { .. })).await;
        let pl = card.placement("main").unwrap();
        assert_eq!(pl.picked.as_ref().unwrap().branch, "feature/login-only-main");
        assert_eq!(git(&repo, &["log", "-1", "--format=%s", "main"]), "Merge branch 'feature/login-only-main' into main");
        assert_eq!(std::fs::read_to_string(repo.join("login.txt")).unwrap(), "form v2\n");
        assert!(!repo.join("other.txt").exists(), "the other task's work stayed out of main");
        let deadline = Instant::now() + Duration::from_secs(10);
        while tree.exists() {
            assert!(Instant::now() < deadline, "the task worktree was not removed after the first merge");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        // Reopen: back to Work in Progress, the worktree is made again, the fork point stays.
        c.link.send(ClientMsg::MoveCard { project: p.clone(), card: id.clone(), board: "wip".into(), index: None });
        let card = next(&mut c, "back in WiP", |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.stage == CardStage::WorkInProgress)).await;
        let DaemonMsg::CardChanged { card, .. } = card else { unreachable!() };
        next(&mut c, "reopened", |m| matches!(m, DaemonMsg::WorkDone { .. })).await;
        assert!(tree.exists(), "{}", tree.display());
        assert_eq!(card.workspace.as_ref().unwrap().fork_point.as_ref().unwrap().commit, fork);
        assert_eq!(card.placements.len(), 2, "its placements stay");

        // A fix after the merge: both placements show newer commits on the next check.
        commit(&tree, "login.txt", "form v3\n", &format!("#{id}: fix"));
        c.link.send(ClientMsg::Refresh { project: p.clone() });
        next(&mut c, "newer commits", |m| {
            matches!(m, DaemonMsg::CardChanged { card, .. }
                if card.placement("dev").is_some_and(|p| p.newer_commits) && card.placement("main").is_some_and(|p| p.newer_commits))
        })
        .await;

        c.link.send(ClientMsg::GetCard { project: p.clone(), card: id.clone() });
        let DaemonMsg::CardDetail { timeline, .. } = next(&mut c, "CardDetail", |m| matches!(m, DaemonMsg::CardDetail { .. })).await else {
            unreachable!()
        };
        assert!(timeline.iter().any(|e| e.kind == "reopened"), "{timeline:?}");
        assert!(timeline.iter().any(|e| e.kind == "merge" && e.detail.contains("only the task's own commits")), "{timeline:?}");
    });
    drop(rt);
    let _ = std::fs::remove_dir_all(&root);
}

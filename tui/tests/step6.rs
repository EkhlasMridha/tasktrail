//! Build step 6, end to end against a real daemon: moving a card to destination boards
//! merges its branch there (in a side worktree, never pushed), conflicts wait on the card
//! and are committed after resolving, and refresh sees pushes and merges made by hand.
//!
//! `origin` is a bare repo next to the project; Claude is a fake that just exits.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use tasktrail_client::conn::{self, Connected};
use tasktrail_proto::{CardMeta, ClientKind, ClientMsg, DaemonMsg, PlacementState, ProjectView, WorkChoice};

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
fn moving_to_destinations_merges_and_tracks_the_task() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-step6-{tag}"));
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
    git(&repo, &["branch", "dev"]);
    git(&repo, &["branch", "release"]);
    git(&repo, &["push", "-q", "origin", "main", "dev", "release"]);

    let fake = root.join("fake-claude.cmd");
    std::fs::write(&fake, "@echo off\r\n").unwrap();
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-step6-{tag}.sock"));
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
    tt(&["board", "add", "release", "--stage", "production"]);

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let mut c = connect().await;
        c.link.send(ClientMsg::OpenProject { path: repo.display().to_string() });
        let DaemonMsg::ProjectOpened { project } = next(&mut c, "ProjectOpened", |m| matches!(m, DaemonMsg::ProjectOpened { .. })).await else {
            unreachable!()
        };
        let ProjectView { meta, .. } = project;
        let p = meta.id;
        c.link.send(ClientMsg::CreateCard { project: p.clone(), title: "Merge me".into(), story: String::new(), request: None, id: None });
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "CardChanged", |m| matches!(m, DaemonMsg::CardChanged { .. })).await else {
            unreachable!()
        };
        let id = card.id;

        // No branch yet: a destination refuses it.
        c.link.send(ClientMsg::MoveCard { project: p.clone(), card: id.clone(), board: "dest:dev".into(), index: None });
        let DaemonMsg::Error { message } = next(&mut c, "error: no branch", |m| matches!(m, DaemonMsg::Error { .. })).await else {
            unreachable!()
        };
        assert!(message.contains("no branch"), "{message}");

        let choice = WorkChoice::New { source: "dev".into(), branch: "feature/merge-me".into(), prefix: "feature".into() };
        c.link.send(ClientMsg::StartWork { project: p.clone(), card: id.clone(), choice });
        next(&mut c, "WorkDone", |m| matches!(m, DaemonMsg::WorkDone { .. })).await;
        let tree = root.join("app.feature-merge-me");
        assert!(tree.exists(), "{}", tree.display());
        commit(&tree, "b.txt", "task\n", "task work");
        commit(&tree, "a.txt", "task side\n", "task change");

        // Into dev: merged locally (not pushed); the card lives on dev now and its
        // worktree is gone (TaskTrail made it), the branch stays.
        c.link.send(ClientMsg::MoveCard { project: p.clone(), card: id.clone(), board: "dest:dev".into(), index: None });
        let card = placed(&mut c, "merged into dev", "dev", |s| matches!(s, PlacementState::Merged { .. })).await;
        let PlacementState::Merged { commit: m } = &card.placement("dev").unwrap().state else { unreachable!() };
        assert_eq!(&git(&repo, &["rev-parse", "dev"]), m);
        assert_eq!(git(&repo, &["log", "-1", "--format=%s", "dev"]), "Merge branch 'feature/merge-me' into dev");
        next(&mut c, "home on dev", |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.home_board == "dest:dev")).await;
        let deadline = Instant::now() + Duration::from_secs(10);
        while tree.exists() {
            assert!(Instant::now() < deadline, "the task worktree was not removed");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(!git(&repo, &["branch", "--list", "feature/merge-me"]).is_empty());

        // Into main (checked out in the primary checkout), which changed a.txt too: a
        // conflict waits on the card; resolving it in the merge worktree and C commits.
        commit(&repo, "a.txt", "main side\n", "main change");
        git(&repo, &["push", "-q", "origin", "main"]);
        c.link.send(ClientMsg::MoveCard { project: p.clone(), card: id.clone(), board: "dest:main".into(), index: None });
        let card = placed(&mut c, "conflicts", "main", |s| matches!(s, PlacementState::Conflicts { count: 1 })).await;
        let wt = PathBuf::from(card.placement("main").unwrap().merge_worktree.clone().unwrap());
        assert_eq!(git(&repo, &["log", "-1", "--format=%s", "main"]), "main change", "main is untouched while conflicted");
        c.link.send(ClientMsg::FinishMerge { project: p.clone(), card: id.clone(), branch: "main".into() });
        placed(&mut c, "still conflicts", "main", |s| matches!(s, PlacementState::Conflicts { .. })).await;
        std::fs::write(wt.join("a.txt"), "both\n").unwrap();
        git(&wt, &["add", "a.txt"]);
        c.link.send(ClientMsg::FinishMerge { project: p.clone(), card: id.clone(), branch: "main".into() });
        placed(&mut c, "merged into main", "main", |s| matches!(s, PlacementState::Merged { .. })).await;
        assert_eq!(std::fs::read_to_string(repo.join("a.txt")).unwrap(), "both\n", "the clean primary checkout moved forward");
        assert!(!wt.exists());

        // Pushed by hand, and merged into release outside TaskTrail: refresh sees both.
        git(&repo, &["push", "-q", "origin", "dev"]);
        git(&repo, &["push", "-q", "origin", "main:release"]);
        c.link.send(ClientMsg::Refresh { project: p.clone() });
        let card = next(&mut c, "pushed and found", |m| {
            matches!(m, DaemonMsg::CardChanged { card, .. }
                if card.placement("dev").is_some_and(|p| matches!(p.state, PlacementState::Pushed { .. }))
                && card.placement("release").is_some_and(|p| p.state == PlacementState::Found))
        })
        .await;
        let DaemonMsg::CardChanged { card, .. } = card else { unreachable!() };
        // main itself wasn't pushed: its merge is still local.
        assert!(matches!(card.placement("main").unwrap().state, PlacementState::Merged { .. }), "{:?}", card.placement("main"));

        // The timeline tells the story.
        c.link.send(ClientMsg::GetCard { project: p.clone(), card: id.clone() });
        let DaemonMsg::CardDetail { timeline, .. } = next(&mut c, "CardDetail", |m| matches!(m, DaemonMsg::CardDetail { .. })).await else {
            unreachable!()
        };
        let kinds: Vec<&str> = timeline.iter().map(|e| e.kind.as_str()).collect();
        for k in ["workspace", "merge", "merged", "conflicts", "pushed", "found"] {
            assert!(kinds.contains(&k), "{kinds:?}");
        }

        // The card's shell log (session 0) shows the git commands TaskTrail ran for it.
        c.link.send(ClientMsg::GetSessionLog { project: p.clone(), card: id.clone(), n: 0 });
        let DaemonMsg::SessionLog { text, .. } = next(&mut c, "shell log", |m| matches!(m, DaemonMsg::SessionLog { n: 0, .. })).await else {
            unreachable!()
        };
        let text = text.expect("the shell log reads");
        assert!(text.contains("$ git -C") && text.contains("merge") && text.contains("exit 0"), "{text}");
    });
    drop(rt);
    let _ = std::fs::remove_dir_all(&root);
}

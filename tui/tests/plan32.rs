//! PLAN-32, end to end against a real daemon and git: deleting a card with what it made
//! goes through a background job; parts that would lose work are kept unless ticked with
//! their warning; a forced delete keeps a backup that brings the branch back; and a card
//! being deleted stays gone across a daemon restart.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use tasktrail_client::conn::{self, Connected};
use tasktrail_proto::{ClientKind, ClientMsg, DaemonMsg, DeleteParts, Job, JobAction, JobState, WorkChoice};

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

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}


fn has_ref(repo: &Path, r: &str) -> bool {
    Command::new("git").arg("-C").arg(repo).args(["rev-parse", "--verify", "-q", r]).output().unwrap().status.success()
}

/// A clone of `original` with a worktree on `branch`; its worktree folder.
async fn card_with_worktree(c: &mut Connected, p: &str, original: &str, branch: &str) -> (String, PathBuf) {
    let choice = WorkChoice::New { source: "main".into(), branch: branch.into(), prefix: "feature".into() };
    c.link.send(ClientMsg::CloneCard { project: p.into(), card: original.into(), board: "planning".into(), choice: Some(choice) });
    let want = branch.to_string();
    let DaemonMsg::CardChanged { card, .. } = next(c, "the clone", move |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.workspace.as_ref().is_some_and(|w| w.branch == want) && !card.workspace.as_ref().unwrap().worktree.is_empty())).await else { unreachable!() };
    let id = card.id.clone();
    let done = id.clone();
    next(c, "the clone's worktree", move |m| matches!(m, DaemonMsg::WorkDone { card, .. } if *card == done)).await;
    c.link.send(ClientMsg::GetCard { project: p.into(), card: id.clone() });
    let want = id.clone();
    let DaemonMsg::CardDetail { card, .. } = next(c, "CardDetail", move |m| matches!(m, DaemonMsg::CardDetail { card, .. } if card.id == want)).await else { unreachable!() };
    let tree = PathBuf::from(&card.workspace.unwrap().worktree);
    assert!(tree.exists());
    (id, tree)
}

/// Waits until the job for `card` has finished; returns it.
async fn finished(c: &mut Connected, card: &str) -> Job {
    let want = card.to_string();
    let DaemonMsg::Jobs { jobs } = next(c, &format!("{card}'s finished job"), move |m| matches!(m, DaemonMsg::Jobs { jobs } if jobs.iter().any(|j| j.card == want && matches!(j.state, JobState::Done | JobState::Failed)))).await else { unreachable!() };
    jobs.into_iter().find(|j| j.card == card).unwrap()
}

#[test]
fn deleting_cards_through_background_jobs() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-plan32-{tag}"));
    let _ = std::fs::remove_dir_all(&root);
    let repo = root.join("app");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "t@example.com"]);
    git(&repo, &["config", "user.name", "t"]);
    std::fs::write(repo.join("README.md"), "app\n").unwrap();
    std::fs::write(repo.join(".gitignore"), "node_modules\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "first"]);

    let data = root.join("data");
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-plan32-{tag}.sock"));
    std::env::set_var("TASKTRAIL_DATA", &data);
    std::env::set_var("TASKTRAIL_PORT_REGISTRY", root.join("port-blocks.txt"));
    std::env::set_var("TASKTRAIL_VIVASYNC_CONFIG", root.join("vivasync.json"));
    let fake = root.join("fake-claude.cmd");
    std::fs::write(&fake, "@echo off\r\nexit /b 1\r\n").unwrap();
    std::env::set_var("TASKTRAIL_CLAUDE", &fake);
    std::env::set_var("CLAUDE_CONFIG_DIR", root.join("claude-home"));
    std::env::set_var("TASKTRAIL_NO_TOAST", "1");
    std::env::set_var("TASKTRAIL_NO_OPEN", "1");
    std::env::set_var("TASKTRAIL_IDLE_EXIT", "30");

    let daemon = Daemon { child: Command::new(exe("tasktraild")).spawn().unwrap() };
    std::thread::sleep(Duration::from_millis(300));
    let out = Command::new(exe("tasktrail")).current_dir(&repo).arg("init").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let out = Command::new(exe("tasktrail")).current_dir(&repo).args(["board", "add", "main", "--stage", "production"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let (p, doomed, original) = rt.block_on(async {
        let mut c = connect().await;
        c.link.send(ClientMsg::OpenProject { path: repo.display().to_string() });
        let DaemonMsg::ProjectOpened { project: view } = next(&mut c, "ProjectOpened", |m| matches!(m, DaemonMsg::ProjectOpened { .. })).await else { unreachable!() };
        let p = view.meta.id.clone();
        c.link.send(ClientMsg::CreateCard { project: p.clone(), title: "Invoice export".into(), story: "Export invoices.".into(), request: None, id: None });
        let DaemonMsg::CardChanged { card: original, .. } = next(&mut c, "the card", |m| matches!(m, DaemonMsg::CardChanged { .. })).await else { unreachable!() };
        let original = original.id;

        // 1. Unmerged work and uncommitted changes, everything ticked without the warning:
        //    both are kept, and the job's line says so (decision 23).
        let (a, tree_a) = card_with_worktree(&mut c, &p, &original, "feature/a").await;
        std::fs::write(tree_a.join("a.txt"), "work").unwrap();
        git(&tree_a, &["add", "."]);
        git(&tree_a, &["commit", "-q", "-m", "a"]);
        std::fs::write(tree_a.join("dirty.txt"), "not committed").unwrap();
        c.link.send(ClientMsg::DeleteCard { project: p.clone(), card: a.clone(), parts: DeleteParts::all() });
        let gone = a.clone();
        next(&mut c, "A removed", move |m| matches!(m, DaemonMsg::CardRemoved { card, .. } if *card == gone)).await;
        let job = finished(&mut c, &a).await;
        assert_eq!(job.state, JobState::Done, "{job:?}");
        assert!(tree_a.exists() && has_ref(&repo, "refs/heads/feature/a"), "{job:?}");
        assert!(job.summary().contains("kept the folder"), "{}", job.summary());
        assert!(!data.join("projects").join(&p).join("cards").join(&a).exists());

        // 2. Nothing unsaved: the folder (with a node_modules link to a canary) and the
        //    branch go; the canary stays.
        let (b, tree_b) = card_with_worktree(&mut c, &p, &original, "feature/b").await;
        let canary = root.join("store-copy");
        std::fs::create_dir_all(&canary).unwrap();
        std::fs::write(canary.join("keep.js"), "keep").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&canary, tree_b.join("node_modules")).unwrap();
        git(&repo, &["merge", "-q", "--no-ff", "-m", "merge b", "feature/b"]);
        c.link.send(ClientMsg::DeleteCard { project: p.clone(), card: b.clone(), parts: DeleteParts::all() });
        let job = finished(&mut c, &b).await;
        assert_eq!(job.state, JobState::Done, "{job:?}");
        assert!(job.kept.is_empty(), "{job:?}");
        assert!(!tree_b.exists() && !has_ref(&repo, "refs/heads/feature/b"));
        assert!(canary.join("keep.js").exists(), "the remover never follows a link");

        // 3. Ticked with the warnings: both go, after a backup that `u` restores.
        let (d, tree_d) = card_with_worktree(&mut c, &p, &original, "feature/d").await;
        std::fs::write(tree_d.join("d.txt"), "work").unwrap();
        git(&tree_d, &["add", "."]);
        git(&tree_d, &["commit", "-q", "-m", "d"]);
        std::fs::write(tree_d.join("dirty.txt"), "changes").unwrap();
        c.link.send(ClientMsg::DeleteCard { project: p.clone(), card: d.clone(), parts: DeleteParts { force_worktree: true, force_branch: true, ..DeleteParts::all() } });
        let job = finished(&mut c, &d).await;
        assert_eq!(job.state, JobState::Done, "{job:?}");
        assert!(!tree_d.exists() && !has_ref(&repo, "refs/heads/feature/d"), "{job:?}");
        assert!(job.restorable && has_ref(&repo, &format!("refs/tasktrail/deleted/{d}/feature/d")), "{job:?}");
        c.link.send(ClientMsg::JobAction { job: job.id.clone(), action: JobAction::Restore });
        next(&mut c, "the restore", |m| matches!(m, DaemonMsg::Notice { text } if text.contains("is back as feature/d"))).await;
        assert!(has_ref(&repo, "refs/heads/feature/d"));
        assert!(!has_ref(&repo, &format!("refs/tasktrail/deleted/{d}/feature/d")));

        // 4. A card whose folder can't move to the trash (here: something else is where
        //    the trash folder goes; on Windows, a session file still open): it is marked,
        //    and stays gone across a restart.
        c.link.send(ClientMsg::CreateCard { project: p.clone(), title: "Doomed".into(), story: String::new(), request: None, id: None });
        let DaemonMsg::CardChanged { card: doomed, .. } = next(&mut c, "the doomed card", |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.title == "Doomed")).await else { unreachable!() };
        let trash = data.join("projects").join(&p).join(".trash");
        let _ = std::fs::remove_dir_all(&trash);
        std::fs::write(&trash, "in the way").unwrap();
        c.link.send(ClientMsg::DeleteCard { project: p.clone(), card: doomed.id.clone(), parts: DeleteParts::default() });
        let gone = doomed.id.clone();
        next(&mut c, "the doomed card removed", move |m| matches!(m, DaemonMsg::CardRemoved { card, .. } if *card == gone)).await;
        (p, doomed.id, original)
    });
    drop(daemon);
    let card_json = data.join("projects").join(&p).join("cards").join(&doomed).join("card.json");
    assert!(std::fs::read_to_string(&card_json).unwrap().contains("\"deleting\""), "the card is marked while it can't move");
    std::fs::remove_file(data.join("projects").join(&p).join(".trash")).unwrap();
    let _daemon = Daemon { child: Command::new(exe("tasktraild")).spawn().unwrap() };
    rt.block_on(async {
        let mut c = connect().await;
        c.link.send(ClientMsg::OpenProject { path: repo.display().to_string() });
        let DaemonMsg::ProjectOpened { project: view } = next(&mut c, "ProjectOpened again", |m| matches!(m, DaemonMsg::ProjectOpened { .. })).await else { unreachable!() };
        assert!(!view.cards.iter().any(|c| c.id == doomed), "a deleted card never comes back");
        // The resumed job finishes the move and the removal.
        c.link.send(ClientMsg::GetJobs);
        let job = finished(&mut c, &doomed).await;
        assert_eq!(job.state, JobState::Done, "{job:?}");
        assert!(!data.join("projects").join(&p).join("cards").join(&doomed).exists());

        // 5. The checks the dialog shows, and the command line with them.
        let (e, tree_e) = card_with_worktree(&mut c, &p, &original, "feature/e").await;
        std::fs::write(tree_e.join("e.txt"), "work").unwrap();
        git(&tree_e, &["add", "."]);
        git(&tree_e, &["commit", "-q", "-m", "e"]);
        c.link.send(ClientMsg::DeletePreview { project: p.clone(), card: e.clone() });
        let want = e.clone();
        let DaemonMsg::DeletePreview { preview, .. } = next(&mut c, "the preview", move |m| matches!(m, DaemonMsg::DeletePreview { card, preview, .. } if *card == want && preview.sized)).await else { unreachable!() };
        assert!(preview.worktree.present && preview.worktree.can && preview.worktree.warning.is_none(), "{preview:?}");
        assert!(preview.worktree.size.is_some_and(|s| s > 0), "{preview:?}");
        assert!(preview.branch.warning.as_deref().is_some_and(|w| w.contains("only here")), "{preview:?}");
        assert!(preview.branch.loses.as_deref().is_some_and(|l| l.ends_with("only here")), "{preview:?}");
        assert!(preview.branch.needs_folder);
        let cli = |args: &[&str]| {
            let out = Command::new(exe("tasktrail")).current_dir(&repo).args(args).output().unwrap();
            (out.status.success(), String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr))
        };
        let n = e.trim_start_matches("TT-");
        let (ok, out) = cli(&["task", "delete", n, "--yes", "--all", "--wait"]);
        assert!(ok, "{out}");
        assert!(out.contains("deleted") && out.contains("branch: kept:"), "{out}");
        assert!(has_ref(&repo, "refs/heads/feature/e") && !tree_e.exists(), "{out}");
        let (f, tree_f) = card_with_worktree(&mut c, &p, &original, "feature/f").await;
        std::fs::write(tree_f.join("f.txt"), "work").unwrap();
        git(&tree_f, &["add", "."]);
        git(&tree_f, &["commit", "-q", "-m", "f"]);
        let (ok, out) = cli(&["task", "delete", f.trim_start_matches("TT-"), "--yes", "--all", "--force", "--wait"]);
        assert!(ok, "{out}");
        assert!(!has_ref(&repo, "refs/heads/feature/f"), "{out}");
        let (ok, out) = cli(&["deleted", "list"]);
        assert!(ok && out.contains("feature/f"), "{out}");
        let (ok, out) = cli(&["deleted", "restore", &f]);
        assert!(ok && out.contains("is back as feature/f"), "{out}");
        assert!(has_ref(&repo, "refs/heads/feature/f"));
    });
    let _ = std::fs::remove_dir_all(&root);
}

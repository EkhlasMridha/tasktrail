//! Build step 7, end to end against a real daemon: an open merge's conflicts load into
//! the built-in resolver, Claude (a fake that prints a fixed answer) resolves them, the
//! choices are kept for later, and committing writes the files and finishes the merge.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use tasktrail_client::conn::{self, Connected};
use tasktrail_proto::{CardMeta, ClientKind, ClientMsg, DaemonMsg, MergeProgress, PlacementState, ProjectView, WorkChoice};
use tasktrail_resolver::{Choice, Resolver};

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
fn the_built_in_resolver_resolves_and_commits_a_merge() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-step7-{tag}"));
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
    commit(&repo, "a.txt", "top\none\nend\n", "first");
    git(&repo, &["push", "-q", "origin", "main"]);

    // Claude: one custom resolution for a.txt, whatever it is asked.
    let fake = root.join("fake-claude.cmd");
    let answer = r#"{"type":"result","is_error":false,"session_id":"s-7","total_cost_usd":0.01,"result":"ok","structured_output":{"reply":"Combined both sides.","resolutions":[{"path":"a.txt","conflict":1,"resolution":"custom","text":"main and task","reason":"keeps both changes"}]}}"#;
    std::fs::write(&fake, format!("@echo off\r\necho {answer}\r\n")).unwrap();
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-step7-{tag}.sock"));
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
        c.link.send(ClientMsg::CreateCard { project: p.clone(), title: "Resolve me".into(), story: String::new(), request: None, id: None });
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "CardChanged", |m| matches!(m, DaemonMsg::CardChanged { .. })).await else {
            unreachable!()
        };
        let id = card.id;
        let choice = WorkChoice::New { source: "main".into(), branch: "feature/resolve-me".into(), prefix: "feature".into() };
        c.link.send(ClientMsg::StartWork { project: p.clone(), card: id.clone(), choice });
        next(&mut c, "WorkDone", |m| matches!(m, DaemonMsg::WorkDone { .. })).await;
        let tree = root.join("app.feature-resolve-me");
        commit(&tree, "a.txt", "top\ntask\nend\n", "task change");
        commit(&repo, "a.txt", "top\nmain\nend\n", "main change");
        git(&repo, &["push", "-q", "origin", "main"]);

        c.link.send(ClientMsg::MoveCard { project: p.clone(), card: id.clone(), board: "dest:main".into(), index: None });
        placed(&mut c, "conflicts", "main", |s| matches!(s, PlacementState::Conflicts { count: 1 })).await;

        // The resolver loads the conflicts: left is main, right is the task.
        let open = |c: &mut Connected| c.link.send(ClientMsg::OpenResolver { project: p.clone(), card: id.clone(), branch: "main".into() });
        open(&mut c);
        let DaemonMsg::ResolverOpened { session, saved, .. } = next(&mut c, "ResolverOpened", |m| matches!(m, DaemonMsg::ResolverOpened { .. })).await else {
            unreachable!()
        };
        assert!(saved.is_none());
        assert_eq!((session.task.as_str(), session.into.as_str(), session.files.len()), ("feature/resolve-me", "main", 1));
        assert_eq!(session.files[0].block_lines(0), ["main", "task"]);
        let mut r = Resolver::new(session, None);

        // Claude resolves it (with the default model).
        c.link.send(ClientMsg::ResolveWithClaude {
            project: p.clone(),
            card: id.clone(),
            branch: "main".into(),
            conflicts: r.session.describe(),
            instruction: Some("keep both".into()),
            session: None,
            model: None,
        });
        let DaemonMsg::ResolverFixes { result, .. } = next(&mut c, "ResolverFixes", |m| matches!(m, DaemonMsg::ResolverFixes { .. })).await else {
            unreachable!()
        };
        let out = result.expect("Claude's answer");
        assert_eq!((out.session.as_str(), out.reply.as_str()), ("s-7", "Combined both sides."));
        assert_eq!(r.apply_fixes(out, None), 1);
        assert_eq!(r.current().choice(0), Choice::Edited);

        // Kept for later: opening again brings the choices back.
        let progress = MergeProgress::of(&r.session, Some(r.place())).unwrap();
        c.link.send(ClientMsg::SaveResolver { project: p.clone(), card: id.clone(), branch: "main".into(), progress: Some(progress.clone()) });
        open(&mut c);
        let DaemonMsg::ResolverOpened { saved, .. } = next(&mut c, "ResolverOpened again", |m| matches!(m, DaemonMsg::ResolverOpened { .. })).await else {
            unreachable!()
        };
        assert_eq!(saved.as_ref(), Some(&progress));

        // Commit: the file is written, the merge committed and main moved forward.
        c.link.send(ClientMsg::ResolveCommit { project: p.clone(), card: id.clone(), branch: "main".into(), progress });
        let card = placed(&mut c, "merged into main", "main", |s| matches!(s, PlacementState::Merged { .. })).await;
        let PlacementState::Merged { commit: m } = &card.placement("main").unwrap().state else { unreachable!() };
        assert_eq!(&git(&repo, &["rev-parse", "main"]), m);
        assert_eq!(git(&repo, &["log", "-1", "--format=%s", "main"]), "Merge branch 'feature/resolve-me' into main");
        assert_eq!(std::fs::read_to_string(repo.join("a.txt")).unwrap(), "top\nmain and task\nend\n");

        // The saved choices are gone, and the timeline says how it was resolved.
        let saved = root.join("data").join("projects").join(&p).join("cards").join(&id).join("resolve-main.json");
        assert!(!saved.exists(), "{}", saved.display());
        c.link.send(ClientMsg::GetCard { project: p.clone(), card: id.clone() });
        let DaemonMsg::CardDetail { timeline, .. } = next(&mut c, "CardDetail", |m| matches!(m, DaemonMsg::CardDetail { .. })).await else {
            unreachable!()
        };
        assert!(timeline.iter().any(|e| e.kind == "resolved" && e.detail.contains("built-in resolver")), "{timeline:?}");
    });
    drop(rt);
    let _ = std::fs::remove_dir_all(&root);
}

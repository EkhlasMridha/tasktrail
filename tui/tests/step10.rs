//! Build step 10, end to end against a real daemon: a task also opened in another repo
//! of its linked group (same branch, same port block), merged in both repos, then
//! cleaned up (worktrees, local branches and the port block go; refused before it lands).

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use tasktrail_client::conn::{self, Connected};
use tasktrail_proto::{ClientKind, ClientMsg, DaemonMsg, Group, GroupRepo, Groups, PlacementState, ProjectView, WorkChoice};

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

fn repo(root: &Path, name: &str) -> PathBuf {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q", "-b", "main"]);
    git(&dir, &["config", "user.email", "t@example.com"]);
    git(&dir, &["config", "user.name", "t"]);
    git(&dir, &["config", "core.autocrlf", "false"]);
    commit(&dir, ".gitignore", ".env*\n", "first");
    git(&dir, &["branch", "dev"]);
    std::fs::write(dir.join(".env.local.dev"), "PORT=3000\n").unwrap();
    dir
}

#[test]
fn linked_repos_and_cleanup() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-step10-{tag}"));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let app = repo(&root, "app");
    let inv = repo(&root, "inv");
    let registry = root.join("port-blocks.txt");
    let fake = root.join("fake-claude.cmd");
    std::fs::write(&fake, "@echo off\r\n").unwrap();
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-step10-{tag}.sock"));
    std::env::set_var("TASKTRAIL_DATA", root.join("data"));
    std::env::set_var("TASKTRAIL_PORT_REGISTRY", &registry);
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
        let out = Command::new(exe("tasktrail")).current_dir(&app).args(args).output().unwrap();
        assert!(out.status.success(), "tasktrail {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    tt(&["init"]);
    tt(&["board", "add", "dev", "--stage", "dev"]);

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let mut c = connect().await;
        let mut g = Group { parent: "app".into(), ..Default::default() };
        for (name, dir) in [("app", &app), ("inv", &inv)] {
            g.repos.insert(name.into(), GroupRepo { remote: name.into(), paths: vec![dir.display().to_string()], dev: Some("yarn dev".into()), ..Default::default() });
        }
        let mut groups = Groups::default();
        groups.insert("fin".into(), g);
        c.link.send(ClientMsg::SetGroups { groups });
        next(&mut c, "Config", |m| matches!(m, DaemonMsg::Config { groups, .. } if !groups.is_empty())).await;

        c.link.send(ClientMsg::OpenProject { path: app.display().to_string() });
        let DaemonMsg::ProjectOpened { project } = next(&mut c, "ProjectOpened", |m| matches!(m, DaemonMsg::ProjectOpened { .. })).await else { unreachable!() };
        let ProjectView { meta, .. } = project;
        let p = meta.id;
        c.link.send(ClientMsg::CreateCard { project: p.clone(), title: "Login".into(), story: String::new(), request: None, id: None });
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "CardChanged", |m| matches!(m, DaemonMsg::CardChanged { .. })).await else { unreachable!() };
        let id = card.id;
        let branch = "feature/dev@login";
        let choice = WorkChoice::New { source: "dev".into(), branch: branch.into(), prefix: "feature".into() };
        c.link.send(ClientMsg::StartWork { project: p.clone(), card: id.clone(), choice });
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "workspace", |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.workspace.is_some())).await else { unreachable!() };
        next(&mut c, "WorkDone", |m| matches!(m, DaemonMsg::WorkDone { .. })).await;
        let ws = card.workspace.unwrap();
        assert!(std::fs::read_to_string(&registry).unwrap().contains(branch));
        commit(Path::new(&ws.worktree), "login.txt", "app side\n", "login in app");

        // Also open in inv: the same branch, from the same-named source, the same block.
        c.link.send(ClientMsg::OpenAlso { project: p.clone(), card: id.clone(), repos: vec!["inv".into()] });
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "linked", |m| matches!(m, DaemonMsg::CardChanged { card, .. } if !card.linked.is_empty())).await else { unreachable!() };
        let l = &card.linked[0];
        assert_eq!((l.project.as_str(), l.workspace.branch.as_str()), ("inv", branch));
        assert!(Path::new(&l.workspace.worktree).exists());
        assert_eq!(l.workspace.port.unwrap(), ws.port.unwrap() + 1, "same block, inv's slot");
        commit(Path::new(&l.workspace.worktree), "login.txt", "inv side\n", "login in inv");

        // Not merged anywhere yet: cleanup is refused.
        c.link.send(ClientMsg::CleanUpCard { project: p.clone(), card: id.clone(), confirm: false });
        let DaemonMsg::CleanupPlan { blocked, .. } = next(&mut c, "plan", |m| matches!(m, DaemonMsg::CleanupPlan { .. })).await else { unreachable!() };
        assert!(blocked.iter().any(|b| b.contains("isn't in any destination")), "{blocked:?}");

        // Merging into dev merges both repos.
        c.link.send(ClientMsg::MoveCard { project: p.clone(), card: id.clone(), board: "dest:dev".into(), index: None });
        next(&mut c, "linked merge", |m| {
            matches!(m, DaemonMsg::CardChanged { card, .. }
                if card.placement("dev").is_some_and(|p| p.state.is_in())
                && card.linked[0].placements.iter().any(|p| p.branch == "dev" && matches!(p.state, PlacementState::Merged { .. })))
        })
        .await;
        assert_eq!(git(&app, &["show", "dev:login.txt"]), "app side");
        assert_eq!(git(&inv, &["show", "dev:login.txt"]), "inv side");

        // Clean up: plan, then do it.
        c.link.send(ClientMsg::CleanUpCard { project: p.clone(), card: id.clone(), confirm: false });
        let DaemonMsg::CleanupPlan { steps, blocked, .. } = next(&mut c, "plan 2", |m| matches!(m, DaemonMsg::CleanupPlan { .. })).await else { unreachable!() };
        assert!(blocked.is_empty(), "{blocked:?}");
        assert_eq!(steps.iter().filter(|s| s.contains("delete the local branch")).count(), 2, "{steps:?}");
        c.link.send(ClientMsg::CleanUpCard { project: p.clone(), card: id.clone(), confirm: true });
        next(&mut c, "cleaned", |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.workspace.is_none() && card.linked.is_empty())).await;
        for dir in [&app, &inv] {
            assert!(git(dir, &["branch", "--list", branch]).is_empty(), "{} still has {branch}", dir.display());
        }
        assert!(!Path::new(&ws.worktree).exists() && !Path::new(&l.workspace.worktree).exists());
        assert!(!std::fs::read_to_string(&registry).unwrap().contains(branch), "the port block is free");
        c.link.send(ClientMsg::GetCard { project: p.clone(), card: id.clone() });
        let DaemonMsg::CardDetail { timeline, .. } = next(&mut c, "CardDetail", |m| matches!(m, DaemonMsg::CardDetail { .. })).await else { unreachable!() };
        assert!(timeline.iter().any(|e| e.kind == "linked") && timeline.iter().any(|e| e.kind == "cleaned"), "{timeline:?}");
    });
    drop(rt);
    let _ = std::fs::remove_dir_all(&root);
}

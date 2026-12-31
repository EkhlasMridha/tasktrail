//! A card with its own dev server and its mother project's merges into a branch board while
//! the window switches to another project: both servers stop, and the board event still
//! removes both worktrees.
//!
//! Needs `tasktraild` built next to `tasktrail` (`cargo build` at the workspace root).

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use tasktrail_client::conn::{self, Connected};
use tasktrail_core::groups::{Group, GroupRepo, Groups};
use tasktrail_core::model::{BoardKind, MergeMode, Stage};
use tasktrail_core::settings::{MoveAction, MoveEvent};
use tasktrail_proto::{ClientKind, ClientMsg, DaemonMsg, ProjectView, WorkChoice};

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

/// A repo whose dev "server" listens on the port it is given until stopped.
fn repo(root: &Path, name: &str, env: &str) -> PathBuf {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q", "-b", "main"]);
    git(&dir, &["config", "user.email", "t@example.com"]);
    git(&dir, &["config", "user.name", "t"]);
    std::fs::write(dir.join(".gitignore"), ".env*\n").unwrap();
    std::fs::write(
        dir.join("serve.ps1"),
        "param([int]$Port)\n$l = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, $Port)\n$l.Start()\nwhile ($true) { Start-Sleep -Seconds 1 }\n",
    )
    .unwrap();
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-q", "-m", "first"]);
    git(&dir, &["branch", "dev"]);
    std::fs::write(dir.join(".env.local.dev"), env).unwrap();
    dir
}

/// A branch whose block's first two ports are free.
fn free_block_branch() -> (String, u32) {
    let free = |p: u32| std::net::TcpListener::bind(("127.0.0.1", p as u16)).is_ok();
    for i in 0.. {
        let branch = format!("feature/dev@mclean-{}-{i}", std::process::id());
        let start = 20000 + tasktrail_setup::ports::cksum(branch.as_bytes()) % 1000 * 10;
        if free(start) && free(start + 1) {
            return (branch, start);
        }
    }
    unreachable!()
}

async fn wait_port(port: u32, up: bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while tasktrail_setup::dev::is_listening(port) != up {
        assert!(Instant::now() < deadline, "port {port} never became {}", if up { "busy" } else { "free" });
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

fn is_dev(b: &tasktrail_core::model::Board) -> bool {
    matches!(&b.kind, BoardKind::Destination { branch, .. } if branch == "dev")
}

#[test]
fn a_merge_cleans_up_while_another_project_is_open() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-mclean-{tag}"));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let app = repo(&root, "app", "PORT=3000\nINV_URL=http://localhost:4000\n");
    let inv = repo(&root, "inv", "PORT=4000\nAPP_URL=http://localhost:3000\n");
    let fake = root.join("fake-claude.cmd");
    std::fs::write(&fake, "@echo off\r\n").unwrap();
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-mclean-{tag}.sock"));
    std::env::set_var("TASKTRAIL_DATA", root.join("data"));
    std::env::set_var("TASKTRAIL_PORT_REGISTRY", root.join("port-blocks.txt"));
    std::env::set_var("TASKTRAIL_VIVASYNC_CONFIG", root.join("vivasync.json"));
    std::env::set_var("TASKTRAIL_CLAUDE", &fake);
    std::env::set_var("TASKTRAIL_NO_TOAST", "1");
    std::env::set_var("TASKTRAIL_NO_OPEN", "1");
    std::env::set_var("TASKTRAIL_IDLE_EXIT", "30");

    let _daemon = Daemon { child: Command::new(exe("tasktraild")).spawn().unwrap() };
    std::thread::sleep(Duration::from_millis(300));
    let out = Command::new(exe("tasktrail")).current_dir(&inv).arg("init").output().unwrap();
    assert!(out.status.success(), "tasktrail init: {}", String::from_utf8_lossy(&out.stderr));

    let (branch, start) = free_block_branch();
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let mut c = connect().await;
        // app is the mother (slot 0), inv its child (slot 1); each links to the other.
        let serve = "powershell -NoProfile -ExecutionPolicy Bypass -File serve.ps1 -Port";
        let mut g = Group { parent: "app".into(), ..Default::default() };
        for (name, dir, slot, to, key) in [("app", &app, 0, "inv", "INV_URL"), ("inv", &inv, 1, "app", "APP_URL")] {
            let mut r = GroupRepo { slot: Some(slot), remote: name.into(), paths: vec![dir.display().to_string()], dev: Some(serve.into()), ..Default::default() };
            r.links.insert(to.into(), vec![key.into()]);
            g.repos.insert(name.into(), r);
        }
        let mut groups = Groups::default();
        groups.insert("fin".into(), g);
        // The project switched to.
        c.link.send(ClientMsg::InitProject { path: app.display().to_string() });
        next(&mut c, "ProjectInitialized", |m| matches!(m, DaemonMsg::ProjectInitialized { .. })).await;
        c.link.send(ClientMsg::SetGroups { groups });
        next(&mut c, "Config", |m| matches!(m, DaemonMsg::Config { groups, .. } if !groups.is_empty())).await;

        // A task in the child, on a branch the mother doesn't have yet.
        c.link.send(ClientMsg::OpenProject { path: inv.display().to_string() });
        let DaemonMsg::ProjectOpened { project } = next(&mut c, "ProjectOpened", |m| matches!(m, DaemonMsg::ProjectOpened { .. })).await else { unreachable!() };
        let ProjectView { meta, .. } = project;
        let p = meta.id;
        c.link.send(ClientMsg::CreateCard { project: p.clone(), title: "Stock".into(), story: String::new(), request: None, id: None });
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "CardChanged", |m| matches!(m, DaemonMsg::CardChanged { .. })).await else { unreachable!() };
        let id = card.id;
        let choice = WorkChoice::New { source: "dev".into(), branch: branch.clone(), prefix: "feature".into() };
        c.link.send(ClientMsg::StartWork { project: p.clone(), card: id.clone(), choice });
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "workspace", |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.workspace.is_some())).await else { unreachable!() };
        next(&mut c, "WorkDone", |m| matches!(m, DaemonMsg::WorkDone { .. })).await;
        let ws = card.workspace.unwrap();
        assert_eq!(ws.port, Some(start + 1), "inv's slot in the branch's block");

        // One run: the mother's dev server first, then the child's.
        c.link.send(ClientMsg::RunDev { project: p.clone(), card: id.clone() });
        wait_port(start, true).await;
        wait_port(start + 1, true).await;
        // The mother's worktree is on the card.
        c.link.send(ClientMsg::OpenProject { path: inv.display().to_string() });
        let DaemonMsg::ProjectOpened { project } = next(&mut c, "ProjectOpened again", |m| matches!(m, DaemonMsg::ProjectOpened { .. })).await else { unreachable!() };
        let card = project.cards.iter().find(|c| c.id == id).unwrap();
        let mother = card.linked.iter().find(|l| l.project == "app").expect("the mother's worktree is on the card").clone();

        // Its work is one commit; the board removes the worktree when a card arrives.
        std::fs::write(Path::new(&ws.worktree).join("stock.txt"), "stock\n").unwrap();
        git(Path::new(&ws.worktree), &["add", "."]);
        git(Path::new(&ws.worktree), &["commit", "-q", "-m", "stock"]);
        c.link.send(ClientMsg::AddBoard { project: p.clone(), branch: "dev".into(), stage: Stage::Dev });
        let DaemonMsg::BoardsChanged { boards, .. } = next(&mut c, "the dev board", |m| matches!(m, DaemonMsg::BoardsChanged { boards, .. } if boards.iter().any(is_dev))).await else { unreachable!() };
        let board = boards.iter().find(|b| is_dev(b)).unwrap().id.clone();
        let mut settings = project.meta.settings.clone();
        settings.move_events = vec![MoveEvent { to: board.clone(), action: MoveAction::RemoveWorktree, ..Default::default() }];
        c.link.send(ClientMsg::SetProjectSettings { project: p.clone(), settings: Box::new(settings) });
        next(&mut c, "ProjectChanged", |m| matches!(m, DaemonMsg::ProjectChanged { project } if project.settings.move_events.len() == 1)).await;

        // The merge starts, and the window goes to the other project at once.
        c.link.send(ClientMsg::MergeCard { project: p.clone(), card: id.clone(), board: board.clone(), mode: MergeMode::Whole, with: vec![] });
        c.link.send(ClientMsg::CloseProject { project: p.clone() });
        c.link.send(ClientMsg::OpenProject { path: app.display().to_string() });
        let DaemonMsg::ProjectOpened { project: other } = next(&mut c, "the other project", |m| matches!(m, DaemonMsg::ProjectOpened { project } if project.meta.id != p)).await else { unreachable!() };

        let deadline = Instant::now() + Duration::from_secs(45);
        while Path::new(&ws.worktree).exists() || Path::new(&mother.workspace.worktree).exists() {
            assert!(Instant::now() < deadline, "left behind: own {}, mother's {}", Path::new(&ws.worktree).exists(), Path::new(&mother.workspace.worktree).exists());
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        wait_port(start, false).await;
        wait_port(start + 1, false).await;

        // Back on the project: the card is on the board, merged.
        c.link.send(ClientMsg::CloseProject { project: other.meta.id });
        c.link.send(ClientMsg::OpenProject { path: inv.display().to_string() });
        let DaemonMsg::ProjectOpened { project } = next(&mut c, "back again", |m| matches!(m, DaemonMsg::ProjectOpened { project } if project.meta.id == p)).await else { unreachable!() };
        let card = project.cards.iter().find(|c| c.id == id).unwrap();
        assert_eq!(card.home_board, board);
        assert!(card.placements.iter().any(|pl| pl.branch == "dev" && pl.state.is_in()), "{:?}", card.placements);

        for w in [&ws.worktree, &mother.workspace.worktree] {
            let _ = Command::new("git").args(["-C", w, "worktree", "remove", "--force", w]).output();
        }
    });
    let _ = std::fs::remove_dir_all(&root);
}

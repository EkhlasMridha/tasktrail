//! Running a child project's dev server starts the group's mother first, end to end
//! against a real daemon: the mother gets a worktree of the same branch, both run on
//! their own slot of the branch's port block, each one's env file points at the other's
//! port, and stopping the card's dev server stops both.
//!
//! Needs `tasktraild` built next to `tasktrail` (`cargo build` at the workspace root).

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use tasktrail_client::conn::{self, Connected};
use tasktrail_core::groups::{Group, GroupRepo, Groups};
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
        let branch = format!("feature/dev@mother-{}-{i}", std::process::id());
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

#[test]
fn a_childs_dev_server_starts_its_mother_first() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-mother-{tag}"));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let app = repo(&root, "app", "PORT=3000\nINV_URL=http://localhost:4000\n");
    let inv = repo(&root, "inv", "PORT=4000\nAPP_URL=http://localhost:3000\n");
    let fake = root.join("fake-claude.cmd");
    std::fs::write(&fake, "@echo off\r\n").unwrap();
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-mother-{tag}.sock"));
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
        let mother_title = format!("dev · {id} · app on {start}");
        let own_title = format!("dev · {id}");
        let DaemonMsg::SessionChanged { info } = next(&mut c, "a dev session", |m| matches!(m, DaemonMsg::SessionChanged { info } if info.title.starts_with("dev · "))).await else { unreachable!() };
        assert_eq!(info.title, mother_title, "the mother starts first");
        next(&mut c, "the child's dev session", |m| matches!(m, DaemonMsg::SessionChanged { info } if info.title == own_title)).await;
        let DaemonMsg::Notice { text } = next(&mut c, "starting notice", |m| matches!(m, DaemonMsg::Notice { text } if text.starts_with("Starting ") && text.contains("'s dev server ("))).await else { unreachable!() };
        assert!(text.contains(&format!("app (the mother project) started first on {start}")), "{text}");
        wait_port(start, true).await;
        wait_port(start + 1, true).await;

        // The mother's worktree is on the card, and each env file points at the other.
        c.link.send(ClientMsg::OpenProject { path: inv.display().to_string() });
        let DaemonMsg::ProjectOpened { project } = next(&mut c, "ProjectOpened again", |m| matches!(m, DaemonMsg::ProjectOpened { .. })).await else { unreachable!() };
        let card = project.cards.iter().find(|c| c.id == id).unwrap();
        let mother = card.linked.iter().find(|l| l.project == "app").expect("the mother's worktree is on the card");
        assert_eq!(mother.workspace.branch, branch);
        assert_eq!(mother.workspace.port, Some(start));
        let inv_env = std::fs::read_to_string(Path::new(&ws.worktree).join(".env.local.dev")).unwrap();
        let app_env = std::fs::read_to_string(Path::new(&mother.workspace.worktree).join(".env.local.dev")).unwrap();
        assert_eq!(inv_env, format!("PORT={}\nAPP_URL=http://localhost:{start}\n", start + 1));
        assert_eq!(app_env, format!("PORT={start}\nINV_URL=http://localhost:{}\n", start + 1));

        // Stop: both go.
        c.link.send(ClientMsg::StopDev { project: p.clone(), card: id.clone() });
        let DaemonMsg::Notice { text } = next(&mut c, "stopped", |m| matches!(m, DaemonMsg::Notice { text } if text.contains("stopped"))).await else { unreachable!() };
        assert!(text.contains("mother"), "{text}");
        wait_port(start, false).await;
        wait_port(start + 1, false).await;

        for w in [&ws.worktree, &mother.workspace.worktree] {
            let _ = Command::new("git").args(["-C", w, "worktree", "remove", "--force", w]).output();
        }
    });
    let _ = std::fs::remove_dir_all(&root);
}

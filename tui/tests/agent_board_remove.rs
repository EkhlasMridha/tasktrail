//! Removing an agent's board from the board removes the agent too (its rules), so cards
//! go straight from Review to Ready to merge again.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use tasktrail_client::conn::{self, Connected};
use tasktrail_core::rules::{self, CustomAgent, RulesFile};
use tasktrail_proto::{ClientKind, ClientMsg, DaemonMsg};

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

#[test]
fn removing_an_agents_board_removes_the_agent() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-agent-board-{tag}"));
    let _ = std::fs::remove_dir_all(&root);
    let repo = root.join("app");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "t@example.com"]);
    git(&repo, &["config", "user.name", "t"]);
    std::fs::write(repo.join("README.md"), "app\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "first"]);

    let data = root.join("data");
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-agent-board-{tag}.sock"));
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

    let _daemon = Daemon { child: Command::new(exe("tasktraild")).spawn().unwrap() };
    std::thread::sleep(Duration::from_millis(300));
    let out = Command::new(exe("tasktrail")).current_dir(&repo).arg("init").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let mut c = connect().await;
        c.link.send(ClientMsg::OpenProject { path: repo.display().to_string() });
        let DaemonMsg::ProjectOpened { project: view } = next(&mut c, "ProjectOpened", |m| matches!(m, DaemonMsg::ProjectOpened { .. })).await else { unreachable!() };
        let p = view.meta.id.clone();
        let has = |boards: &[tasktrail_core::model::Board], id: &str| boards.iter().any(|b| b.id == id);

        // An agent of this project's: its board goes, and the agent leaves the rules.
        let mut own = RulesFile::default();
        own.agents.push(CustomAgent::new("test", "review"));
        c.link.send(ClientMsg::SetRules { project: Some(p.clone()), rules: Box::new(own) });
        next(&mut c, "the agent's board", move |m| matches!(m, DaemonMsg::BoardsChanged { boards, .. } if has(boards, "agent:test"))).await;
        c.link.send(ClientMsg::RemoveBoard { project: p.clone(), board: "agent:test".into() });
        next(&mut c, "the board gone", move |m| matches!(m, DaemonMsg::BoardsChanged { boards, .. } if !boards.iter().any(|b| b.name == "test"))).await;
        let file = rules::read(&rules::project_path(&data, &p)).unwrap().unwrap();
        assert!(file.agents.is_empty(), "{:?}", file.agents);

        // An agent all projects have: turned off for this project only.
        let mut global = RulesFile::default();
        global.agents.push(CustomAgent::new("Security", "review"));
        c.link.send(ClientMsg::SetRules { project: None, rules: Box::new(global) });
        next(&mut c, "the global agent's board", move |m| matches!(m, DaemonMsg::BoardsChanged { boards, .. } if has(boards, "agent:security"))).await;
        c.link.send(ClientMsg::RemoveBoard { project: p.clone(), board: "agent:security".into() });
        next(&mut c, "that board gone", move |m| matches!(m, DaemonMsg::BoardsChanged { boards, .. } if !boards.iter().any(|b| b.name == "Security"))).await;
        let file = rules::read(&rules::project_path(&data, &p)).unwrap().unwrap();
        assert!(file.agents.iter().any(|a| a.name == "Security" && a.off), "{:?}", file.agents);
        assert_eq!(rules::read_global(&data).unwrap().agents.len(), 1, "the global file keeps it");

        // The rules file opens for editing by hand (made first when it isn't there).
        let path = rules::project_path(&data, &p);
        std::fs::remove_file(&path).unwrap();
        c.link.send(ClientMsg::OpenRulesFile { project: Some(p.clone()) });
        next(&mut c, "opened", |m| matches!(m, DaemonMsg::Notice { text } if text.contains("rules.toml opened"))).await;
        assert!(std::fs::read_to_string(&path).unwrap().contains("TaskTrail agent rules"), "with the text that explains it");

        // Changed by hand while a window shows it: a save from the window doesn't undo that.
        c.link.send(ClientMsg::GetRules { project: Some(p.clone()) });
        let DaemonMsg::Rules(view) = next(&mut c, "the rules", |m| matches!(m, DaemonMsg::Rules(_))).await else { unreachable!() };
        let by_hand = format!("{}\n[worker]\njob = \"By hand.\"\n", "# mine");
        std::fs::write(&path, &by_hand).unwrap();
        let mut stale = view.project_rules.clone();
        stale.worker.job = "From the window.".into();
        c.link.send(ClientMsg::SetRules { project: Some(p.clone()), rules: Box::new(stale) });
        let DaemonMsg::Rules(view) = next(&mut c, "the file as it is", |m| matches!(m, DaemonMsg::Rules(_))).await else { unreachable!() };
        assert_eq!(view.project_rules.worker.job, "By hand.");
        next(&mut c, "why", |m| matches!(m, DaemonMsg::Notice { text } if text.contains("changed outside TaskTrail"))).await;
        assert_eq!(std::fs::read_to_string(&path).unwrap(), by_hand);
        // Made again on what is shown now, it is saved.
        let mut again = view.project_rules.clone();
        for job in ["By hand, and more.", "Twice."] {
            again.worker.job = job.into();
            c.link.send(ClientMsg::SetRules { project: Some(p.clone()), rules: Box::new(again.clone()) });
            next(&mut c, "saved", move |m| matches!(m, DaemonMsg::Rules(v) if v.project_rules.worker.job == job)).await;
            assert_eq!(rules::read(&path).unwrap().unwrap().worker.job, job);
        }
    });
    let _ = std::fs::remove_dir_all(&root);
}

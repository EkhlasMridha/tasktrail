//! The VivaOS card follows the task, end to end against a real daemon: going to Work in
//! Progress sets it to the project's "In progress", and once the merge into the task's
//! source branch is pushed it gets that branch's "ready for test" status, whatever its
//! status was before.
//!
//! Its worklog too (PLAN.md, 42): moved to Ready to merge by hand, with no review and no
//! Commit & log action, the task's time is logged; a VivaOS out of reach is tried again; and
//! coming there a second time edits that entry.
//!
//! `origin` is a bare repo next to the project; Claude is a fake that keeps the prompts
//! it gets and answers as the VivaOS tools would.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use tasktrail_client::conn::{self, Connected};
use tasktrail_proto::{Adapter, ClientKind, ClientMsg, DaemonMsg, PlacementState, ProjectView, WorkChoice};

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
fn the_vivaos_status_follows_the_task() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-vivastatus-{tag}"));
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
    git(&repo, &["push", "-q", "origin", "main", "dev"]);

    // The card is "Done" in VivaOS, later than both moves: they happen all the same.
    let config = root.join("vivasync.json");
    let repo_path = repo.display().to_string().replace('\\', "/");
    std::fs::write(
        &config,
        format!(
            r#"{{"version":1,"repos":{{"app":"{repo_path}"}},"projects":["Financfy"],
               "mainBranches":{{"app":{{"dev":{{"project":"Financfy","task":"Test ready-Dev","issue":"Deployed on dev"}}}}}},
               "workflowOrder":{{"Financfy":{{"task":["To Do","In progress","Test ready-Dev","Done"],"issue":["Open","Closed"]}}}}}}"#
        ),
    )
    .unwrap();
    let claude = root.join("fake-claude.cmd");
    std::fs::write(
        &claude,
        "@echo off\r\n\
         echo %* | findstr /c:\"--output-format\" >nul || exit /b 0\r\n\
         more >>\"%~dp0prompts.txt\"\r\n\
         echo %* | findstr /c:\"spent_on\" >nul && (type \"%~dp0worklog.json\"& exit /b 0)\r\n\
         echo %* | findstr /c:\"vivaos_log_work\" /c:\"vivaos_update_worklog\" >nul && (echo {\"is_error\":false,\"result\":\"\",\"structured_output\":{\"logged\":true}}& exit /b 0)\r\n\
         echo %* | findstr /c:\"vivaos_update_item\" >nul && (echo {\"is_error\":false,\"result\":\"\",\"structured_output\":{\"moved\":true,\"status\":\"set\"}}& exit /b 0)\r\n\
         echo {\"is_error\":false,\"result\":\"\",\"structured_output\":{\"code\":\"ST-0050\",\"title\":\"GRN filter\",\"story\":\"Filter GRNs\",\"kind\":\"task\",\"project\":\"Financfy\",\"status\":\"Done\"}}\r\n",
    )
    .unwrap();
    let prompts = || std::fs::read_to_string(root.join("prompts.txt")).unwrap_or_default();

    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-vivastatus-{tag}.sock"));
    std::env::set_var("TASKTRAIL_DATA", root.join("data"));
    std::env::set_var("TASKTRAIL_PORT_REGISTRY", root.join("port-blocks.txt"));
    std::env::set_var("TASKTRAIL_VIVASYNC_CONFIG", &config);
    std::env::set_var("TASKTRAIL_CLAUDE", &claude);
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

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let mut c = connect().await;
        c.link.send(ClientMsg::OpenProject { path: repo.display().to_string() });
        let DaemonMsg::ProjectOpened { project } = next(&mut c, "ProjectOpened", |m| matches!(m, DaemonMsg::ProjectOpened { .. })).await else { unreachable!() };
        let ProjectView { meta, .. } = project;
        let p = meta.id.clone();
        let mut settings = meta.settings.clone();
        settings.adapter = Adapter::Vivaos;
        c.link.send(ClientMsg::SetProjectSettings { project: p.clone(), settings: Box::new(settings) });
        next(&mut c, "on the adapter", |m| matches!(m, DaemonMsg::ProjectChanged { project } if project.settings.adapter == Adapter::Vivaos)).await;

        c.link.send(ClientMsg::FetchCard { project: p.clone(), item: tasktrail_proto::TrackerRef::code("ST-0050") });
        next(&mut c, "fetched", |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.id == "ST-0050")).await;
        assert!(!prompts().contains("vivaos_update_item"), "fetching changes no status");

        // To Work in Progress: "In progress".
        let choice = WorkChoice::New { source: "dev".into(), branch: "feature/st-0050".into(), prefix: "feature".into() };
        c.link.send(ClientMsg::StartWork { project: p.clone(), card: "ST-0050".into(), choice });
        next(&mut c, "In progress", |m| matches!(m, DaemonMsg::Notice { text } if text.contains("ST-0050 is now"))).await;
        assert!(prompts().contains("ST-0050 (project \"Financfy\") to \"In progress\""), "{}", prompts());
        assert!(prompts().contains("whatever its current status"), "{}", prompts());

        // To Ready to merge by hand, nobody reviewed it: its time is logged (a moment, and
        // the 10 minutes' buffer, rounded up).
        let worklog = |entries: &str| std::fs::write(root.join("worklog.json"), format!("{{\"is_error\":false,\"result\":\"\",\"structured_output\":{{\"me\":\"Dana\",\"entries\":[{entries}]}}}}\r\n")).unwrap();
        worklog("");
        c.link.send(ClientMsg::MoveCard { project: p.clone(), card: "ST-0050".into(), board: "ready".into(), index: None });
        next(&mut c, "logged", |m| matches!(m, DaemonMsg::Notice { text } if text == "ST-0050: 15m logged in VivaOS")).await;
        assert!(prompts().contains("Log 15 minutes of work for today on the VivaOS card ST-0050 in the project \"Financfy\""), "{}", prompts());
        // Back, and there again: the user's entry is edited, no second one is made.
        worklog("{\"id\":\"77\",\"author\":\"Dana\",\"minutes\":5,\"spent_on\":\"2999-01-01\"}");
        c.link.send(ClientMsg::MoveCard { project: p.clone(), card: "ST-0050".into(), board: "review".into(), index: None });
        next(&mut c, "back on Review", |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.home_board == "review")).await;
        c.link.send(ClientMsg::MoveCard { project: p.clone(), card: "ST-0050".into(), board: "ready".into(), index: None });
        next(&mut c, "edited", |m| matches!(m, DaemonMsg::Notice { text } if text == "ST-0050: VivaOS worklog updated: 5m → 15m")).await;
        assert!(prompts().contains("Set the time of worklog entry 77 on the VivaOS card ST-0050"), "{}", prompts());
        assert_eq!(prompts().matches("Log 15 minutes").count(), 1, "{}", prompts());

        // Merged into dev, its source branch: nothing yet, it is not pushed.
        let tree = root.join("app.feature-st-0050");
        commit(&tree, "b.txt", "task\n", "#ST-0050: task work");
        c.link.send(ClientMsg::MoveCard { project: p.clone(), card: "ST-0050".into(), board: "dest:dev".into(), index: None });
        next(&mut c, "merged into dev", |m| {
            matches!(m, DaemonMsg::CardChanged { card, .. } if card.placement("dev").is_some_and(|p| matches!(p.state, PlacementState::Merged { .. })))
        })
        .await;
        assert!(!prompts().contains("Test ready-Dev"), "a local merge moves nothing: {}", prompts());

        // Pushed: dev's "ready for test".
        git(&repo, &["push", "-q", "origin", "dev"]);
        c.link.send(ClientMsg::Refresh { project: p.clone() });
        next(&mut c, "ready for test", |m| matches!(m, DaemonMsg::Notice { text } if text.contains("ST-0050 is now"))).await;
        assert!(prompts().contains("to \"Test ready-Dev\""), "{}", prompts());

        c.link.send(ClientMsg::GetCard { project: p.clone(), card: "ST-0050".into() });
        let DaemonMsg::CardDetail { timeline, .. } = next(&mut c, "CardDetail", |m| matches!(m, DaemonMsg::CardDetail { .. })).await else { unreachable!() };
        let moves: Vec<_> = timeline.iter().filter(|e| e.kind == "tracker" && e.detail.starts_with("VivaOS status")).map(|e| e.detail.as_str()).collect();
        assert_eq!(moves.len(), 2, "{timeline:?}");
        assert!(moves[0].contains("Work in Progress") && moves[1].contains("merge into dev is pushed"), "{moves:?}");
    });
    drop(rt);
    let _ = std::fs::remove_dir_all(&root);
}

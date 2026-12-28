//! Build step 9, end to end against a real daemon with a fake vivasync and a fake Claude:
//! `NV-` ids, a card fetched from VivaOS, status rules saved (and refused) in vivasync's
//! config, the repo added to it, a local task made a VivaOS task, the worktree's card set,
//! and "Commit & log" starting a session with the skill.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use tasktrail_client::conn::{self, Connected};
use tasktrail_proto::{Adapter, ClientKind, ClientMsg, DaemonMsg, ProjectView, StatusRule, WorkChoice};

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

#[test]
fn vivaos_adapter() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-step9-{tag}"));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let repo = root.join("app");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "t@example.com"]);
    git(&repo, &["config", "user.name", "t"]);
    git(&repo, &["config", "core.autocrlf", "false"]);
    commit(&repo, "a.txt", "one\n", "first");

    let config = root.join("vivasync.json");
    std::fs::write(&config, r#"{"version":1,"projects":["Financfy"],"workflowOrder":{"Financfy":{"task":["To Do","Test ready-Dev","Done"],"issue":["Open","Closed"]}}}"#).unwrap();
    let viva = root.join("fake-vivasync.cmd");
    std::fs::write(
        &viva,
        "@echo off\r\n\
         echo %*>>\"%~dp0viva-calls.txt\"\r\n\
         if \"%1\"==\"task\" (echo Logged NV-0A1B2C for 2026-12-12: %~2& exit /b 0)\r\n\
         if \"%1\"==\"config\" goto config\r\n\
         echo ok\r\n\
         exit /b 0\r\n\
         :config\r\n\
         findstr /c:\"Nope\" \"%TASKTRAIL_VIVASYNC_CONFIG%\" >nul\r\n\
         if errorlevel 1 (echo valid& exit /b 0)\r\n\
         echo mainBranches: unknown status Nope 1>&2\r\n\
         exit /b 1\r\n",
    )
    .unwrap();
    let claude = root.join("fake-claude.cmd");
    std::fs::write(
        &claude,
        "@echo off\r\n\
         echo %*>>\"%~dp0claude-calls.txt\"\r\n\
         echo %* | findstr /c:\"--output-format\" >nul || exit /b 0\r\n\
         more >nul\r\n\
         echo %* | findstr /c:\"create_story\" >nul && (echo {\"is_error\":false,\"result\":\"\",\"structured_output\":{\"code\":\"ST-0099\"}}& exit /b 0)\r\n\
         echo {\"is_error\":false,\"result\":\"\",\"structured_output\":{\"code\":\"ST-0050\",\"title\":\"GRN filter\",\"story\":\"Filter GRNs by date\",\"kind\":\"issue\",\"project\":\"Financfy\",\"status\":\"Open\"}}\r\n",
    )
    .unwrap();

    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-step9-{tag}.sock"));
    std::env::set_var("TASKTRAIL_DATA", root.join("data"));
    std::env::set_var("TASKTRAIL_PORT_REGISTRY", root.join("port-blocks.txt"));
    std::env::set_var("TASKTRAIL_VIVASYNC_CONFIG", &config);
    std::env::set_var("TASKTRAIL_VIVASYNC", &viva);
    std::env::set_var("TASKTRAIL_CLAUDE", &claude);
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
    let calls = |file: &str| std::fs::read_to_string(root.join(file)).unwrap_or_default();

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let mut c = connect().await;
        // The vivasync integration on, the project on the VivaOS adapter.
        c.link.send(ClientMsg::GetConfig);
        let DaemonMsg::Config { settings, .. } = next(&mut c, "Config", |m| matches!(m, DaemonMsg::Config { .. })).await else { unreachable!() };
        let mut settings = settings;
        settings.integrations.vivasync = true;
        c.link.send(ClientMsg::SetGlobalSettings { settings: Box::new(settings) });
        next(&mut c, "Config saved", |m| matches!(m, DaemonMsg::Config { settings, .. } if settings.integrations.vivasync)).await;
        c.link.send(ClientMsg::OpenProject { path: repo.display().to_string() });
        let DaemonMsg::ProjectOpened { project } = next(&mut c, "ProjectOpened", |m| matches!(m, DaemonMsg::ProjectOpened { .. })).await else { unreachable!() };
        let ProjectView { meta, .. } = project;
        let p = meta.id.clone();
        let mut settings = meta.settings.clone();
        settings.adapter = Adapter::Vivaos;
        settings.commit.log_action = Some("/commit-log".into());
        c.link.send(ClientMsg::SetProjectSettings { project: p.clone(), settings: Box::new(settings) });
        next(&mut c, "repo mirrored", |m| matches!(m, DaemonMsg::Notice { text } if text.contains("vivasync now tracks this repo"))).await;
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
        assert_eq!(v["repos"]["app"].as_str().unwrap(), repo.display().to_string().replace('\\', "/"));
        assert_eq!(v["version"], 1, "keys TaskTrail doesn't know stay");

        // A local task gets its id from vivasync's work log.
        c.link.send(ClientMsg::CreateCard { project: p.clone(), title: "Login form".into(), story: "a form".into(), request: None, id: None });
        next(&mut c, "NV card", |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.id == "NV-0A1B2C")).await;
        assert!(calls("viva-calls.txt").contains("task \"Login form\""), "{}", calls("viva-calls.txt"));

        // A card fetched from VivaOS.
        c.link.send(ClientMsg::FetchCard { project: p.clone(), item: tasktrail_proto::TrackerRef::code("st-0050") });
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "fetched", |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.id == "ST-0050")).await else { unreachable!() };
        let t = card.tracker.as_ref().unwrap();
        assert_eq!((t.code.as_str(), t.project.as_str(), t.kind.label()), ("ST-0050", "Financfy", "issue"));
        assert_eq!(card.title, "GRN filter");
        assert!(calls("viva-calls.txt").contains("classify ST-0050 Financfy"), "{}", calls("viva-calls.txt"));
        assert!(calls("claude-calls.txt").contains("mcp__vivaos__vivaos_get_item"));
        c.link.send(ClientMsg::FetchCard { project: p.clone(), item: tasktrail_proto::TrackerRef::code("ST-0050") });
        // Said for that code, so its loading tile can go.
        next(&mut c, "already there", |m| matches!(m, DaemonMsg::FetchFailed { code, message, .. } if code == "ST-0050" && message.contains("already on the board"))).await;

        // Status rules: saved, then a bad one refused with the old file kept.
        c.link.send(ClientMsg::GetStatusRules { project: p.clone() });
        let DaemonMsg::StatusRules { rules, .. } = next(&mut c, "rules", |m| matches!(m, DaemonMsg::StatusRules { .. })).await else { unreachable!() };
        assert_eq!(rules.repo_key.as_deref(), Some("app"));
        assert_eq!(rules.workflow["Financfy"].task.len(), 3);
        let rule = StatusRule { project: "Financfy".into(), task: Some("Test ready-Dev".into()), issue: Some("Closed".into()), ..Default::default() };
        c.link.send(ClientMsg::SaveStatusRule { project: p.clone(), branch: "dev".into(), rule: Some(rule) });
        next(&mut c, "rule saved", |m| matches!(m, DaemonMsg::StatusRules { rules, .. } if rules.rules.get("dev").is_some_and(|r| r.task.as_deref() == Some("Test ready-Dev")))).await;
        let before = std::fs::read_to_string(&config).unwrap();
        assert!(calls("viva-calls.txt").contains("install"));
        let bad = StatusRule { project: "Financfy".into(), task: Some("Nope".into()), ..Default::default() };
        c.link.send(ClientMsg::SaveStatusRule { project: p.clone(), branch: "dev".into(), rule: Some(bad) });
        next(&mut c, "error: refused", |m| matches!(m, DaemonMsg::Error { message } if message.contains("unknown status Nope"))).await;
        assert_eq!(std::fs::read_to_string(&config).unwrap(), before);

        // The local task gets a workspace (its worktree's card is set), then becomes VivaOS ST-0099.
        let choice = WorkChoice::New { source: "main".into(), branch: "feature/login".into(), prefix: "feature".into() };
        c.link.send(ClientMsg::StartWork { project: p.clone(), card: "NV-0A1B2C".into(), choice });
        next(&mut c, "WorkDone", |m| matches!(m, DaemonMsg::WorkDone { .. })).await;
        assert!(calls("viva-calls.txt").contains("active --here NV-0A1B2C"), "{}", calls("viva-calls.txt"));

        // As a part of ST-0050 it commits and logs there, and nothing is left to ask.
        c.link.send(ClientMsg::LinkCard { project: p.clone(), card: "NV-0A1B2C".into(), parent: Some("ST-0050".into()), needs: None });
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "linked", |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.id == "NV-0A1B2C" && card.parent.is_some())).await else { unreachable!() };
        let until = |file: &'static str, text: &'static str| {
            let root = root.clone();
            async move {
                let deadline = Instant::now() + Duration::from_secs(10);
                loop {
                    let calls = std::fs::read_to_string(root.join(file)).unwrap_or_default();
                    if calls.contains(text) {
                        return calls;
                    }
                    assert!(Instant::now() < deadline, "no {text}: {calls}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        };
        until("viva-calls.txt", "active --here ST-0050").await;
        c.link.send(ClientMsg::CommitAndLog { project: p.clone(), card: "NV-0A1B2C".into(), cols: 80, rows: 24 });
        let said = until("claude-calls.txt", "/commit-log ST-0050 --no-time").await;
        assert!(said.contains("ST-0050 is in the project Financfy") && said.contains("NV-0A1B2C, a TaskTrail part of ST-0050"), "{said}");
        // Its commit has the parent's code, and is kept on the part.
        commit(Path::new(&card.workspace.unwrap().worktree), "part.txt", "part\n", "#ST-0050: feat: a part");
        c.link.send(ClientMsg::GetCard { project: p.clone(), card: "NV-0A1B2C".into() });
        next(&mut c, "the part's commit", |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.id == "NV-0A1B2C" && card.commits.iter().any(|c| c.subject == "#ST-0050: feat: a part"))).await;

        c.link.send(ClientMsg::MakeTrackerTask { project: p.clone(), card: "NV-0A1B2C".into(), tracker_project: "Financfy".into(), status: "To Do".into() });
        let DaemonMsg::CardChanged { card, .. } =
            next(&mut c, "made", |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.tracker.is_some() && card.id == "NV-0A1B2C")).await
        else {
            unreachable!()
        };
        assert_eq!(card.code(), "ST-0099");
        assert_eq!(card.tags(), ["ST-0099", "NV-0A1B2C"]);
        assert!(calls("viva-calls.txt").contains("active --here ST-0099"), "new commits use the VivaOS code");
        assert!(calls("claude-calls.txt").contains("mcp__vivaos__vivaos_create_story"));

        // Commit & log: no Worker runs, so a short session runs the skill in the worktree.
        c.link.send(ClientMsg::CommitAndLog { project: p.clone(), card: "NV-0A1B2C".into(), cols: 80, rows: 24 });
        let DaemonMsg::SessionStarted { info } = next(&mut c, "SessionStarted", |m| matches!(m, DaemonMsg::SessionStarted { .. })).await else { unreachable!() };
        assert!(info.title.contains("ST-0099 Commit & log"), "{}", info.title);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !calls("claude-calls.txt").contains("/commit-log ST-0099") {
            assert!(Instant::now() < deadline, "{}", calls("claude-calls.txt"));
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        c.link.send(ClientMsg::GetCard { project: p.clone(), card: "NV-0A1B2C".into() });
        let DaemonMsg::CardDetail { timeline, .. } = next(&mut c, "CardDetail", |m| matches!(m, DaemonMsg::CardDetail { .. })).await else { unreachable!() };
        assert!(timeline.iter().any(|e| e.kind == "tracker" && e.detail.contains("ST-0099")), "{timeline:?}");
        assert!(timeline.iter().any(|e| e.kind == "commit-log"), "{timeline:?}");
    });
    drop(rt);
    let _ = std::fs::remove_dir_all(&root);
}

//! The card's prompt (PLAN.md, section 20), end to end against a real daemon: saving it
//! with a template on a card with a story makes the card ready, an empty story makes it
//! not ready, and the Planner starts with the user's text, the story and template where they put them.
//!
//! Claude is a fake script (`TASKTRAIL_CLAUDE`) that logs its arguments and waits; a
//! prompt with line breaks reaches a `.cmd` through a file, which the test reads.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use tasktrail_client::conn::{self, Connected};
use tasktrail_proto::{AgentRole, ClientKind, ClientMsg, DaemonMsg, GlobalSettings, PromptTemplate, TemplateKind};

struct Daemon {
    child: Child,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

const PROMPT: &str = "Keep the API of {{card.title}}.\n\n{{card.story}}\n\nMobile first.\n\n{{card.template}}";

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
fn the_prompt_makes_the_card_ready_and_starts_the_planner() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-prompt-{tag}"));
    let _ = std::fs::remove_dir_all(&root);
    let repo = root.join("app");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "t@example.com"]);
    git(&repo, &["config", "user.name", "t"]);
    std::fs::write(repo.join("README.md"), "app\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "first"]);

    let log = root.join("claude-calls.txt");
    let fake = root.join("fake-claude.cmd");
    std::fs::write(&fake, "@echo off\r\necho %*>>\"%TASKTRAIL_FAKE_LOG%\"\r\nping -n 20 127.0.0.1 >nul\r\n").unwrap();
    let data = root.join("data");
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-prompt-{tag}.sock"));
    std::env::set_var("TASKTRAIL_DATA", &data);
    std::env::set_var("TASKTRAIL_PORT_REGISTRY", root.join("port-blocks.txt"));
    std::env::set_var("TASKTRAIL_VIVASYNC_CONFIG", root.join("vivasync.json"));
    std::env::set_var("TASKTRAIL_CLAUDE", &fake);
    // Claude Code's config (trust entries) stays in the test's folder, not in ~/.claude.json.
    std::env::set_var("CLAUDE_CONFIG_DIR", root.join("claude-home"));
    std::env::set_var("TASKTRAIL_FAKE_LOG", &log);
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
        let DaemonMsg::ProjectOpened { project } = next(&mut c, "ProjectOpened", |m| matches!(m, DaemonMsg::ProjectOpened { .. })).await else {
            unreachable!()
        };
        let p = project.meta.id;
        let settings = GlobalSettings {
            templates: vec![PromptTemplate { name: "Story plan".into(), text: "Plan it in small steps.".into(), kind: TemplateKind::Story }],
            ..Default::default()
        };
        c.link.send(ClientMsg::SetGlobalSettings { settings: Box::new(settings) });
        next(&mut c, "Config", |m| matches!(m, DaemonMsg::Config { settings, .. } if !settings.templates.is_empty())).await;

        c.link.send(ClientMsg::CreateCard { project: p.clone(), title: "Login".into(), story: "As a user I want to log in.".into(), request: None, id: None });
        let DaemonMsg::CardChanged { card, .. } = next(&mut c, "CardChanged", |m| matches!(m, DaemonMsg::CardChanged { .. })).await else { unreachable!() };
        let id = card.id;
        assert!(!card.prompt_ready);

        // An unknown template is refused.
        c.link.send(ClientMsg::SetCardPrompt { project: p.clone(), card: id.clone(), prompt: "{{card.story}}".into(), template: Some("Nope".into()) });
        next(&mut c, "error: unknown template", |m| matches!(m, DaemonMsg::Error { message } if message.contains("no prompt template"))).await;

        // So is a variable there is none of.
        c.link.send(ClientMsg::SetCardPrompt { project: p.clone(), card: id.clone(), prompt: "{{card.stroy}}".into(), template: None });
        next(&mut c, "error: wrong variable", |m| matches!(m, DaemonMsg::Error { message } if message.contains("did you mean {{card.story}}?"))).await;

        // Saved on a card with a story: ready.
        c.link.send(ClientMsg::SetCardPrompt { project: p.clone(), card: id.clone(), prompt: PROMPT.into(), template: Some("Story plan".into()) });
        next(&mut c, "ready", |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.prompt_ready && card.prompt.as_deref() == Some(PROMPT))).await;

        // No story, not ready; the story back, ready again.
        c.link.send(ClientMsg::UpdateCard { project: p.clone(), card: id.clone(), title: None, story: Some("  ".into()) });
        next(&mut c, "not ready", |m| matches!(m, DaemonMsg::CardChanged { card, .. } if !card.prompt_ready && card.template.is_some())).await;
        c.link.send(ClientMsg::UpdateCard { project: p.clone(), card: id.clone(), title: None, story: Some("As a user I want to log in.".into()) });
        next(&mut c, "ready again", |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.prompt_ready)).await;

        // The preview is the prompt up to TaskTrail's part.
        c.link.send(ClientMsg::PreviewPrompt { project: p.clone(), card: id.clone(), role: AgentRole::Planner, prompt: PROMPT.into(), template: Some("Story plan".into()) });
        let DaemonMsg::PromptPreview { text: preview, .. } = next(&mut c, "PromptPreview", |m| matches!(m, DaemonMsg::PromptPreview { .. })).await else { unreachable!() };

        // The Planner starts with the user's text, the story and template where they put them,
        // then its own job.
        c.link.send(ClientMsg::StartAgent { project: p.clone(), card: id.clone(), role: AgentRole::Planner, cols: 100, rows: 30 });
        let DaemonMsg::SessionStarted { info } = next(&mut c, "SessionStarted", |m| matches!(m, DaemonMsg::SessionStarted { .. })).await else { unreachable!() };
        let file = data.join("daemon").join("sessions").join(&info.id).join("prompt.md");
        let deadline = Instant::now() + Duration::from_secs(15);
        while !std::fs::read_to_string(&log).unwrap_or_default().contains("prompt.md") {
            assert!(Instant::now() < deadline, "the fake was never told about the prompt file");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let prompt = std::fs::read_to_string(&file).unwrap();
        let at = |s: &str| prompt.find(s).unwrap_or_else(|| panic!("{s:?} not in the prompt:\n{prompt}"));
        assert_eq!(preview, "Keep the API of Login.\n\n---\n\n## Story\n\nAs a user I want to log in.\n\n---\n\nMobile first.\n\n---\n\nPlan it in small steps.");
        assert!(prompt.starts_with(&preview), "{prompt}");
        assert!(at("Plan it in small steps.") < at("You are the Planner"), "{prompt}");
        assert_eq!(prompt.matches("As a user I want to log in.").count(), 1, "the story once: {prompt}");
    });
    let _ = std::fs::remove_dir_all(&root);
}

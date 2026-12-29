//! Agent links and access lists with the real programs (PLAN.md, 41): the old switch for the
//! user's own agents becomes links, which go with their agent; the hook stops what isn't
//! listed; and `tasktrail agent done` is refused while a file changed that isn't.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use tasktrail_client::conn;
use tasktrail_core::model::AgentRole;
use tasktrail_core::rules::{GuardSession, Places};
use tasktrail_proto::{ClientKind, ClientMsg, DaemonMsg};

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn exe(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_tasktrail")).with_file_name(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

fn until(what: &str, holds: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !holds() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn text(out: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

const SESSION: &str = "s-access";

/// A tool call, as the agent's CLI asks about it; what it is told.
fn hook(tool: &str, input: serde_json::Value, cwd: &Path) -> String {
    let payload = serde_json::json!({"hook_event_name": "PreToolUse", "tool_name": tool, "tool_input": input, "cwd": cwd});
    let mut child = Command::new(exe("tasktrail")).arg("hook").env("TASKTRAIL_SESSION", SESSION).env("TASKTRAIL_GUARD", "1").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(payload.to_string().as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn links_follow_the_agents_and_done_waits_for_unlisted_changes() {
    let tag = std::process::id();
    let root = std::env::temp_dir().join(format!("tasktrail-access-{tag}"));
    let _ = std::fs::remove_dir_all(&root);
    let (repo, tree, data) = (root.join("app"), root.join("app.task"), root.join("data"));
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(repo.join("src").join("a.txt"), "a\n").unwrap();
    std::fs::write(repo.join("other.txt"), "o\n").unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "t@example.com"]);
    git(&repo, &["config", "user.name", "t"]);
    git(&repo, &["config", "core.autocrlf", "false"]);
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "first"]);
    git(&repo, &["worktree", "add", "-q", "-b", "task", &tree.display().to_string()]);
    std::env::set_var("TASKTRAIL_PIPE", format!("tasktrail-access-{tag}.sock"));
    std::env::set_var("TASKTRAIL_DATA", &data);
    std::env::set_var("TASKTRAIL_PORT_REGISTRY", root.join("port-blocks.txt"));
    std::env::set_var("TASKTRAIL_VIVASYNC_CONFIG", root.join("vivasync.json"));
    std::env::set_var("TASKTRAIL_NO_TOAST", "1");
    std::env::set_var("TASKTRAIL_NO_OPEN", "1");
    std::env::set_var("TASKTRAIL_IDLE_EXIT", "60");
    std::env::set_var("CLAUDE_CONFIG_DIR", root.join("claude-home"));
    std::env::set_var("CODEX_HOME", root.join("codex-home"));

    // As an older version left them.
    std::fs::write(data.join("config.json"), r#"{"settings":{"ask":{"worker_reviewer":true,"own_agents":true}}}"#).unwrap();
    let rules = "[worker.access]\nmode = \"listed\"\ncommands = [\"node *\"]\n\n[[worker.access.allow]]\npath = \"src\"\ncan = [\"read\", \"change\"]\n\n[[agent]]\nname = \"Security\"\n";
    std::fs::write(data.join("rules.toml"), rules).unwrap();

    let _daemon = Daemon(Command::new(exe("tasktraild")).spawn().unwrap());
    let config = || std::fs::read_to_string(data.join("config.json")).unwrap_or_default();
    until("the switch becomes links", || ["Security > planner", "Security > worker", "Security > reviewer", "worker > reviewer"].iter().all(|l| config().contains(l)));
    assert!(!config().contains("own_agents"), "{}", config());

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let mut c = conn::connect(ClientKind::Ui, "test", false).await.unwrap();
        c.link.send(ClientMsg::GetRules { project: None });
        let view = loop {
            if let DaemonMsg::Rules(v) = c.inbox.recv().await.unwrap() {
                break v;
            }
        };
        let mut file = view.global.clone();
        assert_eq!(file.agents.len(), 1);
        file.agents.clear();
        c.link.send(ClientMsg::SetRules { project: None, rules: Box::new(file) });
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let DaemonMsg::Config { settings, .. } = c.inbox.recv().await.unwrap() {
                    assert_eq!(settings.ask.links.len(), 1, "only the Worker's link to the Reviewer is left");
                    assert!(settings.ask.allows(AgentRole::Worker, AgentRole::Reviewer));
                    break;
                }
            }
        })
        .await
        .expect("the links go with their agent");
    });

    // An agent of a task, as the daemon notes it when it starts one.
    let init = Command::new(exe("tasktrail")).current_dir(&repo).arg("init").output().unwrap();
    assert!(init.status.success(), "{}", text(&init));
    let project = std::fs::read_dir(data.join("projects")).unwrap().flatten().next().unwrap().file_name().to_string_lossy().into_owned();
    let daemon_dir = tasktrail_core::paths::daemon_dir();
    let guard = GuardSession {
        role: AgentRole::Worker,
        project: project.clone(),
        card: "C1".into(),
        places: Places { worktree: tree.display().to_string(), repo: repo.display().to_string(), card: data.join("projects").join(&project).join("cards").join("C1").display().to_string(), ..Default::default() }.with_machine(),
        global_rules: data.join("rules.toml"),
        project_rules: data.join("projects").join(&project).join("rules.toml"),
        builtin: vec![],
        browser: Default::default(),
        back_on: false,
        board: None,
        boards: Default::default(),
    };
    let at = GuardSession::path(&daemon_dir, SESSION);
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    std::fs::write(&at, serde_json::to_vec(&guard).unwrap()).unwrap();

    // The user's own change from before the agent's first step isn't the agent's.
    std::fs::write(tree.join("mine.txt"), "m\n").unwrap();
    let file = |p: &str| serde_json::json!({"file_path": tree.join(p)});
    assert_eq!(hook("Edit", file("src/a.txt"), &tree), "");
    let told = hook("Edit", file("other.txt"), &tree);
    assert!(told.contains("\"deny\"") && told.contains("src (read, change)"), "{told}");
    assert!(hook("Write", file("src/new.txt"), &tree).contains("creating that isn't"), "creating isn't ticked");
    assert!(hook("mcp__files__write_file", file("src/a.txt"), &tree).contains("that tool isn't"));

    // A program it ran changed more than the list has.
    let done = || Command::new(exe("tasktrail")).current_dir(&tree).args(["agent", "done"]).env("TASKTRAIL_SESSION", SESSION).env("TASKTRAIL_GUARD", "1").output().unwrap();
    std::fs::write(tree.join("src").join("a.txt"), "changed\n").unwrap();
    std::fs::write(tree.join("other.txt"), "changed\n").unwrap();
    git(&tree, &["commit", "-q", "-a", "-m", "work"]);
    let out = done();
    assert!(!out.status.success() && text(&out).contains("- change other.txt") && !text(&out).contains("mine.txt") && !text(&out).contains("a.txt"), "{}", text(&out));
    // Put back, it goes on to the daemon (which doesn't know this made-up session).
    std::fs::write(tree.join("other.txt"), "o\n").unwrap();
    git(&tree, &["commit", "-q", "-a", "-m", "back"]);
    let out = done();
    assert!(text(&out).contains("doesn't know this session"), "{}", text(&out));

    let shown = Command::new(exe("tasktrail")).current_dir(&repo).args(["rules", "test", "--role", "worker", "delete src/a.txt"]).output().unwrap();
    assert!(!shown.status.success() && text(&shown).contains("the access list"), "{}", text(&shown));
    drop(_daemon);
    let _ = std::fs::remove_dir_all(&root);
}

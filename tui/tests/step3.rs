//! Build step 3, end to end against a real daemon: profiles, per-project and global
//! settings, and linked groups, from the command line.
//!
//! Needs `tasktraild` built next to `tasktrail` (`cargo build` at the workspace root).
//! vivasync's config is a scratch file here; the real one is never read.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};

struct Env {
    root: PathBuf,
    daemon: Child,
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn exe(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_tasktrail")).with_file_name(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}

fn git(dir: &Path, args: &[&str]) {
    let ok = Command::new("git").arg("-C").arg(dir).args(args).output().unwrap().status.success();
    assert!(ok, "git {args:?} failed");
}

fn run(env: &Env, dir: &Path, args: &[&str]) -> (bool, String) {
    let out = Command::new(exe("tasktrail"))
        .current_dir(dir)
        .args(args)
        .envs(vars(&env.root))
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    (out.status.success(), text)
}

fn ok(env: &Env, dir: &Path, args: &[&str]) -> String {
    let (good, text) = run(env, dir, args);
    assert!(good, "tasktrail {args:?}: {text}");
    text
}

fn fails(env: &Env, dir: &Path, args: &[&str]) -> String {
    let (good, text) = run(env, dir, args);
    assert!(!good, "tasktrail {args:?} should fail: {text}");
    text
}

fn vars(root: &Path) -> Vec<(&'static str, String)> {
    vec![
        ("TASKTRAIL_PIPE", format!("tasktrail-step3-{}.sock", std::process::id())),
        ("TASKTRAIL_DATA", root.join("data").display().to_string()),
        ("TASKTRAIL_VIVASYNC_CONFIG", root.join("vivasync.json").display().to_string()),
        ("TASKTRAIL_IDLE_EXIT", "30".into()),
        ("TASKTRAIL_NO_TOAST", "1".into()),
    ]
}

fn repo(root: &Path, name: &str, origin: &str) -> PathBuf {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q"]);
    git(&dir, &["remote", "add", "origin", origin]);
    dir
}

#[test]
fn profiles_settings_and_groups_from_the_command_line() {
    let root = std::env::temp_dir().join(format!("tasktrail-step3-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("vivasync.json"),
        r#"{"repos":{},"linkedRepos":{"shop":{"parent":"web","ports":{"base":20000,"blocks":1000,"size":10},
           "repos":{"web":{"slot":0,"remote":"web","paths":["D:/web"],"selfKeys":["BASE_URL"],"dev":"yarn dev -p",
           "links":{"api":["API_URL"]}},"api":{"slot":1,"remote":"api","paths":["D:/api"],"selfKeys":[],"links":{}}}}}}"#,
    )
    .unwrap();
    let daemon = Command::new(exe("tasktraild")).envs(vars(&root)).spawn().unwrap();
    let env = Env { root: root.clone(), daemon };
    let app = repo(&root, "app", "git@github.com:someone/app.git");
    let other = repo(&root, "other", "https://gitlab.example.com/team/other-svc.git");

    // Profiles.
    let list = ok(&env, &app, &["config", "profile", "list"]);
    assert!(list.contains("default") && list.contains("financfy"), "{list}");
    assert!(fails(&env, &app, &["init", "--profile", "nope"]).contains("no profile 'nope'"));
    let out = ok(&env, &app, &["init", "--profile", "financfy"]);
    assert!(out.contains("from the financfy profile"), "{out}");
    let boards = ok(&env, &app, &["board", "list"]);
    for b in ["financfy-dev", "financfy ", "production", "enterprise"] {
        assert!(boards.contains(b), "{b} missing: {boards}");
    }
    let show = ok(&env, &app, &["config", "show"]);
    assert!(show.contains("from financfy") && show.contains("\"provider\": \"worktrunk\""), "{show}");

    // Project settings: any key, checked before saving.
    ok(&env, &app, &["config", "set", "dev.command", "npm run dev -- --port {port}"]);
    ok(&env, &app, &["config", "set", "merge.remove_files", r#"["dist/cache"]"#]);
    ok(&env, &app, &["config", "set", "install", "null"]);
    assert!(fails(&env, &app, &["config", "set", "dev.command", "npm run dev"]).contains("{port}"));
    assert!(fails(&env, &app, &["config", "set", "no.such", "1"]).contains("no setting no.such"));
    let show = ok(&env, &app, &["config", "show"]);
    assert!(show.contains("npm run dev -- --port {port}") && show.contains("dist/cache") && show.contains("\"install\": null"), "{show}");

    // The default profile on another repo; then applying one later.
    ok(&env, &other, &["init"]);
    assert!(!ok(&env, &other, &["board", "list"]).contains("financfy-dev"));
    ok(&env, &other, &["config", "profile", "apply", "financfy"]);
    assert!(ok(&env, &other, &["board", "list"]).contains("financfy-dev"));

    // Global settings.
    ok(&env, &app, &["config", "set", "--global", "models.worker", "opus"]);
    assert!(fails(&env, &app, &["config", "set", "--global", "editor", "code"]).contains("{path}"));
    assert!(ok(&env, &app, &["config", "show"]).contains("\"worker\": \"opus\""));

    // Groups: the first read imports vivasync's.
    let list = ok(&env, &app, &["config", "group", "list"]);
    assert!(list.contains("shop: mother web, ports 20000-29999 (1000 blocks of 10)"), "{list}");
    assert!(list.contains("→ api: API_URL"), "{list}");
    std::fs::remove_file(root.join("vivasync.json")).unwrap();

    ok(&env, &app, &["config", "group", "add-project", "shop", "app", "--self-keys", "APP_URL"]);
    ok(&env, &app, &["config", "group", "link", "shop", "web", "app", "APP_URL"]);
    ok(&env, &app, &["config", "group", "mother", "shop", "app"]);
    ok(&env, &other, &["config", "group", "add", "tools"]);
    ok(&env, &other, &["config", "group", "add-project", "tools", "other"]);
    assert!(fails(&env, &app, &["config", "group", "add-project", "tools", "app", "--path", "D:/x"]).contains("already in the group shop"));
    assert!(fails(&env, &app, &["config", "group", "remove-project", "shop", "app"]).contains("mother"));
    assert!(fails(&env, &app, &["config", "group", "ports", "tools", "--base", "65000"]).contains("outside 1024-65535"));
    assert!(fails(&env, &app, &["config", "group", "import"]).contains("has no linked groups"));
    ok(&env, &app, &["config", "group", "unlink", "shop", "web", "api"]);

    let list = ok(&env, &app, &["config", "group", "list"]);
    assert!(list.contains("shop: mother app"), "{list}");
    assert!(list.contains("app          slot 2   app"), "{list}");
    assert!(list.contains("→ app: APP_URL") && !list.contains("→ api"), "{list}");
    assert!(list.contains("other        slot 0   other-svc"), "{list}");
    assert!(list.replace('\\', "/").contains(&format!("{}/other", root.display().to_string().replace('\\', "/"))), "{list}");
    drop(env);
}

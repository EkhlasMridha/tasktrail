//! A child's task runs with the group's mother: the mother's worktree of the same branch
//! (made from the child's source when missing), the same port block, and both worktrees'
//! env files pointing at each other's port, whatever left them stale.

use std::path::{Path, PathBuf};

use tasktrail_core::groups::{GroupRepo, Groups};
use tasktrail_core::proc::git;
use tasktrail_core::settings::{GlobalSettings, ProjectSettings};
use tasktrail_setup::{mother, Choice, Ctx};

fn repo(root: &Path, name: &str, env: &str) -> PathBuf {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q", "-b", "main"]).unwrap();
    git(&dir, &["config", "user.email", "t@example.com"]).unwrap();
    git(&dir, &["config", "user.name", "t"]).unwrap();
    std::fs::write(dir.join(".gitignore"), ".env*\n").unwrap();
    git(&dir, &["add", "."]).unwrap();
    git(&dir, &["commit", "-q", "-m", "first"]).unwrap();
    git(&dir, &["branch", "develop"]).unwrap();
    std::fs::write(dir.join(".env.local.stylent"), env).unwrap();
    dir
}

fn ctx(primary: &Path, root: &Path, groups: Groups) -> Ctx {
    let global = GlobalSettings { port_registry: Some(root.join("port-blocks.txt").display().to_string()), ..Default::default() };
    let mut settings = ProjectSettings::default();
    settings.dev.command = Some("npm run dev -- --port {port}".into());
    Ctx { primary: primary.to_path_buf(), origin: None, settings, global, groups, deps: Default::default() }
}

#[test]
fn a_child_runs_with_its_mother_on_the_same_block() {
    let root = std::env::temp_dir().join(format!("tt-mother-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let web = repo(&root, "web", "BASE_URL=http://localhost:3000\nAPI_URL=http://localhost:4000\n");
    let api = repo(&root, "api", "SELF=http://localhost:4000\nWEB=http://localhost:3000\n");
    let slash = |p: &Path| p.display().to_string().replace('\\', "/");

    // web is the mother (slot 0), api its child (slot 1).
    let mut groups = Groups::default();
    let d = GlobalSettings::default().ports;
    groups.add_group("shop").unwrap();
    groups.add_project("shop", "web", GroupRepo { paths: vec![slash(&web)], self_keys: vec!["BASE_URL".into()], ..Default::default() }, d).unwrap();
    groups.add_project("shop", "api", GroupRepo { paths: vec![slash(&api)], self_keys: vec!["SELF".into()], ..Default::default() }, d).unwrap();
    groups.link("shop", "web", "api", vec!["API_URL".into()]).unwrap();
    groups.link("shop", "api", "web", vec!["WEB".into()]).unwrap();
    let web_ctx = ctx(&web, &root, groups.clone());
    let api_ctx = ctx(&api, &root, groups);

    assert_eq!(mother::of(&web_ctx), None, "the mother has no mother");
    let m = mother::of(&api_ctx).expect("api is a child");
    assert_eq!((m.name.as_str(), m.child.as_str()), ("web", "api"));
    assert_eq!(m.repo.as_deref().map(slash), Some(slash(&web)));

    // The child's task, on a branch only it has.
    let branch = "feature/stylent@cart";
    let (ws_api, _) = tasktrail_setup::start(&api_ctx, &Choice::New { source: "develop".into(), branch: branch.into() }, &["develop".into()], &mut |_| {}).unwrap();
    let start = ws_api.port.unwrap() - 1;

    // The mother's worktree is made from the same source, on the same block, slot 0.
    let (ws_web, _) = mother::workspace(&web_ctx, &ws_api, &["develop".into()]).unwrap();
    assert!(ws_web.created && ws_web.branch == branch, "{ws_web:?}");
    assert_eq!(ws_web.port, Some(start));
    // Found, not made, the next time.
    let (again, _) = mother::workspace(&web_ctx, &ws_api, &["develop".into()]).unwrap();
    assert!(!again.created && again.worktree == ws_web.worktree);

    // Env files left stale (by Worktrunk, or from before the mother had the branch) are
    // pointed at each other's port.
    let api_env = Path::new(&ws_api.worktree).join(".env.local.stylent");
    let web_env = Path::new(&ws_web.worktree).join(".env.local.stylent");
    std::fs::write(&api_env, "PORT=1\nSELF=http://localhost:1\nWEB=http://localhost:3000\n").unwrap();
    std::fs::write(&web_env, "PORT=2\nBASE_URL=http://localhost:2\nAPI_URL=http://localhost:4000\n").unwrap();
    let notes = mother::sync_ports(&api_ctx, &ws_api, &web_ctx, &ws_web).unwrap();
    assert_eq!(notes.len(), 2, "{notes:?}");
    // Each one's own PORT follows its slot too, not only the links.
    assert_eq!(std::fs::read_to_string(&api_env).unwrap(), format!("PORT={}\nSELF=http://localhost:{}\nWEB=http://localhost:{start}\n", start + 1, start + 1));
    assert_eq!(std::fs::read_to_string(&web_env).unwrap(), format!("PORT={start}\nBASE_URL=http://localhost:{start}\nAPI_URL=http://localhost:{}\n", start + 1));
    // Nothing left to change.
    assert!(mother::sync_ports(&api_ctx, &ws_api, &web_ctx, &ws_web).unwrap().is_empty());

    // What can't be pointed there is said: a link that is not a local URL, and a key that
    // isn't in any env file.
    std::fs::write(&api_env, "SELF=http://localhost:1\nWEB=https://web.example.com\n").unwrap();
    std::fs::write(&web_env, "BASE_URL=http://localhost:2\n").unwrap();
    let notes = mother::sync_ports(&api_ctx, &ws_api, &web_ctx, &ws_web).unwrap();
    assert!(notes.iter().any(|n| n.starts_with("api:") && n.contains("WEB") && n.contains("not a local URL")), "{notes:?}");
    assert!(notes.iter().any(|n| n.starts_with("web:") && n.contains("API_URL") && n.contains("isn't set")), "{notes:?}");

    for w in [&ws_api.worktree, &ws_web.worktree] {
        let _ = git(Path::new(w), &["worktree", "remove", "--force", w]);
    }
    let _ = std::fs::remove_dir_all(&root);
}

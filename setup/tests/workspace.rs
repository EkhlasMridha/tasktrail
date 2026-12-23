//! Workspaces made with real git on throwaway repos, with the builtin provider: a new
//! branch from a source, an existing branch, env files and ports, a linked group.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use tasktrail_core::groups::{GroupRepo, Groups};
use tasktrail_core::model::WorkspaceOrigin;
use tasktrail_core::proc::git;
use tasktrail_core::settings::{GlobalSettings, ProjectSettings, SetupProvider};
use tasktrail_setup::{dev, ports, Choice, Ctx};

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
    std::fs::write(dir.join(".env.local"), "X=1\n").unwrap();
    dir
}

fn ctx(primary: &Path, root: &Path, groups: Groups) -> Ctx {
    let global = GlobalSettings {
        port_registry: Some(root.join("port-blocks.txt").display().to_string()),
        ..Default::default()
    };
    let mut settings = ProjectSettings::default();
    settings.local_hosts.push("*.fin*dev.com".into());
    settings.domain.pattern = Some("fin{env}dev.com".into());
    settings.domain.hosts_check = true;
    settings.dev.command = Some("npm run dev -- --port {port} --env {envfile}".into());
    Ctx { primary: primary.to_path_buf(), origin: None, settings, global, groups, deps: Default::default() }
}

#[test]
fn builtin_workspaces_from_new_and_existing_branches() {
    let root = std::env::temp_dir().join(format!("tt-ws-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let web = repo(&root, "web", "BASE_URL=http://localhost:3000\nAPI_URL=http://localhost:4000\nAUTH=http://financfydev.com:3000\n");
    let api = repo(&root, "api", "SELF=http://localhost:4000\nWEB=http://localhost:3000\n");
    let slash = |p: &Path| p.display().to_string().replace('\\', "/");

    // web (mother, slot 0) and api (slot 1) in one group.
    let mut groups = Groups::default();
    let d = GlobalSettings::default().ports;
    groups.add_group("shop").unwrap();
    let web_repo = GroupRepo { paths: vec![slash(&web)], self_keys: vec!["BASE_URL".into()], ..Default::default() };
    groups.add_project("shop", "web", web_repo, d).unwrap();
    let api_repo = GroupRepo { paths: vec![slash(&api)], self_keys: vec!["SELF".into()], ..Default::default() };
    groups.add_project("shop", "api", api_repo, d).unwrap();
    groups.link("shop", "web", "api", vec!["API_URL".into()]).unwrap();
    groups.link("shop", "api", "web", vec!["WEB".into()]).unwrap();
    groups.add_project("shop", "spare", GroupRepo { paths: vec!["D:/nowhere".into()], ..Default::default() }, d).unwrap();
    groups.link("shop", "web", "spare", vec!["SPARE_URL".into()]).unwrap();

    let web_ctx = ctx(&web, &root, groups.clone());
    let list = tasktrail_setup::branch_list(&web_ctx, &HashMap::new(), &["develop".into()]).unwrap();
    assert_eq!(list.environments, ["stylent"]);
    assert_eq!(list.sources[0], "develop");
    assert_eq!(list.primary_branch.as_deref(), Some("main"));

    // Option B: a new branch from develop.
    let branch = "feature/stylent@grn-filter";
    let choice = Choice::New { source: "develop".into(), branch: branch.into() };
    let mut notes = Vec::new();
    let (ws, warnings) = tasktrail_setup::start(&web_ctx, &choice, &["develop".into()], &mut |n| notes.push(n.to_string())).unwrap();
    assert!(notes.iter().any(|n| n.contains("Creating")), "{notes:?}");
    assert_eq!(ws.origin, WorkspaceOrigin::NewFromSource { source: "develop".into() });
    assert_eq!(ws.fork_point.as_ref().unwrap().branch, "develop");
    assert_eq!(ws.env.as_deref(), Some("stylent"));
    assert_eq!(ws.domain.as_deref(), Some("finstylentdev.com"));
    let block = ports::cksum(branch.as_bytes()) % 1000;
    assert_eq!(ws.port, Some(20000 + block * 10));
    assert!(warnings.iter().any(|w| w.contains("hosts file")), "{warnings:?}");
    assert!(warnings.iter().any(|w| w.contains("copied .env.local, .env.local.stylent")), "{warnings:?}");
    assert!(Path::new(&ws.worktree).ends_with("web.feature-stylent-grn-filter"), "{}", ws.worktree);
    let env = std::fs::read_to_string(Path::new(&ws.worktree).join(".env.local.stylent")).unwrap();
    // Own key → own port; the mother points at api's port; domain moved; spare untouched.
    let own = 20000 + block * 10;
    assert!(env.contains(&format!("BASE_URL=http://localhost:{own}")), "{env}");
    assert!(env.contains(&format!("API_URL=http://localhost:{}", own + 1)), "{env}");
    assert!(env.contains("AUTH=http://finstylentdev.com:3000"), "{env}");
    // Saved in the registry as the block's first port (as Worktrunk's script saves it),
    // found again with the same block.
    let reg = std::fs::read_to_string(root.join("port-blocks.txt")).unwrap();
    assert_eq!(reg, format!("{branch} {own} 10\n"));

    // The same branch in api, existing there: the child points at the mother, and the
    // mother's worktree is updated to api's port.
    git(&api, &["branch", branch, "develop"]).unwrap();
    let api_ctx = ctx(&api, &root, groups);
    let (ws_api, _) = tasktrail_setup::start(&api_ctx, &Choice::Existing { branch: branch.into(), use_primary: false }, &["develop".into(), "main".into()], &mut |_| {}).unwrap();
    assert_eq!(ws_api.origin, WorkspaceOrigin::Existing);
    assert_eq!(ws_api.port, Some(own + 1));
    let fork = ws_api.fork_point.unwrap();
    assert_eq!(fork.branch, "develop");
    let api_env = std::fs::read_to_string(Path::new(&ws_api.worktree).join(".env.local.stylent")).unwrap();
    assert!(api_env.contains(&format!("SELF=http://localhost:{}", own + 1)) && api_env.contains(&format!("WEB=http://localhost:{own}")), "{api_env}");

    // The dev command and its env file.
    assert_eq!(dev::command(&web_ctx, &ws).unwrap(), format!("npm run dev -- --port {own} --env .env.local.stylent"));
    // No subdomain set and BASE_URL on localhost: no host, the domain alone.
    assert_eq!(ws.host, None);
    // The dev server gets the environment's env file, as `wtk open` gives it (with-env.js).
    let vars = dev::env_vars(&web_ctx, &ws);
    assert!(vars.iter().any(|(k, v)| k == "API_URL" && *v == format!("http://localhost:{}", own + 1)), "{vars:?}");

    // A subdomain in the settings: the host, and the project's own URL key on it.
    let mut sub_ctx = web_ctx.clone();
    sub_ctx.settings.domain.subdomain = Some("invoice".into());
    let mut ws_sub = ws.clone();
    tasktrail_setup::refresh(&sub_ctx, &mut ws_sub).unwrap();
    assert_eq!(ws_sub.host.as_deref(), Some("invoice.finstylentdev.com"));
    let env = std::fs::read_to_string(Path::new(&ws.worktree).join(".env.local.stylent")).unwrap();
    assert!(env.contains(&format!("BASE_URL=http://invoice.finstylentdev.com:{own}")), "{env}");
    // Without the setting again, the subdomain is read back from that key.
    let mut ws_again = ws.clone();
    tasktrail_setup::refresh(&web_ctx, &mut ws_again).unwrap();
    assert_eq!(ws_again.host.as_deref(), Some("invoice.finstylentdev.com"));
    let url = dev::browse_url(&ws_again).unwrap();
    assert!([format!("http://localhost:{own}"), format!("http://invoice.finstylentdev.com:{own}")].contains(&url), "{url}");

    // An environment named in the settings, without an env file: offered, and it uses the fallback.
    let mut named_ctx = web_ctx.clone();
    named_ctx.settings.env.names = vec!["staging".into()];
    assert_eq!(tasktrail_setup::branch_list(&named_ctx, &HashMap::new(), &[]).unwrap().environments, ["stylent", "staging"]);
    let choice = Choice::New { source: "develop".into(), branch: "feature/staging@x".into() };
    let (ws_named, notes) = tasktrail_setup::start(&named_ctx, &choice, &["develop".into()], &mut |_| {}).unwrap();
    assert_eq!((ws_named.env.as_deref(), ws_named.domain.as_deref()), (Some("staging"), Some("finstagingdev.com")));
    assert!(notes.iter().any(|n| n.contains("there is no .env.local.staging")), "{notes:?}");
    assert_eq!(dev::env_file(&named_ctx, &ws_named), ".env.local");

    // Errors: the primary checkout's branch, a taken name, a bad name.
    let err = tasktrail_setup::start(&web_ctx, &Choice::Existing { branch: "main".into(), use_primary: false }, &[], &mut |_| {}).unwrap_err();
    assert!(err.to_string().contains("primary checkout"), "{err}");
    let (in_primary, _) = tasktrail_setup::start(&web_ctx, &Choice::Existing { branch: "main".into(), use_primary: true }, &[], &mut |_| {}).unwrap();
    assert!(in_primary.in_primary && in_primary.env.is_none() && in_primary.port.is_some());
    assert!(tasktrail_setup::start(&web_ctx, &choice, &[], &mut |_| {}).unwrap_err().to_string().contains("already exists"));
    let bad = Choice::New { source: "develop".into(), branch: "feature/a b".into() };
    assert!(tasktrail_setup::start(&web_ctx, &bad, &[], &mut |_| {}).is_err());

    // The "none" provider: a plain worktree, nothing copied.
    let mut plain = ctx(&web, &root, Groups::default());
    plain.settings.setup.provider = SetupProvider::None;
    let (ws_plain, _) = tasktrail_setup::start(&plain, &Choice::New { source: "main".into(), branch: "fix/stylent@plain".into() }, &[], &mut |_| {}).unwrap();
    assert!(!Path::new(&ws_plain.worktree).join(".env.local").exists());

    for w in [&ws.worktree, &ws_api.worktree, &ws_plain.worktree] {
        let _ = git(Path::new(w), &["worktree", "remove", "--force", w]);
    }
    let _ = std::fs::remove_dir_all(&root);
}

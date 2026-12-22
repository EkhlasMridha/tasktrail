//! Shared dependencies (PLAN-31, 31.5 phase 1): storing after a first install, reusing the
//! stored copy, the key's lock, and deleting worktrees safely. The package manager is a
//! fake (a Node script that writes a `node_modules` folder), so this needs Node only.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use tasktrail_core::proc::git;
use tasktrail_core::settings::{DepsLayout, GlobalDeps, ProjectSettings};
use tasktrail_core::share;
use tasktrail_setup::cleanup;
use tasktrail_setup::deps::store::{Marker, Store};
use tasktrail_setup::deps::{self, Ctx, Done, Options};

const FAKE: &str = r#"
const fs = require('fs'), path = require('path');
fs.appendFileSync(path.join(__dirname, '..', 'runs.txt'), 'run\n');
if (fs.existsSync('FAIL')) { process.exit(1); }
if (fs.existsSync('SLOW')) { const t = Date.now(); while (Date.now() - t < 1500) {} }
fs.mkdirSync('node_modules/pkg/lib', { recursive: true });
fs.mkdirSync('node_modules/.cache', { recursive: true });
fs.writeFileSync('node_modules/pkg/index.js', 'module.exports = require("./lib/a")');
fs.writeFileSync('node_modules/pkg/lib/a.js', 'module.exports = 42');
fs.writeFileSync('node_modules/.package-lock.json', '{"state":1}');
fs.writeFileSync('node_modules/.cache/blob', 'cache');
if (fs.existsSync('CHANGE_LOCK')) { fs.appendFileSync('package-lock.json', ' '); fs.unlinkSync('CHANGE_LOCK'); }
"#;

fn node_available() -> bool {
    std::process::Command::new("node").arg("--version").output().is_ok_and(|o| o.status.success())
}

struct Fixture {
    root: PathBuf,
    primary: PathBuf,
    ctx: Ctx,
}

impl Fixture {
    fn new(name: &str) -> Fixture {
        let root = std::env::temp_dir().join(format!("tt-deps-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let primary = root.join("app");
        std::fs::create_dir_all(&primary).unwrap();
        git(&primary, &["init", "-q", "-b", "main"]).unwrap();
        git(&primary, &["config", "user.email", "t@example.com"]).unwrap();
        git(&primary, &["config", "user.name", "t"]).unwrap();
        std::fs::write(primary.join("package.json"), r#"{"name":"app","dependencies":{"pkg":"1.0.0"},"scripts":{}}"#).unwrap();
        std::fs::write(primary.join("package-lock.json"), r#"{"lockfileVersion":3,"packages":{"node_modules/pkg":{"version":"1.0.0"}}}"#).unwrap();
        std::fs::write(primary.join("fake-install.js"), FAKE).unwrap();
        std::fs::write(primary.join(".gitignore"), "node_modules\nFAIL\nSLOW\nCHANGE_LOCK\n").unwrap();
        git(&primary, &["add", "."]).unwrap();
        git(&primary, &["commit", "-qm", "first"]).unwrap();
        let mut settings = ProjectSettings::default();
        settings.deps.shared = true;
        // These tests are about worktrees with files of their own; the link layout (the
        // default) has its own tests below.
        settings.deps.layout = DepsLayout::Files;
        settings.deps.after_link = "none".into();
        settings.install = Some("node fake-install.js".into());
        let ctx = Ctx {
            repo_id: "local-app".into(),
            name: "app".into(),
            primary: primary.clone(),
            settings,
            global: GlobalDeps::default(),
            data_dir: root.join("data"),
            holder: "TK-1".into(),
            branch: None,
        };
        Fixture { root, primary, ctx }
    }

    fn worktree(&self, branch: &str) -> PathBuf {
        let tree = self.root.join(format!("app.{}", branch.replace('/', "-")));
        git(&self.primary, &["worktree", "add", "-q", "-b", branch, &tree.display().to_string()]).unwrap();
        tree
    }

    fn runs(&self) -> usize {
        std::fs::read_to_string(self.root.join("runs.txt")).map(|t| t.lines().count()).unwrap_or(0)
    }

    fn ensure(&self, tree: &Path) -> Done {
        let r = deps::ensure(&self.ctx, tree, Options::default(), &mut |_| {}).unwrap();
        assert_eq!(r.len(), 1, "{r:?}");
        r[0].done.clone()
    }

    fn store(&self) -> Store {
        Store::new(&self.root.join("data/deps"), "local-app")
    }
}

#[test]
fn a_first_install_is_stored_and_the_next_worktree_shares_it() {
    if !node_available() {
        eprintln!("skipped: no node");
        return;
    }
    let f = Fixture::new("store");
    let a = f.worktree("feature/a");
    let Done::Installed { copy, stored: true, .. } = f.ensure(&a) else { panic!() };
    assert_eq!(f.runs(), 1);
    let store = f.store();
    let stored = store.copy_dir(&copy).join("node_modules");
    assert!(stored.join("pkg/index.js").is_file());
    assert!(!stored.join(".cache").exists(), "caches aren't stored");
    assert!(!stored.join(".tasktrail-deps").exists(), "the marker isn't stored");
    // The worktree keeps its own folder, untouched (its cache too).
    assert!(a.join("node_modules/.cache/blob").is_file());
    assert_eq!(f.ensure(&a), Done::Current { copy: copy.clone() });

    // The second worktree with the same lockfile gets the folder without an install.
    let b = f.worktree("feature/b");
    let Done::Shared { copy: c2, files, .. } = f.ensure(&b) else { panic!() };
    assert_eq!((c2.as_str(), f.runs()), (copy.as_str(), 1));
    assert_eq!(files, 3);
    assert_eq!(std::fs::read_to_string(b.join("node_modules/pkg/lib/a.js")).unwrap(), "module.exports = 42");
    assert!(!b.join("node_modules/.cache").exists(), "a reused copy starts its own caches");
    // The state file is the worktree's own; package files are shared with the store.
    assert_ne!(share::file_id(&b.join("node_modules/.package-lock.json")), share::file_id(&stored.join(".package-lock.json")));
    if store.index().method == Some(share::Method::Hardlink) {
        assert_eq!(share::file_id(&b.join("node_modules/pkg/index.js")), share::file_id(&stored.join("pkg/index.js")));
    }
    assert!(Marker::read(&b.join("node_modules")).is_some_and(|m| m.name == copy && m.shared));
    let idx = store.index();
    assert_eq!(idx.copies[&copy].worktrees.len(), 2, "{idx:?}");

    // Deleting is safe: each way of removing a worktree leaves the stored files and the
    // other worktrees alone.
    let c = f.worktree("feature/c");
    f.ensure(&c);
    let d = f.worktree("feature/d");
    f.ensure(&d);
    let t = cleanup::Target {
        repo: f.primary.clone(),
        branch: "feature/b".into(),
        worktree: Some(b.clone()),
        created: true,
        in_primary: false,
        helpers: vec![],
        destinations: vec!["main".into()],
        landed_as_copies: false,
        shared_with: vec![],
    };
    let r = cleanup::remove(&t, false, false, None);
    assert!(r.worktree && !b.exists(), "{r:?}");
    git(&f.primary, &["worktree", "remove", "--force", &c.display().to_string()]).unwrap();
    assert!(!c.exists());
    std::fs::remove_dir_all(&d).unwrap();
    for (p, size, _) in store.record(&copy).unwrap().files {
        assert_eq!(std::fs::metadata(store.copy_dir(&copy).join(&p)).unwrap().len(), size, "{p}");
    }
    assert_eq!(std::fs::read_to_string(stored.join("pkg/lib/a.js")).unwrap(), "module.exports = 42");
    assert_eq!(std::fs::read_to_string(a.join("node_modules/pkg/lib/a.js")).unwrap(), "module.exports = 42");
    assert!(store.healthy(&copy), "nothing in the copy changed");

    // And the other way: deleting the stored copy leaves a worktree's files intact.
    let e = f.worktree("feature/e");
    f.ensure(&e);
    share::remove_tree(&store.copy_dir(&copy)).unwrap();
    assert_eq!(std::fs::read_to_string(e.join("node_modules/pkg/lib/a.js")).unwrap(), "module.exports = 42");
    assert_eq!(std::fs::read_to_string(a.join("node_modules/pkg/index.js")).unwrap(), "module.exports = require(\"./lib/a\")");
    let _ = std::fs::remove_dir_all(&f.root);
}

#[test]
fn a_failed_install_stores_nothing_and_a_changed_lockfile_is_stored_under_its_new_key() {
    if !node_available() {
        eprintln!("skipped: no node");
        return;
    }
    let f = Fixture::new("fail");
    let a = f.worktree("feature/a");
    std::fs::write(a.join("FAIL"), "").unwrap();
    assert!(deps::ensure(&f.ctx, &a, Options::default(), &mut |_| {}).is_err());
    let store = f.store();
    assert!(store.index().copies.is_empty());
    assert!(std::fs::read_dir(&store.dir).map(|d| d.flatten().all(|e| !e.file_name().to_string_lossy().starts_with("npm"))).unwrap_or(true));
    std::fs::remove_file(a.join("FAIL")).unwrap();
    // The install changes the lockfile: the copy is stored under the key after it.
    std::fs::write(a.join("CHANGE_LOCK"), "").unwrap();
    let Done::Installed { copy, stored: true, .. } = f.ensure(&a) else { panic!() };
    let b = f.worktree("feature/b");
    // b has the original lockfile: another key, so its own install.
    let Done::Installed { copy: other, .. } = f.ensure(&b) else { panic!() };
    assert_ne!(copy, other);
    assert_eq!(f.runs(), 3);
    let _ = std::fs::remove_dir_all(&f.root);
}

#[test]
fn two_ensures_for_one_new_key_install_once() {
    if !node_available() {
        eprintln!("skipped: no node");
        return;
    }
    let f = Arc::new(Fixture::new("lock"));
    let a = f.worktree("feature/a");
    let b = f.worktree("feature/b");
    std::fs::write(a.join("SLOW"), "").unwrap();
    std::fs::write(b.join("SLOW"), "").unwrap();
    let waited = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let threads: Vec<_> = [(a.clone(), "TK-1"), (b.clone(), "TK-2")]
        .into_iter()
        .map(|(tree, holder)| {
            let f = f.clone();
            let waited = waited.clone();
            std::thread::spawn(move || {
                let mut ctx = f.ctx.clone();
                ctx.holder = holder.into();
                deps::ensure(&ctx, &tree, Options::default(), &mut |m| {
                    if m.starts_with("Waiting") {
                        waited.lock().unwrap().push(m.to_string());
                    }
                })
                .unwrap()
            })
        })
        .collect();
    let done: Vec<Done> = threads.into_iter().map(|t| t.join().unwrap().remove(0).done).collect();
    assert_eq!(f.runs(), 1, "{done:?}");
    assert!(done.iter().any(|d| matches!(d, Done::Shared { .. })), "{done:?}");
    let w = waited.lock().unwrap();
    assert!(w.iter().any(|m| m.contains("TK-1's install") || m.contains("TK-2's install")), "{w:?}");
    let _ = std::fs::remove_dir_all(&f.root);
}

#[test]
fn with_the_store_on_another_drive_the_worktree_gets_a_normal_install() {
    if !node_available() {
        eprintln!("skipped: no node");
        return;
    }
    // A folder that fails the check (a file where the folder should be) is never replaced
    // by another folder: the worktree gets its own install and the error.
    let mut f = Fixture::new("refused");
    std::fs::create_dir_all(f.root.join("data")).unwrap();
    std::fs::write(f.root.join("data/deps"), "not a folder").unwrap();
    f.ctx.global = GlobalDeps::default();
    let a = f.worktree("feature/a");
    let r = deps::ensure(&f.ctx, &a, Options::default(), &mut |_| {}).unwrap();
    assert!(matches!(&r[0].done, Done::Own { installed: true, .. }), "{r:?}");
    assert!(r[0].refused.is_some());
    assert!(a.join("node_modules/pkg/index.js").is_file());
    let _ = std::fs::remove_dir_all(&f.root);
}

// --- phase 2: into the flow -------------------------------------------------------------

fn ws_ctx(f: &Fixture, shared: bool) -> tasktrail_setup::Ctx {
    let mut settings = f.ctx.settings.clone();
    settings.deps.shared = shared;
    settings.ports.enabled = false;
    tasktrail_setup::Ctx {
        primary: f.primary.clone(),
        origin: None,
        settings,
        global: Default::default(),
        groups: Default::default(),
        deps: deps::DepsCtx { repo_id: "local-app".into(), name: "app".into(), data_dir: f.root.join("data"), holder: "TK-7".into() },
    }
}

#[test]
fn a_new_worktree_has_its_dependencies_when_it_is_made() {
    if !node_available() {
        eprintln!("skipped: no node");
        return;
    }
    let f = Fixture::new("flow");
    let ctx = ws_ctx(&f, true);
    let choice = tasktrail_setup::Choice::New { source: "main".into(), branch: "feature/a".into() };
    let mut seen = vec![];
    let (ws, notes) = tasktrail_setup::start(&ctx, &choice, &[], &mut |p| seen.push(p.to_string())).unwrap();
    let tree = PathBuf::from(&ws.worktree);
    assert!(tree.join("node_modules/pkg/index.js").is_file(), "{notes:?}");
    assert!(ws.installed, "the install-once prefix isn't needed any more");
    let d = ws.deps.clone().unwrap();
    assert!(d.shared && d.copy.is_some() && d.line.contains("installed dependencies"), "{d:?}");
    assert!(seen.iter().any(|s| s.contains("first time for this lockfile")), "{seen:?}");
    // The next one shares the stored copy.
    let choice = tasktrail_setup::Choice::New { source: "main".into(), branch: "feature/b".into() };
    let (ws2, _) = tasktrail_setup::start(&ctx, &choice, &[], &mut |_| {}).unwrap();
    let d2 = ws2.deps.unwrap();
    assert!(d2.line.starts_with("shared stored dependencies") && d2.worktrees == 2, "{d2:?}");
    assert_eq!(d2.summary(), format!("shared, {}, 2 worktrees", deps::ensure::short(d2.copy.as_deref().unwrap())));
    assert_eq!(f.runs(), 1);

    // With sharing off, nothing changes: no install at creation, no deps on the card.
    let off = ws_ctx(&f, false);
    let choice = tasktrail_setup::Choice::New { source: "main".into(), branch: "feature/c".into() };
    let (ws3, _) = tasktrail_setup::start(&off, &choice, &[], &mut |_| {}).unwrap();
    assert!(!Path::new(&ws3.worktree).join("node_modules").exists() && ws3.deps.is_none() && !ws3.installed);
    let _ = std::fs::remove_dir_all(&f.root);
}

#[test]
fn a_lockfile_change_on_the_branch_is_noticed_and_installed() {
    if !node_available() {
        eprintln!("skipped: no node");
        return;
    }
    let f = Fixture::new("change");
    let ctx = ws_ctx(&f, true);
    let choice = tasktrail_setup::Choice::New { source: "main".into(), branch: "feature/a".into() };
    let (mut ws, _) = tasktrail_setup::start(&ctx, &choice, &[], &mut |_| {}).unwrap();
    let tree = PathBuf::from(&ws.worktree);
    assert!(!deps::inputs_changed(&ctx, &ws));
    let old = ws.deps.clone().unwrap().copy.unwrap();
    // A commit on the branch changes the lockfile.
    std::fs::write(tree.join("package-lock.json"), r#"{"lockfileVersion":3,"packages":{"node_modules/pkg":{"version":"1.0.1"}}}"#).unwrap();
    git(&tree, &["commit", "-qam", "bump pkg"]).unwrap();
    assert!(deps::inputs_changed(&ctx, &ws));
    deps::for_workspace(&ctx, &mut ws, false, false, &mut |_| {});
    let new = ws.deps.clone().unwrap();
    assert_ne!(new.copy.as_deref(), Some(old.as_str()), "{new:?}");
    assert!(!deps::inputs_changed(&ctx, &ws));
    assert_eq!(f.runs(), 2);
    // The old copy is untouched (still healthy) for the worktrees on it.
    assert!(f.store().healthy(&old));
    let _ = std::fs::remove_dir_all(&f.root);
}

#[test]
fn a_providers_install_is_adopted() {
    if !node_available() {
        eprintln!("skipped: no node");
        return;
    }
    let f = Fixture::new("adopt");
    let mut ctx = ws_ctx(&f, true);
    ctx.settings.setup.provider = tasktrail_core::settings::SetupProvider::Script;
    ctx.settings.setup.script = Some("git worktree add -q {worktree} {branch} && cd {worktree} && node fake-install.js".into());
    let choice = tasktrail_setup::Choice::New { source: "main".into(), branch: "feature/a".into() };
    let (ws, notes) = tasktrail_setup::start(&ctx, &choice, &[], &mut |_| {}).unwrap();
    assert_eq!(f.runs(), 1, "the script's install is taken over, not run again: {notes:?}");
    let d = ws.deps.unwrap();
    assert!(d.shared && d.line.contains("stored them"), "{d:?}");
    // Worktrunk's hook installed it: the same, with a note about the hook.
    let tree = f.worktree("feature/w");
    std::process::Command::new("node").arg("fake-install.js").current_dir(&tree).status().unwrap();
    let mut ws = tasktrail_core::model::Workspace {
        branch: "feature/w".into(),
        worktree: tree.display().to_string(),
        origin: tasktrail_core::model::WorkspaceOrigin::Existing,
        fork_point: None,
        env: None,
        port: None,
        domain: None,
        host: None,
        host_unlisted: false,
        provider: tasktrail_core::settings::SetupProvider::Worktrunk,
        installed: true,
        in_primary: false,
        created: true,
        missing: false,
        deps: None,
    };
    let runs = f.runs();
    let notes = deps::for_workspace(&ctx, &mut ws, true, false, &mut |_| {});
    assert_eq!(f.runs(), runs);
    assert!(notes.iter().any(|n| n.contains("tasktrail deps ensure .")), "{notes:?}");
    let _ = std::fs::remove_dir_all(&f.root);
}

// --- phase 3: dependency changes ---------------------------------------------------------

#[test]
fn deps_run_stores_the_change_and_leaves_the_old_copy_alone() {
    if !node_available() {
        eprintln!("skipped: no node");
        return;
    }
    let f = Fixture::new("run");
    let a = f.worktree("feature/a");
    let Done::Installed { copy: old, .. } = f.ensure(&a) else { panic!() };
    let b = f.worktree("feature/b");
    assert!(matches!(f.ensure(&b), Done::Shared { .. }));
    // A fake `yarn add zod`: package.json and the lockfile change, then the install.
    let mut run = |dir: &Path| -> anyhow::Result<()> {
        std::fs::write(dir.join("package.json"), r#"{"name":"app","dependencies":{"pkg":"1.0.0","zod":"3.0.0"},"scripts":{}}"#)?;
        std::fs::write(dir.join("package-lock.json"), r#"{"lockfileVersion":3,"packages":{"node_modules/pkg":{"version":"1.0.0"},"node_modules/zod":{"version":"3.0.0"}}}"#)?;
        let ok = std::process::Command::new("node").arg("fake-install.js").current_dir(dir).status()?.success();
        std::fs::create_dir_all(dir.join("node_modules/zod"))?;
        std::fs::write(dir.join("node_modules/zod/index.js"), "module.exports = 'zod'")?;
        anyhow::ensure!(ok, "install failed");
        Ok(())
    };
    let r = deps::ensure::run_change(&f.ctx, &b, &b, &mut run, &mut |_| {}).unwrap().unwrap();
    let Done::Installed { copy: new, stored: true, .. } = &r.done else { panic!("{r:?}") };
    assert_ne!(new, &old);
    let store = f.store();
    assert!(store.copy_dir(new).join("node_modules/zod/index.js").is_file());
    assert!(store.healthy(&old), "the old copy's files are unchanged");
    assert!(!store.copy_dir(&old).join("node_modules/zod").exists());
    assert!(a.join("node_modules/pkg/lib/a.js").is_file() && !a.join("node_modules/zod").exists());
    assert!(Marker::read(&b.join("node_modules")).is_some_and(|m| &m.name == new));
    let _ = std::fs::remove_dir_all(&f.root);
}

#[test]
fn an_edited_shared_file_marks_the_copy_changed() {
    if !node_available() {
        eprintln!("skipped: no node");
        return;
    }
    let f = Fixture::new("edited");
    let a = f.worktree("feature/a");
    let Done::Installed { copy, .. } = f.ensure(&a) else { panic!() };
    let store = f.store();
    if store.index().method != Some(share::Method::Hardlink) {
        eprintln!("skipped: this disk clones, so an edit stays in its worktree");
        return;
    }
    // Someone edits a package file in place, through the worktree.
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(a.join("node_modules/pkg/lib/a.js"), "module.exports = 43").unwrap();
    assert!(!store.healthy(&copy));
    assert!(store.index().copies[&copy].changed);
    // The card of the worktree on it gets the note.
    let r = deps::ensure(&f.ctx, &a, Options::default(), &mut |_| {}).unwrap();
    assert!(r[0].notes.iter().any(|n| n == deps::ensure::EDITED_NOTE), "{r:?}");
    // It isn't handed to a new worktree, which installs; the edited copy moves aside and
    // the install is stored under the name, for every later worktree.
    let b = f.worktree("feature/b");
    let Done::Installed { copy: again, stored: true, .. } = f.ensure(&b) else { panic!() };
    assert_eq!(again, copy);
    let idx = store.index();
    let retired: Vec<&String> = idx.copies.keys().filter(|k| k.starts_with(&format!("{copy}-edited-"))).collect();
    assert_eq!(retired.len(), 1, "{idx:?}");
    assert!(idx.copies[retired[0]].changed && !idx.copies[&copy].changed);
    assert!(store.healthy(&copy));
    // The worktree on the edited copy still says so, and its next ensure gives it the
    // new copy.
    assert!(Marker::read(&a.join("node_modules")).is_some_and(|m| &m.name == retired[0]));
    assert!(matches!(f.ensure(&a), Done::Shared { .. }));
    assert_eq!(std::fs::read_to_string(a.join("node_modules/pkg/lib/a.js")).unwrap(), "module.exports = 42");
    // A third worktree shares the new copy whole: no install.
    let runs = f.runs();
    let c = f.worktree("feature/c");
    assert!(matches!(f.ensure(&c), Done::Shared { .. }));
    assert_eq!(f.runs(), runs);
    let _ = std::fs::remove_dir_all(&f.root);
}

// --- phase 4: subfolders and workspaces -------------------------------------------------

const FAKE_WORKSPACE: &str = r#"
const fs = require('fs'), path = require('path');
fs.appendFileSync(path.join(__dirname, '..', 'runs.txt'), 'run\n');
fs.mkdirSync('node_modules/pkg', { recursive: true });
fs.mkdirSync('node_modules/@app', { recursive: true });
fs.mkdirSync('packages/ui/node_modules/only-ui', { recursive: true });
fs.writeFileSync('node_modules/pkg/index.js', 'module.exports = 1');
fs.writeFileSync('packages/ui/node_modules/only-ui/index.js', 'module.exports = "ui"');
fs.symlinkSync('../../packages/ui', 'node_modules/@app/ui', 'junction');
fs.symlinkSync(path.join(process.cwd(), 'packages', 'ui'), 'node_modules/@app/abs', 'junction');
"#;

#[test]
fn subfolder_projects_each_get_their_own_node_modules() {
    if !node_available() {
        eprintln!("skipped: no node");
        return;
    }
    let f = Fixture::new("sub");
    for sub in ["web", "server"] {
        let d = f.primary.join(sub);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("package.json"), format!(r#"{{"name":"{sub}","dependencies":{{"pkg":"1.0.0"}}}}"#)).unwrap();
        std::fs::write(d.join("package-lock.json"), format!(r#"{{"lockfileVersion":3,"name":"{sub}"}}"#)).unwrap();
        std::fs::write(d.join("fake-install.js"), FAKE.replace("path.join(__dirname, '..', 'runs.txt')", "path.join(__dirname, '..', '..', 'runs.txt')")).unwrap();
    }
    std::fs::remove_file(f.primary.join("package.json")).unwrap();
    std::fs::remove_file(f.primary.join("package-lock.json")).unwrap();
    git(&f.primary, &["add", "-A"]).unwrap();
    git(&f.primary, &["commit", "-qm", "two projects"]).unwrap();
    let a = f.worktree("feature/a");
    let r = deps::ensure(&f.ctx, &a, Options::default(), &mut |_| {}).unwrap();
    assert_eq!(r.iter().map(|r| r.rel.as_str()).collect::<Vec<_>>(), ["server", "web"]);
    let keys: Vec<String> = r.iter().map(|r| match &r.done { Done::Installed { copy, .. } => copy.clone(), d => panic!("{d:?}") }).collect();
    assert_ne!(keys[0], keys[1], "each project has its own key");
    assert!(a.join("web/node_modules/pkg/index.js").is_file() && a.join("server/node_modules/pkg/index.js").is_file());
    let b = f.worktree("feature/b");
    let r = deps::ensure(&f.ctx, &b, Options::default(), &mut |_| {}).unwrap();
    assert!(r.iter().all(|r| matches!(r.done, Done::Shared { .. })), "{r:?}");
    assert!(b.join("web/node_modules/pkg/index.js").is_file() && b.join("server/node_modules/pkg/index.js").is_file());
    assert_eq!(f.runs(), 2);
    let _ = std::fs::remove_dir_all(&f.root);
}

fn workspace_case(name: &str, lockfile: &str) {
    if !node_available() {
        eprintln!("skipped: no node");
        return;
    }
    let f = Fixture::new(name);
    std::fs::write(f.primary.join("package.json"), r#"{"name":"mono","workspaces":["packages/*"],"dependencies":{"pkg":"1.0.0"}}"#).unwrap();
    std::fs::remove_file(f.primary.join("package-lock.json")).unwrap();
    std::fs::write(f.primary.join(lockfile), "# lockfile\n").unwrap();
    std::fs::create_dir_all(f.primary.join("packages/ui")).unwrap();
    std::fs::write(f.primary.join("packages/ui/package.json"), r#"{"name":"@app/ui","dependencies":{"only-ui":"1"}}"#).unwrap();
    std::fs::write(f.primary.join("packages/ui/index.js"), "module.exports = 'ui'").unwrap();
    std::fs::write(f.primary.join("fake-install.js"), FAKE_WORKSPACE).unwrap();
    git(&f.primary, &["add", "-A"]).unwrap();
    git(&f.primary, &["commit", "-qm", "workspace"]).unwrap();
    let a = f.worktree("feature/a");
    let Done::Installed { copy, stored: true, .. } = f.ensure(&a) else { panic!() };
    let record = f.store().record(&copy).unwrap();
    assert_eq!(record.folders, ["node_modules", "packages/ui/node_modules"]);
    let b = f.worktree("feature/b");
    assert!(matches!(f.ensure(&b), Done::Shared { .. }));
    assert_eq!(f.runs(), 1);
    assert_eq!(std::fs::read_to_string(b.join("packages/ui/node_modules/only-ui/index.js")).unwrap(), "module.exports = \"ui\"");
    // Workspace links point into the new worktree, relative or absolute.
    for link in ["node_modules/@app/ui", "node_modules/@app/abs"] {
        let resolved = std::fs::canonicalize(b.join(link)).unwrap();
        assert_eq!(resolved, std::fs::canonicalize(b.join("packages/ui")).unwrap(), "{link}");
    }
    let _ = std::fs::remove_dir_all(&f.root);
}

#[test]
fn an_npm_workspace_is_stored_and_shared_by_path() {
    workspace_case("npm-ws", "package-lock.json");
}

#[test]
fn a_yarn_workspace_is_stored_and_shared_by_path() {
    workspace_case("yarn-ws", "yarn.lock");
}

#[test]
fn a_store_inside_the_project_is_invisible_to_git() {
    if !node_available() {
        eprintln!("skipped: no node");
        return;
    }
    let mut f = Fixture::new("inside");
    f.ctx.settings.deps.store = Some("{primary}/.tasktrail-deps".into());
    let a = f.worktree("feature/a");
    assert!(matches!(f.ensure(&a), Done::Installed { stored: true, .. }));
    assert!(f.primary.join(".tasktrail-deps/local-app").is_dir());
    let status = git(&f.primary, &["status", "--porcelain", "--ignored=no"]).unwrap();
    assert!(!status.contains(".tasktrail-deps"), "{status}");
    let b = f.worktree("feature/b");
    assert!(matches!(f.ensure(&b), Done::Shared { .. }));
    let _ = std::fs::remove_dir_all(&f.root);
}

// --- phase 5: cleanup and moving the folder ---------------------------------------------

fn bump_lock(tree: &Path, n: u32) {
    std::fs::write(tree.join("package-lock.json"), format!(r#"{{"lockfileVersion":3,"packages":{{"node_modules/pkg":{{"version":"1.0.{n}"}}}}}}"#)).unwrap();
    git(tree, &["commit", "-qam", &format!("lock {n}")]).unwrap();
}

#[test]
fn cleanup_keeps_what_is_used_and_recent_and_deletes_the_rest() {
    if !node_available() {
        eprintln!("skipped: no node");
        return;
    }
    let mut f = Fixture::new("gc");
    f.ctx.settings.deps.keep_unused = 1;
    f.ctx.settings.deps.keep_days = 7;
    // Four copies: one in use, three unused (of which one edited).
    let mut copies = vec![];
    let mut trees = vec![];
    for n in 0..4u32 {
        let t = f.worktree(&format!("feature/{n}"));
        bump_lock(&t, n + 1);
        let Done::Installed { copy, .. } = f.ensure(&t) else { panic!() };
        copies.push(copy);
        trees.push(t);
    }
    let store = f.store();
    for t in &trees[1..] {
        git(&f.primary, &["worktree", "remove", "--force", &t.display().to_string()]).unwrap();
    }
    // copies[1] was used 30 days ago, copies[2] 20 days ago, copies[3] an hour ago but edited.
    let now = deps::store::now();
    store
        .update_index(|i| {
            i.copies.get_mut(&copies[1]).unwrap().last_used = now - 30 * 86_400;
            i.copies.get_mut(&copies[2]).unwrap().last_used = now - 20 * 86_400;
            i.copies.get_mut(&copies[3]).unwrap().last_used = now - 3600;
            i.copies.get_mut(&copies[3]).unwrap().changed = true;
        })
        .unwrap();
    let dry = deps::gc::gc(&store, &f.primary, &f.ctx.settings.deps, true).unwrap();
    let gone: Vec<&String> = dry.deleted.iter().map(|(n, _)| n).collect();
    // The edited copy is kept for the days (its other packages still serve installs), and
    // doesn't take the place of the most recent unedited one.
    assert!(gone.contains(&&copies[1]) && !gone.contains(&&copies[3]) && !gone.contains(&&copies[0]) && !gone.contains(&&copies[2]), "{dry:?}");
    assert!(copies.iter().all(|c| store.copy_dir(c).is_dir()), "a dry run deletes nothing");
    let r = deps::gc::gc(&store, &f.primary, &f.ctx.settings.deps, false).unwrap();
    assert_eq!(r.deleted.len(), 1, "{r:?}");
    assert!(store.copy_dir(&copies[0]).is_dir() && store.copy_dir(&copies[2]).is_dir() && store.copy_dir(&copies[3]).is_dir());
    assert!(!store.copy_dir(&copies[1]).exists());
    assert!(!store.index().copies.contains_key(&copies[1]));
    // After the days, the edited copy goes too.
    store.update_index(|i| i.copies.get_mut(&copies[3]).unwrap().last_used = now - 8 * 86_400).unwrap();
    let r = deps::gc::gc(&store, &f.primary, &f.ctx.settings.deps, false).unwrap();
    assert!(r.deleted.iter().any(|(n, _)| n == &copies[3]) && !store.copy_dir(&copies[3]).exists(), "{r:?}");
    // The worktree on the kept copy still works.
    assert_eq!(std::fs::read_to_string(trees[0].join("node_modules/pkg/lib/a.js")).unwrap(), "module.exports = 42");
    // Deleting the copy in use leaves its worktree working too.
    share::remove_tree(&store.copy_dir(&copies[0])).unwrap();
    assert_eq!(std::fs::read_to_string(trees[0].join("node_modules/pkg/lib/a.js")).unwrap(), "module.exports = 42");
    let _ = std::fs::remove_dir_all(&f.root);
}

#[test]
fn a_new_store_folder_hands_out_old_copies_drains_and_moves_them() {
    if !node_available() {
        eprintln!("skipped: no node");
        return;
    }
    let mut f = Fixture::new("move");
    let a = f.worktree("feature/a");
    let Done::Installed { copy, .. } = f.ensure(&a) else { panic!() };
    let old_dir = f.root.join("data/deps");
    // The folder changes: the old one goes into old_dirs.
    f.ctx.global.store_dir = Some(f.root.join("new-deps").display().to_string());
    f.ctx.global.old_dirs = vec![old_dir.display().to_string()];
    // A new worktree with the same lockfile still gets the old copy (no install).
    let b = f.worktree("feature/b");
    assert!(matches!(f.ensure(&b), Done::Shared { .. }));
    assert_eq!(f.runs(), 1);
    // A new lockfile is installed and stored in the new folder.
    let c = f.worktree("feature/c");
    bump_lock(&c, 9);
    let Done::Installed { copy: newer, .. } = f.ensure(&c) else { panic!() };
    let new_store = Store::new(&f.root.join("new-deps"), "local-app");
    assert!(new_store.copy_dir(&newer).is_dir());
    // "Move existing copies": the same drive, so a rename; the files stay shared.
    let old_store = Store::new(&old_dir, "local-app");
    let id_before = share::file_id(&old_store.copy_dir(&copy).join("node_modules/pkg/index.js"));
    assert_eq!(deps::gc::move_copies(&old_dir, &f.root.join("new-deps")).unwrap(), 1);
    assert_eq!(share::file_id(&new_store.copy_dir(&copy).join("node_modules/pkg/index.js")), id_before);
    assert!(new_store.index().copies.contains_key(&copy) && !old_store.index().copies.contains_key(&copy));
    // Cleanup finds the old folder empty and removes it.
    let (_, drained) = deps::gc_project("app", "local-app", &f.primary, &f.ctx.settings, &f.ctx.global, &f.ctx.data_dir, false);
    assert_eq!(drained, [old_dir.display().to_string()]);
    assert!(!old_dir.exists());
    // Every worktree still works.
    for t in [&a, &b, &c] {
        assert!(t.join("node_modules/pkg/lib/a.js").is_file());
    }
    let _ = std::fs::remove_dir_all(&f.root);
}

/// A fake npm that, like the real one, installs only the packages not already in place
/// (by their package.json version), writes its state file, and notes what it installed.
const FAKE_NPM: &str = r#"
const fs = require('fs'), path = require('path');
const lock = JSON.parse(fs.readFileSync('package-lock.json', 'utf8'));
const hidden = { lockfileVersion: 3, packages: {} };
const done = [];
fs.mkdirSync('node_modules', { recursive: true });
for (const [p, e] of Object.entries(lock.packages)) {
  if (!p) continue;
  hidden.packages[p] = e;
  const pj = path.join(p, 'package.json');
  if (fs.existsSync(pj) && JSON.parse(fs.readFileSync(pj, 'utf8')).version === e.version) continue;
  fs.mkdirSync(p, { recursive: true });
  const name = p.split('node_modules/').pop();
  const pkg = { name, version: e.version };
  if (e.hasInstallScript) pkg.scripts = { postinstall: 'node build.js' };
  fs.writeFileSync(pj, JSON.stringify(pkg));
  fs.writeFileSync(path.join(p, 'index.js'), 'module.exports = "' + name + '@' + e.version + '"');
  done.push(p);
}
fs.writeFileSync('node_modules/.package-lock.json', JSON.stringify(hidden));
fs.appendFileSync(path.join(__dirname, '..', 'installs.txt'), done.join(',') + '\n');
"#;

fn npm_lock(pkgs: &[(&str, &str, bool)]) -> String {
    let mut entries = vec![r#""": {"name": "app"}"#.to_string()];
    for (p, v, script) in pkgs {
        let name = p.rsplit("node_modules/").next().unwrap();
        let base = name.rsplit('/').next().unwrap();
        entries.push(format!(
            r#""{p}": {{"version": "{v}", "resolved": "https://registry.npmjs.org/{name}/-/{base}-{v}.tgz", "integrity": "sha512-{name}-{v}"{}}}"#,
            if *script { r#", "hasInstallScript": true"# } else { "" }
        ));
    }
    format!("{{\"lockfileVersion\": 3, \"packages\": {{{}}}}}", entries.join(", "))
}

#[test]
fn a_new_lockfile_installs_only_the_packages_the_store_has_not_got() {
    if !node_available() {
        eprintln!("skipped: no node");
        return;
    }
    let mut f = Fixture::new("pkgs");
    std::fs::write(f.primary.join("fake-npm.js"), FAKE_NPM).unwrap();
    let first = [("node_modules/a", "1.0.0", false), ("node_modules/@s/b", "2.0.0", false), ("node_modules/a/node_modules/c", "3.0.0", false), ("node_modules/native", "1.0.0", true)];
    std::fs::write(f.primary.join("package-lock.json"), npm_lock(&first)).unwrap();
    git(&f.primary, &["add", "."]).unwrap();
    git(&f.primary, &["commit", "-qm", "npm-like"]).unwrap();
    f.ctx.settings.install = Some("node fake-npm.js".into());
    let installs = |f: &Fixture| std::fs::read_to_string(f.root.join("installs.txt")).unwrap_or_default().lines().map(String::from).collect::<Vec<_>>();

    // The first install is stored, and its packages go in the catalogue.
    let a = f.worktree("feature/a");
    let Done::Installed { copy: first_copy, stored: true, .. } = f.ensure(&a) else { panic!() };
    let store = f.store();
    let cat = deps::packages::read(&store);
    assert_eq!(cat.packages.len(), 4, "{cat:?}");
    assert!(cat.copies.contains(&first_copy));
    assert!(!cat.packages["native@1.0.0"].linkable, "install scripts are never linked");
    assert_eq!(cat.packages["c@3.0.0"].copies[&first_copy], ["node_modules/a/node_modules/c"]);

    // A branch adds a package and moves another: only those, and the scripted one, are
    // installed. The rest are the stored files.
    let b = f.worktree("feature/b");
    let second = [("node_modules/a", "1.0.0", false), ("node_modules/@s/b", "2.0.0", false), ("node_modules/a/node_modules/c", "3.1.0", false), ("node_modules/native", "1.0.0", true), ("node_modules/d", "4.0.0", false)];
    std::fs::write(b.join("package-lock.json"), npm_lock(&second)).unwrap();
    let r = deps::ensure(&f.ctx, &b, Options::default(), &mut |_| {}).unwrap();
    let Done::Installed { copy: second_copy, stored: true, .. } = r[0].done.clone() else { panic!("{r:?}") };
    assert_ne!(first_copy, second_copy);
    assert!(r[0].notes.iter().any(|n| n == "linked 2 stored packages; the package manager installed 3 more"), "{:?}", r[0].notes);
    let runs = installs(&f);
    assert_eq!(runs.len(), 2);
    let mut second_run: Vec<&str> = runs[1].split(',').collect();
    second_run.sort();
    assert_eq!(second_run, ["node_modules/a/node_modules/c", "node_modules/d", "node_modules/native"]);
    for p in ["a", "@s/b", "a/node_modules/c", "d", "native"] {
        assert!(b.join("node_modules").join(p).join("index.js").is_file(), "{p}");
    }
    assert_eq!(std::fs::read_to_string(b.join("node_modules/a/node_modules/c/index.js")).unwrap(), "module.exports = \"c@3.1.0\"");
    if store.index().method == Some(share::Method::Hardlink) {
        let stored_a = store.copy_dir(&first_copy).join("node_modules/a/index.js");
        assert_eq!(share::file_id(&b.join("node_modules/a/index.js")), share::file_id(&stored_a), "linked, not installed again");
    }
    // The first copy is untouched (its c is still 3.0.0), and the catalogue has both.
    assert_eq!(std::fs::read_to_string(store.copy_dir(&first_copy).join("node_modules/a/node_modules/c/index.js")).unwrap(), "module.exports = \"c@3.0.0\"");
    assert!(store.healthy(&first_copy));
    let cat = deps::packages::read(&store);
    assert!(cat.packages.contains_key("c@3.1.0") && cat.packages.contains_key("d@4.0.0"));
    assert_eq!(cat.packages["a@1.0.0"].copies.len(), 2);

    // A package edited in place through a worktree (hard links) costs the next worktree
    // that package only: the copy's other packages are still linked, and the install is
    // stored under the copy's name again.
    if store.index().method == Some(share::Method::Hardlink) {
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(b.join("node_modules/d/index.js"), "edited").unwrap();
        assert!(!store.healthy(&second_copy));
        deps::packages::catch_up(&store, &[]).unwrap();
        let cat = deps::packages::read(&store);
        assert!(cat.edited.contains(&second_copy), "{cat:?}");
        assert!(!cat.packages.contains_key("d@4.0.0"), "the edited package isn't offered");
        assert!(cat.packages["c@3.1.0"].copies.contains_key(&second_copy), "its untouched packages are");
        let c = f.worktree("feature/c");
        std::fs::write(c.join("package-lock.json"), npm_lock(&second)).unwrap();
        let r = deps::ensure(&f.ctx, &c, Options::default(), &mut |_| {}).unwrap();
        let Done::Installed { copy, stored: true, .. } = r[0].done.clone() else { panic!("{r:?}") };
        assert_eq!(copy, second_copy);
        assert!(r[0].notes.iter().any(|n| n == "linked 3 stored packages; the package manager installed 2 more"), "{:?}", r[0].notes);
        let last = installs(&f).last().cloned().unwrap();
        let mut run: Vec<&str> = last.split(',').collect();
        run.sort();
        assert_eq!(run, ["node_modules/d", "node_modules/native"]);
        assert!(store.healthy(&second_copy));
        assert!(store.index().copies.keys().any(|k| k.starts_with(&format!("{second_copy}-edited-"))));
    }

    // --fresh installs everything, as before.
    let r = deps::ensure(&f.ctx, &b, Options { fresh: true, adopt: false }, &mut |_| {}).unwrap();
    assert!(matches!(r[0].done, Done::Installed { .. }));
    assert_eq!(installs(&f).last().unwrap().split(',').count(), 5);

    // Cleanup takes deleted copies out of the catalogue.
    deps::packages::forget(&store, &[first_copy.clone()]).unwrap();
    assert!(!deps::packages::read(&store).copies.contains(&first_copy));
    let _ = std::fs::remove_dir_all(&f.root);
}

fn linked_fixture(name: &str) -> Fixture {
    let mut f = Fixture::new(name);
    f.ctx.settings.deps.layout = DepsLayout::Link;
    f
}

#[test]
fn with_the_link_layout_a_worktree_holds_no_dependency_files_of_its_own() {
    if !node_available() {
        eprintln!("skipped: no node");
        return;
    }
    let f = linked_fixture("link");
    let store = f.store();
    // The first install is stored, then the worktree's folder becomes a link to the copy.
    let a = f.worktree("feature/a");
    let r = deps::ensure(&f.ctx, &a, Options::default(), &mut |_| {}).unwrap();
    let Done::Installed { copy, stored: true, .. } = r[0].done.clone() else { panic!("{r:?}") };
    assert!(r[0].linked, "{r:?}");
    let stored = store.copy_dir(&copy).join("node_modules");
    assert!(share::is_link(&a.join("node_modules")));
    assert_eq!(share::link_target(&a.join("node_modules")).map(|t| std::fs::canonicalize(t).unwrap()), Some(std::fs::canonicalize(&stored).unwrap()));
    assert_eq!(std::fs::read_to_string(a.join("node_modules/pkg/lib/a.js")).unwrap(), "module.exports = 42");
    // The link is the marker: nothing is written into the shared copy.
    assert!(Marker::read(&a.join("node_modules")).is_some_and(|m| m.name == copy && m.shared));
    assert!(!stored.join(".tasktrail-deps").exists());
    assert_eq!(f.ensure(&a), Done::Current { copy: copy.clone() });

    // The next worktree links to the copy: no install, no files.
    let b = f.worktree("feature/b");
    assert_eq!(f.ensure(&b), Done::Shared { copy: copy.clone(), secs: 0, files: 0 });
    assert_eq!(f.runs(), 1);
    assert!(share::is_link(&b.join("node_modules")));
    assert_eq!(store.index().copies[&copy].worktrees.len(), 2);
    assert_eq!(store.linked_users(&copy).len(), 2);

    // Removing worktrees TaskTrail's ways removes the links only.
    let t = cleanup::Target {
        repo: f.primary.clone(),
        branch: "feature/b".into(),
        worktree: Some(b.clone()),
        created: true,
        in_primary: false,
        helpers: vec![],
        destinations: vec!["main".into()],
        landed_as_copies: false,
        shared_with: vec![],
    };
    let r = cleanup::remove(&t, false, false, None);
    assert!(r.worktree && !b.exists(), "{r:?}");
    let c = f.worktree("feature/c");
    f.ensure(&c);
    deps::unlink(&c).unwrap();
    assert!(!c.join("node_modules").exists());
    git(&f.primary, &["worktree", "remove", "--force", &c.display().to_string()]).unwrap();
    for (p, size, _) in store.record(&copy).unwrap().files {
        assert_eq!(std::fs::metadata(store.copy_dir(&copy).join(&p)).unwrap().len(), size, "{p}");
    }
    assert!(store.healthy(&copy), "nothing in the copy changed");

    // A link to a copy that was deleted is replaced: the worktree gets its dependencies again.
    share::remove_tree(&store.copy_dir(&copy)).unwrap();
    let again = f.ensure(&a);
    assert!(matches!(again, Done::Installed { stored: true, .. }), "{again:?}");
    assert!(share::is_link(&a.join("node_modules")) && a.join("node_modules/pkg/index.js").is_file());
    let _ = std::fs::remove_dir_all(&f.root);
}

#[test]
fn a_worktree_with_shared_files_moves_onto_the_link() {
    if !node_available() {
        eprintln!("skipped: no node");
        return;
    }
    let mut f = Fixture::new("link-migrate");
    let a = f.worktree("feature/a");
    let Done::Installed { copy, .. } = f.ensure(&a) else { panic!() };
    assert!(!share::is_link(&a.join("node_modules")), "the files layout keeps a real folder");
    f.ctx.settings.deps.layout = DepsLayout::Link;
    assert_eq!(f.ensure(&a), Done::Shared { copy: copy.clone(), secs: 0, files: 0 });
    assert!(share::is_link(&a.join("node_modules")) && a.join("node_modules/pkg/lib/a.js").is_file());
    assert_eq!(f.ensure(&a), Done::Current { copy });
    assert_eq!(f.runs(), 1);
    let _ = std::fs::remove_dir_all(&f.root);
}

#[test]
fn moving_copies_to_a_new_store_folder_moves_the_links_too() {
    if !node_available() {
        eprintln!("skipped: no node");
        return;
    }
    let f = linked_fixture("link-move");
    let a = f.worktree("feature/a");
    let Done::Installed { copy, .. } = f.ensure(&a) else { panic!() };
    let (old_dir, new_dir) = (f.root.join("data/deps"), f.root.join("new-deps"));
    assert_eq!(deps::gc::move_copies(&old_dir, &new_dir).unwrap(), 1);
    let new_store = Store::new(&new_dir, "local-app");
    let target = share::link_target(&a.join("node_modules")).unwrap();
    assert_eq!(std::fs::canonicalize(target).unwrap(), std::fs::canonicalize(new_store.copy_dir(&copy).join("node_modules")).unwrap());
    assert!(a.join("node_modules/pkg/lib/a.js").is_file());
    let _ = std::fs::remove_dir_all(&f.root);
}

#[test]
fn an_edited_copy_with_linked_worktrees_is_not_moved_aside() {
    if !node_available() {
        eprintln!("skipped: no node");
        return;
    }
    let f = linked_fixture("link-edit");
    let a = f.worktree("feature/a");
    let Done::Installed { copy, .. } = f.ensure(&a) else { panic!() };
    // An edit through the link is an edit of the copy: it is marked changed...
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(a.join("node_modules/pkg/lib/a.js"), "module.exports = 7").unwrap();
    let store = f.store();
    assert!(!store.healthy(&copy));
    // ...but stays where the links point, and a new worktree links to it as it is.
    assert_eq!(store.retire(&copy).unwrap(), None);
    let b = f.worktree("feature/b");
    assert!(matches!(f.ensure(&b), Done::Shared { .. }));
    assert_eq!(std::fs::read_to_string(b.join("node_modules/pkg/lib/a.js")).unwrap(), "module.exports = 7");
    // `--fresh` gives the worktree its own install instead of the link back to it.
    let r = deps::ensure(&f.ctx, &b, Options { fresh: true, adopt: false }, &mut |_| {}).unwrap();
    assert!(!r[0].linked && !share::is_link(&b.join("node_modules")), "{r:?}");
    assert_eq!(std::fs::read_to_string(b.join("node_modules/pkg/lib/a.js")).unwrap(), "module.exports = 42");
    assert_eq!(std::fs::read_to_string(a.join("node_modules/pkg/lib/a.js")).unwrap(), "module.exports = 7");
    let _ = std::fs::remove_dir_all(&f.root);
}

//! Where a project's store folder is, and the checks that keep it on the project's drive
//! (PLAN-31, 31.3.2; picks 18, 20 and 21).
//!
//! The folder is chosen in this order: the project's own (`deps.store`), else the folder
//! set for its drive (`drive_dirs`), else the global "Shared dependencies folder"
//! (`<data folder>/deps` by default). Whatever is chosen must be on the drive of the
//! project's worktrees and pass a real sharing test there. TaskTrail never falls back to
//! another folder by itself.

use std::path::{Path, PathBuf};

use tasktrail_core::settings::{DepsSettings, GlobalDeps, ProjectSettings};
use tasktrail_core::share::{self, Method};
use tasktrail_core::volume::{self, Volume};

/// The disk lookups, so tests can fake drives.
pub trait Disks {
    fn volume(&self, path: &Path) -> anyhow::Result<Volume>;
    fn probe(&self, store: &Path, target: &Path) -> anyhow::Result<Method>;
}

/// The real disks.
pub struct RealDisks;

impl Disks for RealDisks {
    fn volume(&self, path: &Path) -> anyhow::Result<Volume> {
        volume::of(path)
    }

    fn probe(&self, store: &Path, target: &Path) -> anyhow::Result<Method> {
        // Don't leave folders behind that were made only for the test.
        let made: Vec<PathBuf> = [store, target].iter().filter_map(|p| highest_missing(p)).collect();
        let r = share::probe(store, target);
        if !matches!(r, Ok(Method::Clone | Method::Hardlink)) {
            for m in made {
                let _ = remove_empty_tree(&m);
            }
        }
        r
    }
}

fn highest_missing(p: &Path) -> Option<PathBuf> {
    let abs = std::path::absolute(p).ok()?;
    let mut top = None;
    for a in abs.ancestors() {
        if a.exists() {
            break;
        }
        top = Some(a.to_path_buf());
    }
    top
}

fn remove_empty_tree(p: &Path) -> std::io::Result<()> {
    for e in std::fs::read_dir(p)?.flatten() {
        if e.file_type()?.is_dir() {
            remove_empty_tree(&e.path())?;
        }
    }
    std::fs::remove_dir(p)
}

/// Which setting a project's store folder comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// The project's own `deps.store`.
    Project,
    /// The folder set for its drive.
    Drive(String),
    /// The global "Shared dependencies folder".
    Global,
    /// The default: `<data folder>/deps`.
    Default,
}

impl Source {
    pub fn label(&self) -> String {
        match self {
            Source::Project => "this project's own folder".into(),
            Source::Drive(d) => format!("the folder for {d}"),
            Source::Global => "the shared dependencies folder for all projects".into(),
            Source::Default => "the default, TaskTrail's data folder".into(),
        }
    }
}

/// What a project needs for the folder choice.
#[derive(Debug, Clone)]
pub struct Project {
    /// Its shown name, for messages.
    pub name: String,
    pub primary: PathBuf,
    /// Where its worktrees go (the folder holding them).
    pub worktrees_dir: PathBuf,
    pub deps: DepsSettings,
}

impl Project {
    pub fn new(name: &str, primary: &Path, settings: &ProjectSettings) -> Project {
        Project { name: name.into(), primary: primary.to_path_buf(), worktrees_dir: worktrees_dir(primary, settings), deps: settings.deps.clone() }
    }
}

/// The folder new worktrees go into: the parent of `setup.worktree_path` with a branch
/// filled in (`{primary}/..` by default).
pub fn worktrees_dir(primary: &Path, settings: &ProjectSettings) -> PathBuf {
    let repo = primary.file_name().and_then(|n| n.to_str()).unwrap_or("repo");
    let raw = settings.setup.worktree_path.replace("{primary}", &primary.display().to_string()).replace("{repo}", repo).replace("{branch}", "x");
    let p = normalize(Path::new(&raw));
    p.parent().map(Path::to_path_buf).unwrap_or(p)
}

fn normalize(p: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// A template in a folder setting: `{primary}`, `{repo}`; `~` for the home folder.
pub fn expand(raw: &str, primary: &Path) -> PathBuf {
    let repo = primary.file_name().and_then(|n| n.to_str()).unwrap_or("repo");
    let mut s = raw.trim().trim_matches('"').replace("{primary}", &primary.display().to_string()).replace("{repo}", repo);
    if let Some(rest) = s.strip_prefix("~/").or_else(|| s.strip_prefix("~\\")) {
        if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
            s = Path::new(&home).join(rest).display().to_string();
        }
    }
    normalize(Path::new(&s))
}

/// The default global folder.
pub fn default_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("deps")
}

/// The global folder: the setting, else `<data folder>/deps`.
pub fn global_dir(global: &GlobalDeps, data_dir: &Path) -> (PathBuf, Source) {
    match global.own_dir() {
        Some(d) => (expand(d, data_dir), Source::Global),
        None => (default_dir(data_dir), Source::Default),
    }
}

/// The project's store folder and where it comes from, without checking it.
pub fn choose(p: &Project, global: &GlobalDeps, data_dir: &Path, disks: &dyn Disks) -> (PathBuf, Source) {
    if let Some(own) = p.deps.own_store() {
        return (expand(own, &p.primary), Source::Project);
    }
    if let Ok(v) = disks.volume(&p.worktrees_dir) {
        if let Some(d) = drive_dir(global, &v) {
            return (expand(d, &p.primary), Source::Drive(v.name));
        }
    }
    global_dir(global, data_dir)
}

/// The folder set for a drive (the key is compared without case on Windows).
fn drive_dir<'a>(global: &'a GlobalDeps, v: &Volume) -> Option<&'a str> {
    global
        .drive_dirs
        .iter()
        .find(|(k, _)| same_name(k, &v.name))
        .map(|(_, d)| d.as_str())
        .map(str::trim)
        .filter(|d| !d.is_empty())
}

fn same_name(a: &str, b: &str) -> bool {
    let n = |s: &str| s.trim().trim_end_matches(['\\', '/']).to_string();
    if cfg!(windows) { n(a).eq_ignore_ascii_case(&n(b)) } else { n(a) == n(b) }
}

/// Why a store folder can't be used, with what to pick instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    pub message: String,
    /// A folder on the right drive, for a one-confirm fix.
    pub suggestion: Option<PathBuf>,
    /// The drive it should be on (for "the folder for that whole drive").
    pub drive: Option<String>,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Refused {}

/// Checks `dir` as `p`'s store folder: on the drive of its worktrees, and sharing works
/// there (a real test). Returns the method found.
pub fn check(p: &Project, dir: &Path, disks: &dyn Disks) -> Result<Method, Refused> {
    let fail = |message: String, v: Option<&Volume>| Refused {
        message,
        suggestion: v.map(|v| v.suggestion(p.worktrees_dir.as_path())),
        drive: v.map(|v| v.name.clone()),
    };
    let wt = match disks.volume(&p.worktrees_dir) {
        Ok(v) => v,
        Err(e) => return Err(fail(format!("couldn't find the drive of {}'s worktrees ({}): {e:#}", p.name, p.worktrees_dir.display()), None)),
    };
    if !dir.has_root() {
        return Err(fail(format!("{} isn't a full path; choose a folder like {}", dir.display(), wt.suggestion(&p.worktrees_dir).display()), Some(&wt)));
    }
    let sv = match disks.volume(dir) {
        Ok(v) => v,
        Err(e) => return Err(fail(format!("couldn't find the drive of {}: {e:#}", dir.display()), Some(&wt))),
    };
    if sv.id != wt.id {
        let pick = wt.suggestion(&p.worktrees_dir);
        return Err(fail(
            format!(
                "{}'s worktrees are on {}, but {} is on {}. Shared files only work on the same drive. Choose a folder on {}, for example {}.",
                p.primary.display(),
                wt.label(),
                dir.display(),
                sv.label(),
                wt.name,
                pick.display()
            ),
            Some(&wt),
        ));
    }
    match disks.probe(dir, &p.worktrees_dir) {
        Ok(m @ (Method::Clone | Method::Hardlink)) => Ok(m),
        Ok(Method::Copy) => Err(fail(
            format!("{} is on a drive that can't share files (a network drive, FAT or exFAT). Choose a folder on a local drive.", dir.display()),
            Some(&wt),
        )),
        Err(e) => Err(fail(format!("can't use {} as the shared dependencies folder: {e:#}", dir.display()), Some(&wt))),
    }
}

/// The project's checked store folder: where it is, where it comes from and the method,
/// or why none can be used (sharing then stays off for it).
pub fn resolve(p: &Project, global: &GlobalDeps, data_dir: &Path, disks: &dyn Disks) -> Result<(PathBuf, Source, Method), Refused> {
    let (dir, source) = choose(p, global, data_dir, disks);
    let m = check(p, &dir, disks).map_err(|mut r| {
        if source == Source::Default {
            r.message = format!("{} Until then {} keeps one full install per worktree.", r.message, p.name);
        }
        r
    })?;
    Ok((dir, source, m))
}

/// Checks a project's settings before they are saved: its own folder, and with sharing
/// on, the folder it would use (31.3.2 "Turning sharing on").
pub fn check_project_settings(p: &Project, global: &GlobalDeps, data_dir: &Path, disks: &dyn Disks) -> Result<(), Refused> {
    if let Some(own) = p.deps.own_store() {
        check(p, &expand(own, &p.primary), disks)?;
        return Ok(());
    }
    if p.deps.shared {
        resolve(p, global, data_dir, disks).map_err(|mut r| {
            r.message = format!("Sharing stays off for {}: {}", p.name, r.message);
            r
        })?;
    }
    Ok(())
}

/// Checks new global folders before they are saved: a folder for a drive must be on that
/// drive, and a folder (global or per drive) is refused while a project that would use it
/// is on another drive, naming those projects (picks 18 and 21).
pub fn check_global_settings(new: &GlobalDeps, old: &GlobalDeps, data_dir: &Path, projects: &[Project], disks: &dyn Disks) -> Result<(), Refused> {
    for (drive, dir) in &new.drive_dirs {
        let dir = dir.trim();
        if dir.is_empty() {
            continue;
        }
        let path = expand(dir, data_dir);
        if !path.has_root() {
            return Err(Refused { message: format!("the folder for {drive} must be a full path"), suggestion: None, drive: Some(drive.clone()) });
        }
        if let Ok(v) = disks.volume(&path) {
            if !same_name(&v.name, drive) {
                return Err(Refused {
                    message: format!("{} is on {}, not on {drive}. Choose a folder on {drive}.", path.display(), v.label()),
                    suggestion: None,
                    drive: Some(drive.clone()),
                });
            }
        }
    }
    // Only projects whose folder would change are checked: an unchanged setting never
    // refuses a save.
    let mut wrong = Vec::new();
    let mut other = None;
    for p in projects.iter().filter(|p| p.deps.shared && p.deps.own_store().is_none()) {
        let (before, _) = choose(p, old, data_dir, disks);
        let (after, _) = choose(p, new, data_dir, disks);
        if tasktrail_core::paths::same_dir(&before, &after) {
            continue;
        }
        if let Err(r) = check(p, &after, disks) {
            wrong.push(p.name.clone());
            other.get_or_insert(r);
        }
    }
    if let Some(first) = other {
        return Err(Refused {
            message: format!(
                "{} share dependencies and would use this folder, but it doesn't work for them: {} Give {} a folder on {} first (its own, or the folder for that drive).",
                wrong.join(", "),
                first.message,
                if wrong.len() == 1 { "it" } else { "them" },
                first.drive.clone().unwrap_or_else(|| "their drive".into())
            ),
            suggestion: first.suggestion,
            drive: first.drive,
        });
    }
    Ok(())
}

/// A store kept inside the project (`{primary}/.tasktrail-deps`, 31.3.12): git must never
/// see it, so `/.tasktrail-deps/` goes into `<git common dir>/info/exclude` (shared by every
/// worktree). Returns whether the store is inside the primary checkout.
pub fn exclude_from_git(primary: &Path, dir: &Path) -> bool {
    let Ok(rel) = dir.strip_prefix(primary) else { return false };
    let rel = rel.to_string_lossy().replace('\\', "/");
    if rel.is_empty() {
        return false;
    }
    let Ok(common) = tasktrail_core::proc::git(primary, &["rev-parse", "--path-format=absolute", "--git-common-dir"]) else { return true };
    let file = Path::new(common.trim()).join("info").join("exclude");
    let line = format!("/{}/", rel.trim_matches('/'));
    let text = std::fs::read_to_string(&file).unwrap_or_default();
    if !text.lines().any(|l| l.trim() == line) {
        let _ = std::fs::create_dir_all(file.parent().unwrap_or(Path::new(".")));
        let sep = if text.is_empty() || text.ends_with('\n') { "" } else { "\n" };
        let _ = std::fs::write(&file, format!("{text}{sep}# TaskTrail's shared dependencies store\n{line}\n"));
    }
    true
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// Paths starting with `C:`/`D:`/`N:` (written `/c/`, `/d/`, `/n/` here) are on those
    /// drives; `N:` can't share.
    pub struct FakeDisks;

    impl Disks for FakeDisks {
        fn volume(&self, path: &Path) -> anyhow::Result<Volume> {
            let s = path.to_string_lossy().replace('\\', "/");
            let letter = s.trim_start_matches('/').chars().next().unwrap_or('c').to_ascii_uppercase();
            Ok(Volume { id: format!("vol-{letter}"), name: format!("{letter}:"), root: PathBuf::from(format!("/{}", letter.to_ascii_lowercase())) })
        }
        fn probe(&self, store: &Path, _target: &Path) -> anyhow::Result<Method> {
            Ok(if self.volume(store)?.name == "N:" { Method::Copy } else { Method::Hardlink })
        }
    }

    fn project(name: &str, primary: &str, store: Option<&str>) -> Project {
        let mut s = ProjectSettings::default();
        s.deps.shared = true;
        s.deps.store = store.map(String::from);
        Project::new(name, Path::new(primary), &s)
    }

    #[test]
    fn the_folder_order_and_the_default() {
        let data = Path::new("/c/tasktrail/data");
        let mut g = GlobalDeps::default();
        let p = project("financfy", "/d/financfy_frontend", None);
        assert_eq!(p.worktrees_dir, PathBuf::from("/d"));
        assert_eq!(choose(&p, &g, data, &FakeDisks), (PathBuf::from("/c/tasktrail/data/deps"), Source::Default));
        g.store_dir = Some("/d/all-deps".into());
        assert_eq!(choose(&p, &g, data, &FakeDisks), (PathBuf::from("/d/all-deps"), Source::Global));
        g.drive_dirs.insert("D:".into(), "/d/.tasktrail-deps".into());
        assert_eq!(choose(&p, &g, data, &FakeDisks), (PathBuf::from("/d/.tasktrail-deps"), Source::Drive("D:".into())));
        let own = project("financfy", "/d/financfy_frontend", Some("{primary}/.tasktrail-deps"));
        assert_eq!(choose(&own, &g, data, &FakeDisks), (PathBuf::from("/d/financfy_frontend/.tasktrail-deps"), Source::Project));
    }

    #[test]
    fn a_folder_on_another_drive_is_refused_with_both_drives_and_a_suggestion() {
        let data = Path::new("/c/tasktrail/data");
        let p = project("financfy", "/d/financfy_frontend", None);
        let r = resolve(&p, &GlobalDeps::default(), data, &FakeDisks).unwrap_err();
        assert!(r.message.contains("drive D:") && r.message.contains("drive C:") && r.message.contains("Choose a folder on D:"), "{}", r.message);
        assert!(r.message.contains("keeps one full install per worktree"), "{}", r.message);
        assert_eq!(r.drive.as_deref(), Some("D:"));
        assert!(r.suggestion.is_some());
        // Turning sharing on is refused the same way; sharing off saves fine.
        let e = check_project_settings(&p, &GlobalDeps::default(), data, &FakeDisks).unwrap_err();
        assert!(e.message.starts_with("Sharing stays off for financfy"), "{}", e.message);
        let mut off = p.clone();
        off.deps.shared = false;
        assert!(check_project_settings(&off, &GlobalDeps::default(), data, &FakeDisks).is_ok());
        // A network drive can't share.
        let net = project("net", "/n/app", None);
        let e = check(&net, Path::new("/n/deps"), &FakeDisks).unwrap_err();
        assert!(e.message.contains("can't share files"), "{}", e.message);
        // A folder on the same drive passes.
        assert_eq!(check(&p, Path::new("/d/.tasktrail-deps"), &FakeDisks), Ok(Method::Hardlink));
    }

    #[test]
    fn a_global_change_is_refused_while_a_project_using_it_is_on_another_drive() {
        let data = Path::new("/d/tasktrail/data");
        let projects = vec![project("financfy", "/d/financfy_frontend", None), project("shop", "/d/shop", Some("/d/shop-deps"))];
        let old = GlobalDeps::default();
        let new = GlobalDeps { store_dir: Some("/c/deps".into()), ..GlobalDeps::default() };
        let e = check_global_settings(&new, &old, data, &projects, &FakeDisks).unwrap_err();
        assert!(e.message.starts_with("financfy share") && !e.message.contains("shop"), "{}", e.message);
        // With a folder for D:, financfy no longer uses the global one.
        let new = GlobalDeps { store_dir: Some("/c/deps".into()), drive_dirs: BTreeMap::from([("D:".into(), "/d/x".into())]), ..GlobalDeps::default() };
        assert!(check_global_settings(&new, &old, data, &projects, &FakeDisks).is_ok());
        // A folder for a drive must be on it.
        let bad = GlobalDeps { drive_dirs: BTreeMap::from([("D:".into(), "/c/x".into())]), ..GlobalDeps::default() };
        let e = check_global_settings(&bad, &old, data, &projects, &FakeDisks).unwrap_err();
        assert!(e.message.contains("not on D:"), "{}", e.message);
    }
}

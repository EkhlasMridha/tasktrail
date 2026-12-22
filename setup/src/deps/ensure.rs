//! Getting a worktree its dependencies (PLAN-31, 31.3.4 and 31.3.5): reuse a stored copy
//! when one has the worktree's key, else install in the worktree itself and store the
//! result. Safe to call any time.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use tasktrail_core::proc;
use tasktrail_core::settings::{DepsLayout, GlobalDeps, ProjectSettings, ShareMethod};
use tasktrail_core::share::{self, Method, Mirror};

use super::detect::{detect, package_json, Detected};
use super::folder::{self, Disks, Refused, Source};
use super::key::{self, KeyEnv, KeyInputs};
use super::store::{FileLock, Marker, Store, CACHES, STATE_FILES};

/// The note for a worktree on a copy whose files were edited after it was stored.
pub const EDITED_NOTE: &str = "a shared dependency file was edited; `tasktrail deps ensure --fresh` reinstalls this worktree";

/// An install may take long (native builds); the lock waits as long.
const INSTALL_LIMIT: Duration = Duration::from_secs(3600);

/// What `ensure` needs to know about the project.
#[derive(Debug, Clone)]
pub struct Ctx {
    /// The project id (the store's subfolder).
    pub repo_id: String,
    /// The shown name, for messages.
    pub name: String,
    pub primary: PathBuf,
    pub settings: ProjectSettings,
    pub global: GlobalDeps,
    pub data_dir: PathBuf,
    /// Who installs, for "waiting for TK-12's install of the same dependencies".
    pub holder: String,
    /// The worktree's branch, kept with a new copy.
    pub branch: Option<String>,
}

impl Ctx {
    pub fn project(&self) -> folder::Project {
        folder::Project::new(&self.name, &self.primary, &self.settings)
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Options {
    /// Reinstall even if the worktree's `node_modules` is current (`--fresh`).
    pub fresh: bool,
    /// A `node_modules` the setup provider installed (a script, Worktrunk's hook) is taken
    /// as the install: stored if its key is new, without installing again (31.3.13).
    pub adopt: bool,
}

/// What happened to one Node project in the worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Done {
    /// Its `node_modules` already came from the copy for its key.
    Current { copy: String },
    /// A stored copy was put in the worktree.
    Shared { copy: String, secs: u64, files: u64 },
    /// Installed in the worktree; `stored`: the result became a new copy.
    Installed { copy: String, stored: bool, secs: u64 },
    /// Not shared: the package manager shares by itself, sharing is off, or no store
    /// folder can be used. `installed`: the install ran because `node_modules` was missing.
    Own { label: String, why: String, installed: bool },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// The Node project's folder, relative to the worktree (empty: the root).
    pub rel: String,
    pub done: Done,
    /// Things the user should know (an after-link step that failed, a refused folder).
    pub notes: Vec<String>,
    /// The store folder refused, when that is why nothing is shared.
    pub refused: Option<Refused>,
    /// Worktrees on the same copy now.
    pub users: u32,
    /// The provider's own install was taken over.
    pub adopted: bool,
    /// The worktree's `node_modules` is a link to the stored copy (`deps.layout = link`).
    pub linked: bool,
    /// The package manager (`npm`, `Yarn classic`).
    pub label: String,
    /// How the files are shared with the store, when they are.
    pub method: Option<Method>,
}

impl Report {
    /// One line for the timeline and the command line.
    pub fn line(&self) -> String {
        let at = if self.rel.is_empty() { String::new() } else { format!("{}: ", self.rel) };
        match &self.done {
            Done::Current { copy } => format!("{at}dependencies are current ({copy})"),
            Done::Shared { copy, secs, .. } => format!("{at}shared stored dependencies {} ({})", short(copy), secs_text(*secs)),
            Done::Installed { copy, stored: true, secs } => format!("{at}installed dependencies for a new lockfile and stored them as {} ({})", short(copy), secs_text(*secs)),
            Done::Installed { copy, stored: false, secs } => format!("{at}installed dependencies ({}; {} was stored meanwhile)", secs_text(*secs), short(copy)),
            Done::Own { label, why, installed } => format!("{at}own install ({label}{}){}", if why.is_empty() { String::new() } else { format!(": {why}") }, if *installed { ", installed now" } else { "" }),
        }
    }
}

/// `yarn1-3f9c1a2b7d04e6f1` → `yarn1-3f9c…`.
pub fn short(copy: &str) -> String {
    match copy.split_once('-') {
        Some((pm, key)) if key.len() > 4 => format!("{pm}-{}…", &key[..4]),
        _ => copy.to_string(),
    }
}

fn secs_text(s: u64) -> String {
    if s >= 60 { format!("{} m {} s", s / 60, s % 60) } else { format!("{s} s") }
}

/// The Node projects in a worktree, relative to it (empty: the root).
pub fn node_projects(worktree: &Path, settings: &ProjectSettings) -> Vec<String> {
    super::scan::node_projects(worktree, &settings.deps)
}

/// Makes sure every Node project in `worktree` has its `node_modules`.
pub fn ensure(ctx: &Ctx, worktree: &Path, opts: Options, progress: &mut dyn FnMut(&str)) -> Result<Vec<Report>> {
    ensure_with(ctx, worktree, opts, progress, &folder::RealDisks)
}

pub fn ensure_with(ctx: &Ctx, worktree: &Path, opts: Options, progress: &mut dyn FnMut(&str), disks: &dyn Disks) -> Result<Vec<Report>> {
    let mut reports = Vec::new();
    for rel in node_projects(worktree, &ctx.settings) {
        let dir = if rel.is_empty() { worktree.to_path_buf() } else { worktree.join(&rel) };
        let Some(det) = detect(&dir) else { continue };
        let mut r = one(ctx, worktree, &det, opts, progress, disks).with_context(|| format!("dependencies of {}", dir.display()))?;
        r.rel = rel;
        r.label = det.label();
        reports.push(r);
    }
    Ok(reports)
}

fn own(det: &Detected, why: String, refused: Option<Refused>, ctx: &Ctx, progress: &mut dyn FnMut(&str)) -> Result<Report> {
    let nm = det.dir.join("node_modules");
    let mut installed = false;
    if !nm.exists() {
        progress("Installing dependencies…");
        install(ctx, det)?;
        installed = true;
    }
    Ok(Report { rel: String::new(), done: Done::Own { label: det.label(), why, installed }, notes: vec![], refused, users: 0, linked: false, adopted: false, label: String::new(), method: None })
}

fn one(ctx: &Ctx, worktree: &Path, det: &Detected, opts: Options, progress: &mut dyn FnMut(&str), disks: &dyn Disks) -> Result<Report> {
    if !det.shares() {
        let why = format!("{} shares files through its own store", det.label());
        return own(det, why, None, ctx, progress);
    }
    if !ctx.settings.deps.shared {
        return Ok(Report { rel: String::new(), done: Done::Own { label: det.label(), why: "sharing is off for this project".into(), installed: false }, notes: vec![], refused: None, users: 0, linked: false, adopted: false, label: String::new(), method: None });
    }
    let project = ctx.project();
    let (folder_dir, source, probed) = match folder::resolve(&project, &ctx.global, &ctx.data_dir, disks) {
        Ok(x) => x,
        Err(r) => return own(det, r.message.clone(), Some(r), ctx, progress),
    };
    folder::exclude_from_git(&ctx.primary, &folder_dir);
    let store = Store::new(&folder_dir, &ctx.repo_id);
    let method = match ctx.settings.deps.method {
        ShareMethod::Auto => match store.index().method {
            Some(m) if m <= probed => m,
            _ => {
                store.update_index(|i| i.method = Some(probed))?;
                probed
            }
        },
        ShareMethod::Clone => Method::Clone,
        ShareMethod::Hardlink => Method::Hardlink,
        ShareMethod::Copy => Method::Copy,
    };
    // One change at a time per worktree (the dev server start, the checks and a branch
    // move can all ask at once).
    let _tree_lock = store.tree_lock(&det.dir, &ctx.holder)?;
    let env = KeyEnv::detect(det);
    let inputs = inputs(ctx, worktree, det);
    let name = key::copy_name(det, &env, &key::key(det, &env, &inputs)?);
    let nm = det.dir.join("node_modules");
    let link = links(ctx, det);
    // A link to a copy that is gone (deleted by hand): nothing to keep.
    if share::is_link(&nm) && !nm.exists() {
        share::remove_link(&nm)?;
    }
    let mut notes = Vec::new();
    if source == Source::Default {
        tracing::debug!("{}: using the default store folder {}", ctx.name, folder_dir.display());
    }
    // A folder the setup provider installed (no marker): adopted, or replaced by the copy.
    let provider_install = !opts.fresh && opts.adopt && nm.is_dir() && !share::is_link(&nm) && Marker::read(&nm).is_none();
    // Current: the folder came from this copy, and is a link when links are wanted (a
    // worktree from before, with its own shared files, is moved onto the link below).
    let is_current = Marker::read(&nm).is_some_and(|m| m.name == name) && (!link || share::is_link(&nm) || !store.complete(&name));
    if !opts.fresh && is_current {
        store.note_use(&name, &det.dir)?;
        if Marker::read(&nm).is_some_and(|m| m.shared) && store.index().copies.get(&name).is_some_and(|e| e.changed) {
            notes.push(EDITED_NOTE.into());
        }
        return Ok(Report { rel: String::new(), done: Done::Current { copy: name.clone() }, notes, refused: None, users: store.users(&name), linked: share::is_link(&nm), adopted: false, label: String::new(), method: Some(method) });
    }
    // The worktree moves off a copy it shared: check that copy's files now, so an edit
    // made through this worktree marks it changed for everyone (31.3.6).
    if let Some(old) = Marker::read(&nm).filter(|m| m.shared && m.name != name) {
        let _ = store.healthy(&old.name);
    }
    // A linked worktree sees the copy's files as they are, so an edited copy still serves.
    let usable = |s: &Store, n: &str| if link { s.complete(n) } else { s.healthy(n) };
    if !opts.fresh && usable(&store, &name) {
        let (secs, files, linked) = materialize(ctx, &store, &name, det, method, link, progress, &mut notes)?;
        return Ok(Report { rel: String::new(), done: Done::Shared { copy: name.clone(), secs, files }, notes, refused: None, users: store.users(&name), linked, adopted: provider_install, label: String::new(), method: Some(method) });
    }
    // A store folder used before a change still hands out its healthy copies until the
    // new folder has the same key (31.3.2), when it is on the same drive.
    if !opts.fresh {
        if let Some(old) = old_store_with(ctx, &name, disks) {
            let (secs, files, linked) = materialize(ctx, &old, &name, det, method, link, progress, &mut notes)?;
            return Ok(Report { rel: String::new(), done: Done::Shared { copy: name.clone(), secs, files }, notes, refused: None, users: old.users(&name), linked, adopted: provider_install, label: String::new(), method: Some(method) });
        }
    }
    let lock_path = store.dir.join(format!("{name}.lock"));
    std::fs::create_dir_all(&store.dir).with_context(|| format!("creating {}", store.dir.display()))?;
    let lock = FileLock::acquire(&lock_path, &ctx.holder, INSTALL_LIMIT, &mut |holder| {
        progress(&format!("Waiting for {holder}'s install of the same dependencies…"));
    })?;
    if !opts.fresh && usable(&store, &name) {
        drop(lock);
        let (secs, files, linked) = materialize(ctx, &store, &name, det, method, link, progress, &mut notes)?;
        return Ok(Report { rel: String::new(), done: Done::Shared { copy: name.clone(), secs, files }, notes, refused: None, users: store.users(&name), linked, adopted: provider_install, label: String::new(), method: Some(method) });
    }
    let start = Instant::now();
    let adopted = provider_install && nm.is_dir();
    if !adopted {
        // A folder whose files are shared must never be installed into: a package manager
        // that rewrites files in place would change them in the store and other worktrees.
        if nm.exists() && (opts.fresh || Marker::read(&nm).is_some_and(|m| m.shared) || share::is_link(&nm)) {
            // Every node_modules of the project (a workspace's packages' too).
            for f in super::scan::module_folders(det).iter().rev() {
                store.trash(&det.dir.join(f));
            }
        }
        install_missing(ctx, &store, det, method, opts, progress, &mut notes)?;
    }
    // The install may have changed the lockfile.
    let name2 = key::copy_name(det, &env, &key::key(det, &env, &inputs)?);
    let secs = start.elapsed().as_secs();
    if name2 != name {
        drop(lock);
    }
    retire_edited(ctx, &store, &name2);
    if store.copy_dir(&name2).is_dir() && store.record(&name2).is_some() {
        Marker { name: name2.clone(), store: store.dir.display().to_string(), shared: false }.write(&nm)?;
        // `--fresh` keeps its own install: the copy of that name (perhaps the edited one it
        // was run to get away from) is what it would link back to.
        let linked = link && !opts.fresh && link_in_place(&store, &name2, det, &mut notes);
        let users = if linked {
            store.note_use(&name2, &det.dir)?;
            store.users(&name2)
        } else {
            0
        };
        return Ok(Report { rel: String::new(), done: Done::Installed { copy: name2, stored: false, secs }, notes, refused: None, users, linked, adopted, label: String::new(), method: None });
    }
    progress("Storing the dependencies for other worktrees…");
    let stored = store.store(&name2, &det.dir, &super::scan::module_folders(det), &mirror_opts(ctx, method, None), ctx.branch.as_deref(), &det.label())?;
    Marker { name: name2.clone(), store: store.dir.display().to_string(), shared: stored && method != Method::Copy }.write(&nm)?;
    if stored {
        store.note_use(&name2, &det.dir)?;
        // Its packages go in the catalogue, for the next lockfile's install.
        if let Err(e) = super::packages::record_copy(&store, &name2, &ctx.settings.deps.copy_paths) {
            tracing::warn!("the packages of {name2} weren't added to the catalogue: {e:#}");
        }
    }
    let linked = stored && link && link_in_place(&store, &name2, det, &mut notes);
    let users = store.users(&name2);
    Ok(Report { rel: String::new(), done: Done::Installed { copy: name2, stored, secs }, notes, refused: None, users, linked, adopted, label: String::new(), method: Some(method).filter(|_| stored) })
}

/// A fresh install for the key of an edited copy: the edited copy moves aside so the
/// install is stored under the name and later worktrees share it whole again. The
/// catalogue keeps the moved copy's untouched packages.
fn retire_edited(ctx: &Ctx, store: &Store, name: &str) {
    match store.retire(name) {
        Ok(Some(new)) => {
            let _ = super::packages::forget(store, &[name.to_string()]);
            if let Err(e) = super::packages::record_copy(store, &new, &ctx.settings.deps.copy_paths) {
                tracing::warn!("the packages of {new} weren't added to the catalogue: {e:#}");
            }
        }
        Ok(None) => {}
        Err(e) => tracing::warn!("the edited copy {name} stays: {e:#}"),
    }
}

/// An old store folder (`old_dirs`) on the worktrees' drive with a healthy copy `name`.
fn old_store_with(ctx: &Ctx, name: &str, disks: &dyn Disks) -> Option<Store> {
    let p = ctx.project();
    let wt = disks.volume(&p.worktrees_dir).ok()?;
    super::gc::old_dirs(&ctx.global, &ctx.data_dir)
        .into_iter()
        .filter(|d| disks.volume(d).is_ok_and(|v| v.id == wt.id))
        .map(|d| Store::new(&d, &ctx.repo_id))
        .find(|s| s.healthy(name))
}

fn inputs(ctx: &Ctx, worktree: &Path, det: &Detected) -> KeyInputs {
    KeyInputs { root: worktree.to_path_buf(), key_files: ctx.settings.deps.key_files.clone(), workspace_dirs: super::scan::workspace_dirs(det) }
}

/// How files go between a worktree and the store: state files and generated folders
/// copied, caches skipped (31.3.3).
pub fn mirror_opts(ctx: &Ctx, method: Method, rewrite: Option<(PathBuf, PathBuf)>) -> Mirror {
    let mut copy: Vec<String> = STATE_FILES.iter().map(|s| s.to_string()).collect();
    copy.extend(ctx.settings.deps.copy_paths.iter().cloned());
    Mirror { method, copy, skip: CACHES.iter().map(|s| s.to_string()).collect(), rewrite, ..Mirror::default() }
}

/// Puts the stored copy `name` in the worktree (31.3.5). With `link` (and a copy that is
/// one `node_modules`), the worktree's `node_modules` becomes a link to the copy's.
/// Otherwise its files are shared into a real folder: under a temporary name first,
/// renamed into place when complete. The old folder goes to the store's trash; then the
/// after-link step. Returns the seconds taken, the files shared, and whether it's a link.
#[allow(clippy::too_many_arguments)]
fn materialize(ctx: &Ctx, store: &Store, name: &str, det: &Detected, method: Method, link: bool, progress: &mut dyn FnMut(&str), notes: &mut Vec<String>) -> Result<(u64, u64, bool)> {
    let start = Instant::now();
    let record = store.record(name).context("the stored copy has no record")?;
    let copy = store.copy_dir(name);
    if link && one_folder(&record) {
        progress("Linking the stored dependencies…");
        let nm = det.dir.join("node_modules");
        store.trash(&nm);
        share::link_dir(&copy.join("node_modules"), &nm)?;
        if let Err(e) = after_link(ctx, det, progress) {
            notes.push(format!("the after-link step failed: {e:#}"));
        }
        store.note_use(name, &det.dir)?;
        return Ok((start.elapsed().as_secs(), 0, true));
    }
    progress("Sharing stored dependencies…");
    let made_from = PathBuf::from(&record.made_from);
    let mut files = 0;
    let folders = if record.folders.is_empty() { vec!["node_modules".to_string()] } else { record.folders.clone() };
    // A workspace package's node_modules from an older install that this copy hasn't.
    for f in super::scan::module_folders(det) {
        if !folders.contains(&f) {
            store.trash(&det.dir.join(&f));
        }
    }
    for f in &folders {
        let target = det.dir.join(f);
        // Built in the store's `.incoming` (the same drive), out of git's sight, and
        // renamed into place when complete: a half-made folder is never used.
        let holder = store.incoming_dir("wt");
        let tmp = holder.join("node_modules");
        std::fs::create_dir_all(&holder)?;
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let opts = mirror_opts(ctx, method, Some((made_from.clone(), det.dir.clone())));
        match share::mirror(&copy.join(f), &tmp, &opts) {
            Ok(stats) => files += stats.files(),
            Err(e) => {
                let _ = share::remove_tree(&holder);
                return Err(e);
            }
        }
        store.trash(&target);
        let moved = share::rename_retry(&tmp, &target).with_context(|| format!("moving the shared folder into {}", target.display()));
        let _ = share::remove_tree(&holder);
        moved?;
    }
    let nm = det.dir.join("node_modules");
    Marker { name: name.into(), store: store.dir.display().to_string(), shared: method != Method::Copy }.write(&nm)?;
    if let Err(e) = after_link(ctx, det, progress) {
        notes.push(format!("the after-link step failed: {e:#}"));
    }
    store.note_use(name, &det.dir)?;
    Ok((start.elapsed().as_secs(), files, false))
}

/// The worktree gets a link to the stored copy, not files of its own (`deps.layout =
/// link`). Not for a project with workspaces: its copy keeps links into the worktree it
/// was stored from, which only a copy of the files can point at this worktree.
fn links(ctx: &Ctx, det: &Detected) -> bool {
    ctx.settings.deps.layout == DepsLayout::Link && super::scan::workspace_dirs(det).is_empty()
}

/// The copy is one `node_modules` folder (no workspace packages' folders).
fn one_folder(record: &super::store::Record) -> bool {
    record.folders.is_empty() || record.folders == ["node_modules"]
}

/// After an install was stored (or its copy was there already): the worktree's own
/// folder goes, and its `node_modules` becomes a link to the copy. Returns whether it is
/// linked; when the link can't be made, the installed folder stays and a note says why.
fn link_in_place(store: &Store, name: &str, det: &Detected, notes: &mut Vec<String>) -> bool {
    if !store.record(name).is_some_and(|r| one_folder(&r)) {
        return false;
    }
    let nm = det.dir.join("node_modules");
    let target = store.copy_dir(name).join("node_modules");
    // Made in the store's `.incoming` first and swapped in, so a link that can't be made
    // leaves the installed folder alone.
    let holder = store.incoming_dir("link");
    let made = std::fs::create_dir_all(&holder).map_err(anyhow::Error::from).and_then(|()| share::link_dir(&target, &holder.join("node_modules")));
    if let Err(e) = made {
        let _ = share::remove_tree(&holder);
        notes.push(format!("node_modules stays a folder of its own: linking it to the stored copy failed ({e:#})"));
        return false;
    }
    store.trash(&nm);
    let moved = share::rename_retry(&holder.join("node_modules"), &nm);
    let _ = share::remove_tree(&holder);
    if let Err(e) = moved {
        // The folder is gone already: make the link in place.
        if let Err(e2) = share::link_dir(&target, &nm) {
            notes.push(format!("linking node_modules to the stored copy failed ({e:#}; {e2:#}): run `tasktrail deps ensure`"));
            return false;
        }
    }
    true
}

/// The after-link step (31.3.5): by default the project's `prepare` and `postinstall`
/// scripts, as a normal install runs them (husky's hooks, `prisma generate`).
fn after_link(ctx: &Ctx, det: &Detected, progress: &mut dyn FnMut(&str)) -> Result<()> {
    let step = ctx.settings.deps.after_link.trim();
    let lines: Vec<String> = match step {
        "" | "none" => vec![],
        "lifecycle" => {
            let pkg = package_json(&det.dir).unwrap_or_default();
            ["prepare", "postinstall"]
                .into_iter()
                .filter(|s| pkg.get("scripts").and_then(|x| x.get(*s)).and_then(|v| v.as_str()).is_some_and(|v| !v.trim().is_empty()))
                .map(|s| det.run_script(s))
                .collect()
        }
        custom => vec![custom.to_string()],
    };
    for line in lines {
        progress(&format!("Running {line}…"));
        let mut cmd = proc::shell(&line);
        cmd.current_dir(&det.dir);
        proc::run(cmd, Duration::from_secs(900)).with_context(|| line.clone())?;
    }
    Ok(())
}

/// The install for a lockfile no stored copy has: the packages the catalogue already
/// holds are linked in first, so the package manager installs only the missing ones
/// (it leaves the linked ones as they are). If that install fails, the linked folder
/// goes and a plain install runs, as before. `--fresh` always installs everything.
fn install_missing(ctx: &Ctx, store: &Store, det: &Detected, method: Method, opts: Options, progress: &mut dyn FnMut(&str), notes: &mut Vec<String>) -> Result<()> {
    let nm = det.dir.join("node_modules");
    let mut linked = 0;
    if !opts.fresh && !nm.exists() && method != Method::Copy {
        if let Err(e) = super::packages::catch_up(store, &ctx.settings.deps.copy_paths) {
            tracing::warn!("the package catalogue wasn't brought up to date: {e:#}");
        }
        if let Some(plan) = super::packages::plan(store, det) {
            match super::packages::link(store, det, &plan, method, progress) {
                Ok(n) => linked = n,
                Err(e) => {
                    notes.push(format!("stored packages weren't linked ({e:#}): installing everything"));
                    store.trash(&nm);
                }
            }
        }
    }
    if linked == 0 {
        progress("Installing dependencies (first time for this lockfile)…");
        return install(ctx, det);
    }
    progress(&format!("Linked {linked} stored packages; installing the missing ones…"));
    match install(ctx, det) {
        Ok(()) => {
            let new = super::packages::count_installed(&nm).saturating_sub(linked);
            notes.push(format!("linked {linked} stored packages; the package manager installed {new} more"));
            Ok(())
        }
        Err(e) => {
            notes.push(format!("the install over {linked} linked packages failed ({e:#}): installed everything instead"));
            for f in super::scan::module_folders(det).iter().rev() {
                store.trash(&det.dir.join(f));
            }
            progress("Installing dependencies (first time for this lockfile)…");
            install(ctx, det)
        }
    }
}

/// What [`ensure`] would do for one Node project, without doing it.
#[derive(Debug, Clone)]
pub enum Preview {
    /// Its `node_modules` already came from the copy for its lockfile.
    Current { copy: String },
    /// A stored copy has its lockfile: it would be shared as a whole.
    Share { copy: String },
    /// No copy has its lockfile: the catalogue's packages linked, the rest installed.
    Install { copy: String, plan: Option<super::packages::Plan> },
    /// Not shared (why).
    Own { why: String },
}

/// What [`ensure`] would do in `worktree`, for each Node project (`rel`, label, what).
/// Only the catalogue is brought up to date; nothing in the worktree changes.
pub fn preview(ctx: &Ctx, worktree: &Path) -> Result<Vec<(String, String, Preview)>> {
    let mut out = Vec::new();
    for rel in node_projects(worktree, &ctx.settings) {
        let dir = if rel.is_empty() { worktree.to_path_buf() } else { worktree.join(&rel) };
        let Some(det) = detect(&dir) else { continue };
        let what = if !det.shares() {
            Preview::Own { why: format!("{} shares files through its own store", det.label()) }
        } else if !ctx.settings.deps.shared {
            Preview::Own { why: "sharing is off for this project".into() }
        } else {
            match folder::resolve(&ctx.project(), &ctx.global, &ctx.data_dir, &folder::RealDisks) {
                Err(r) => Preview::Own { why: r.message },
                Ok((folder_dir, _, _)) => {
                    let store = Store::new(&folder_dir, &ctx.repo_id);
                    let env = KeyEnv::detect(&det);
                    let name = key::copy_name(&det, &env, &key::key(&det, &env, &inputs(ctx, worktree, &det))?);
                    if Marker::read(&det.dir.join("node_modules")).is_some_and(|m| m.name == name) {
                        Preview::Current { copy: name }
                    } else if store.healthy(&name) {
                        Preview::Share { copy: name }
                    } else {
                        let _ = super::packages::catch_up(&store, &ctx.settings.deps.copy_paths);
                        Preview::Install { copy: name, plan: super::packages::plan(&store, &det) }
                    }
                }
            }
        };
        out.push((rel, det.label(), what));
    }
    Ok(out)
}

/// The project's `install` command if set, else the locked install.
fn install(ctx: &Ctx, det: &Detected) -> Result<()> {
    let line = ctx.settings.install.as_deref().map(str::trim).filter(|l| !l.is_empty()).unwrap_or(det.locked_install()).to_string();
    let mut cmd = proc::shell(&line);
    cmd.current_dir(&det.dir);
    proc::run(cmd, INSTALL_LIMIT).with_context(|| format!("{line} failed"))?;
    Ok(())
}

/// `tasktrail deps run -- <command>` (31.3.6): changes a shared worktree's dependencies
/// without touching shared files. The worktree's `node_modules` goes to the store's trash
/// (only its own names: the stored copy keeps its files), the command runs (a full install
/// from the package manager's cache, writing only new files), and the result is stored
/// under its new key. `run` runs the command in the folder it is given.
pub fn run_change(ctx: &Ctx, worktree: &Path, cwd: &Path, run: &mut dyn FnMut(&Path) -> Result<()>, progress: &mut dyn FnMut(&str)) -> Result<Option<Report>> {
    // The Node project the command is for: the one holding `cwd`, else the root.
    let projects = node_projects(worktree, &ctx.settings);
    let rel = projects
        .iter()
        .filter(|r| {
            let d = if r.is_empty() { worktree.to_path_buf() } else { worktree.join(r) };
            cwd.starts_with(&d)
        })
        .max_by_key(|r| r.len())
        .cloned();
    let Some(det) = rel.as_ref().and_then(|r| detect(&if r.is_empty() { worktree.to_path_buf() } else { worktree.join(r) })) else {
        run(cwd)?;
        return Ok(None);
    };
    let nm = det.dir.join("node_modules");
    if !det.shares() || !ctx.settings.deps.shared {
        run(cwd)?;
        return Ok(None);
    }
    let (folder_dir, _, probed) = match folder::resolve(&ctx.project(), &ctx.global, &ctx.data_dir, &folder::RealDisks) {
        Ok(x) => x,
        Err(r) => {
            progress(&format!("Not shared: {}", r.message));
            run(cwd)?;
            return Ok(None);
        }
    };
    let store = Store::new(&folder_dir, &ctx.repo_id);
    let method = store.index().method.filter(|m| *m <= probed).unwrap_or(probed);
    let _tree_lock = store.tree_lock(&det.dir, &ctx.holder)?;
    let start = Instant::now();
    if let Some(old) = Marker::read(&nm).filter(|m| m.shared) {
        let _ = store.healthy(&old.name);
    }
    if nm.exists() && (Marker::read(&nm).is_some_and(|m| m.shared) || share::is_link(&nm)) {
        progress("Moving this worktree's shared node_modules aside (the stored copy stays as it is)…");
        for f in super::scan::module_folders(&det).iter().rev() {
            store.trash(&det.dir.join(f));
        }
    }
    run(cwd)?;
    let env = KeyEnv::detect(&det);
    let name = key::copy_name(&det, &env, &key::key(&det, &env, &inputs(ctx, worktree, &det))?);
    let secs = start.elapsed().as_secs();
    if !nm.is_dir() {
        return Ok(None);
    }
    retire_edited(ctx, &store, &name);
    if store.copy_dir(&name).is_dir() && store.record(&name).is_some() {
        Marker { name: name.clone(), store: store.dir.display().to_string(), shared: false }.write(&nm)?;
        let mut notes = vec![];
        let linked = links(ctx, &det) && link_in_place(&store, &name, &det, &mut notes);
        let users = if linked {
            store.note_use(&name, &det.dir)?;
            store.users(&name)
        } else {
            0
        };
        return Ok(Some(Report { rel: rel.unwrap_or_default(), done: Done::Installed { copy: name, stored: false, secs }, notes, refused: None, users, linked, adopted: false, label: det.label(), method: None }));
    }
    progress("Storing the new dependencies for other worktrees…");
    let stored = store.store(&name, &det.dir, &super::scan::module_folders(&det), &mirror_opts(ctx, method, None), ctx.branch.as_deref(), &det.label())?;
    Marker { name: name.clone(), store: store.dir.display().to_string(), shared: stored && method != Method::Copy }.write(&nm)?;
    if stored {
        store.note_use(&name, &det.dir)?;
        if let Err(e) = super::packages::record_copy(&store, &name, &ctx.settings.deps.copy_paths) {
            tracing::warn!("the packages of {name} weren't added to the catalogue: {e:#}");
        }
    }
    let mut notes = vec![];
    let linked = stored && links(ctx, &det) && link_in_place(&store, &name, &det, &mut notes);
    let users = store.users(&name);
    Ok(Some(Report { rel: rel.unwrap_or_default(), done: Done::Installed { copy: name, stored, secs }, notes, refused: None, users, linked, adopted: false, label: det.label(), method: Some(method).filter(|_| stored) }))
}

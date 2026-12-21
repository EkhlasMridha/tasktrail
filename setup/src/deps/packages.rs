//! The package catalogue: installing only the packages the store hasn't got.
//!
//! `packages.json` in a project's store lists every package its stored copies hold: name,
//! version, what makes two installs of it the same (the tarball URL for Yarn, the
//! integrity for npm), whether it may be linked, and where it sits in which copy.
//!
//! ```text
//! <store folder>/<repo-id>/
//!   packages.json       { "packages": { "ms@2.1.2": { "id": "...", "copies": {
//!                           "yarn1-3f9c...": ["node_modules/debug/node_modules/ms"] } } } }
//! ```
//!
//! When a worktree needs an install (no stored copy for its exact lockfile), the
//! lockfile is compared with the catalogue. The packages already stored are linked into a
//! new `node_modules` first, and the package manager then installs only what is missing.
//! It leaves the linked packages as they are (same files, sizes and times as its cache).
//!
//! Only packages whose place is certain are linked, so the package manager never finds
//! a different package where it expects its own:
//! - npm (lockfile v2 or v3): the lockfile gives every package's place.
//! - Yarn classic: a package with one version in `yarn.lock` always goes to the top
//!   `node_modules`. Packages with several versions are left to Yarn.
//!
//! Packages with install scripts, a `binding.gyp` or links inside are never linked: their
//! files are built in place. Workspaces, Yarn 2+, pnpm and Bun install as before.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tasktrail_core::share::{self, Method, Mirror};
use tasktrail_core::store::write_atomic;

use super::detect::{package_json, Detected, Pm};
use super::store::{changed_files, now, FileLock, Store};

/// The catalogue's file in a project's store.
pub const FILE: &str = "packages.json";

/// One package the store holds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Package {
    pub name: String,
    pub version: String,
    /// What makes two installs of it the same: the tarball URL (Yarn) or the integrity (npm).
    pub id: String,
    /// May be linked into a worktree before an install: no install scripts, no
    /// `binding.gyp`, no links inside.
    pub linkable: bool,
    /// Its own files (without its nested `node_modules`).
    pub files: u64,
    pub size: u64,
    /// The stored copies that hold it, and where (from the copy's folder).
    pub copies: BTreeMap<String, Vec<String>>,
    /// When it was last linked into a worktree.
    pub last_used: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Catalogue {
    pub format: u32,
    /// `name@version` → the package.
    pub packages: BTreeMap<String, Package>,
    /// The copies already read into it.
    pub copies: BTreeSet<String>,
    /// Copies read in after a file in them was edited: only their untouched packages are
    /// listed.
    pub edited: BTreeSet<String>,
}

fn file(store: &Store) -> PathBuf {
    store.dir.join(FILE)
}

/// The project's catalogue (empty when there is none yet).
pub fn read(store: &Store) -> Catalogue {
    std::fs::read(file(store)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// Changes the catalogue under its lock (a Worktrunk hook's `tasktrail deps ensure` and
/// the daemon may both write it).
fn update<T>(store: &Store, f: impl FnOnce(&mut Catalogue) -> T) -> Result<T> {
    std::fs::create_dir_all(&store.dir).with_context(|| format!("creating {}", store.dir.display()))?;
    let _lock = FileLock::acquire(&store.dir.join(format!("{FILE}.lock")), "packages", Duration::from_secs(60), &mut |_| {})?;
    let mut cat = read(store);
    cat.format = 1;
    let out = f(&mut cat);
    write_atomic(&file(store), &serde_json::to_vec_pretty(&cat)?)?;
    Ok(out)
}

/// `name@version`.
pub fn key(name: &str, version: &str) -> String {
    format!("{name}@{version}")
}

// ---------------------------------------------------------------------------------------
// Reading stored copies into the catalogue

/// A package found in a stored copy.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Found {
    path: String,
    name: String,
    version: String,
    id: String,
    linkable: bool,
    files: u64,
    size: u64,
}

/// Reads the copy `copy` into the catalogue (its packages, and where they sit). In a
/// copy with edited files only the packages whose own files are untouched are listed, so
/// one edited package never costs the next worktree a full install.
pub fn record_copy(store: &Store, copy: &str, copy_paths: &[String]) -> Result<usize> {
    let edited = edited_files(store, copy).unwrap_or_default();
    let found: Vec<Found> = scan_copy(store, copy, copy_paths).into_iter().filter(|f| !touched(&f.path, &edited)).collect();
    let n = found.len();
    update(store, |cat| {
        add(cat, copy, found);
        if edited.is_empty() {
            cat.edited.remove(copy);
        } else {
            cat.edited.insert(copy.to_string());
        }
    })?;
    Ok(n)
}

/// The files of a stored copy that differ from its record (paths from the copy's folder);
/// None when it has no record.
fn edited_files(store: &Store, copy: &str) -> Option<Vec<String>> {
    let record = store.record(copy)?;
    Some(changed_files(&store.copy_dir(copy), &record))
}

/// One of the package at `path`'s own files (not its nested packages') is in `edited`.
pub fn touched(path: &str, edited: &[String]) -> bool {
    let prefix = format!("{path}/");
    edited.iter().any(|e| e.strip_prefix(&prefix).is_some_and(|rest| !rest.starts_with("node_modules/")))
}

fn add(cat: &mut Catalogue, copy: &str, found: Vec<Found>) {
    for f in found {
        let p = cat.packages.entry(key(&f.name, &f.version)).or_default();
        if p.id.is_empty() {
            *p = Package { name: f.name, version: f.version, id: f.id, linkable: f.linkable, files: f.files, size: f.size, copies: BTreeMap::new(), last_used: 0 };
        } else if p.id != f.id {
            // Another package under the same name and version (another registry): not
            // the same files, so this one isn't offered.
            continue;
        }
        // A package that isn't linkable in one copy isn't in any.
        p.linkable &= f.linkable;
        let at = p.copies.entry(copy.to_string()).or_default();
        if !at.contains(&f.path) {
            at.push(f.path);
        }
    }
    cat.copies.insert(copy.to_string());
}

/// Takes the copies in `gone` out of the catalogue; packages no copy holds any more go.
pub fn forget(store: &Store, gone: &[String]) -> Result<()> {
    if gone.is_empty() || !file(store).exists() {
        return Ok(());
    }
    update(store, |cat| remove(cat, gone))
}

fn remove(cat: &mut Catalogue, gone: &[String]) {
    for p in cat.packages.values_mut() {
        for g in gone {
            p.copies.remove(g);
        }
    }
    cat.packages.retain(|_, p| !p.copies.is_empty());
    for g in gone {
        cat.copies.remove(g);
        cat.edited.remove(g);
    }
}

/// Brings the catalogue up to date with the store: copies stored before it existed (or by
/// an older TaskTrail) are read in, deleted ones taken out, and a copy found edited since
/// it was read is read again without its edited packages.
pub fn catch_up(store: &Store, copy_paths: &[String]) -> Result<()> {
    let index = store.index();
    let cat = read(store);
    let usable = |name: &str| index.copies.contains_key(name) && store.copy_dir(name).is_dir();
    let stale = |name: &str| index.copies.get(name).is_some_and(|e| e.changed) && !cat.edited.contains(name);
    let gone: Vec<String> = cat.copies.iter().filter(|c| !usable(c) || stale(c)).cloned().collect();
    forget(store, &gone)?;
    for name in index.copies.keys().filter(|c| usable(c) && (!cat.copies.contains(*c) || stale(c))) {
        record_copy(store, name, copy_paths)?;
    }
    Ok(())
}

/// The packages in a stored copy (its top `node_modules`; a workspace's copy is skipped).
fn scan_copy(store: &Store, copy: &str, copy_paths: &[String]) -> Vec<Found> {
    let Some(record) = store.record(copy) else { return vec![] };
    if !(record.folders.is_empty() || record.folders == ["node_modules"]) {
        return vec![];
    }
    let nm = store.copy_dir(copy).join("node_modules");
    let ids = Ids::read(&nm);
    let mut out = Vec::new();
    walk(&nm, "node_modules", &ids, copy_paths, &mut out);
    out
}

/// What identifies each installed package, from the package manager's own state file in
/// the copy: `.yarn-integrity` (each lockfile entry's tarball URL) or npm's
/// `node_modules/.package-lock.json` (each place's integrity).
enum Ids {
    Yarn(HashMap<String, Vec<String>>),
    Npm(HashMap<String, String>),
    None,
}

impl Ids {
    fn read(nm: &Path) -> Ids {
        let json = |f: &str| std::fs::read(nm.join(f)).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok());
        if let Some(v) = json(".yarn-integrity") {
            let mut urls: HashMap<String, Vec<String>> = HashMap::new();
            if let Some(entries) = v.get("lockfileEntries").and_then(|e| e.as_object()) {
                for (pattern, url) in entries {
                    if let (Some((name, _)), Some(url)) = (split_pattern(pattern), url.as_str()) {
                        urls.entry(name.to_string()).or_default().push(strip_fragment(url).to_string());
                    }
                }
            }
            return Ids::Yarn(urls);
        }
        if let Some(v) = json(".package-lock.json") {
            let mut map = HashMap::new();
            if let Some(pkgs) = v.get("packages").and_then(|p| p.as_object()) {
                for (path, e) in pkgs {
                    if let Some(i) = e.get("integrity").and_then(|i| i.as_str()) {
                        map.insert(path.clone(), i.to_string());
                    }
                }
            }
            return Ids::Npm(map);
        }
        Ids::None
    }

    fn of(&self, path: &str, name: &str, version: &str) -> Option<String> {
        match self {
            Ids::Yarn(urls) => urls.get(name)?.iter().find(|u| tarball_of(u, name, version)).cloned(),
            Ids::Npm(map) => map.get(path).cloned(),
            Ids::None => None,
        }
    }
}

/// Reads the packages in the `node_modules` folder `dir` (at `rel` in the copy).
fn walk(dir: &Path, rel: &str, ids: &Ids, copy_paths: &[String], out: &mut Vec<Found>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with('.') || !e.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        if name.starts_with('@') {
            let Ok(scoped) = std::fs::read_dir(e.path()) else { continue };
            for s in scoped.flatten() {
                if s.file_type().is_ok_and(|t| t.is_dir()) {
                    let sub = s.file_name().to_string_lossy().to_string();
                    visit(&s.path(), &format!("{rel}/{name}/{sub}"), ids, copy_paths, out);
                }
            }
        } else {
            visit(&e.path(), &format!("{rel}/{name}"), ids, copy_paths, out);
        }
    }
}

fn visit(dir: &Path, rel: &str, ids: &Ids, copy_paths: &[String], out: &mut Vec<Found>) {
    let in_nm = rel.strip_prefix("node_modules/").unwrap_or(rel);
    if copy_paths.iter().map(|c| c.trim_matches('/')).any(|c| !c.is_empty() && (in_nm == c || in_nm.starts_with(&format!("{c}/")))) {
        return;
    }
    if let Some(pkg) = package_json(dir) {
        let name = pkg.get("name").and_then(|v| v.as_str()).unwrap_or_default();
        let version = pkg.get("version").and_then(|v| v.as_str()).unwrap_or_default();
        let folder = rel.rsplit_once("node_modules/").map(|(_, n)| n).unwrap_or_default();
        // An alias (`"x": "npm:y@1"`) sits under another name than its own: skipped.
        if !name.is_empty() && !version.is_empty() && name == folder {
            if let Some(id) = ids.of(rel, name, version) {
                let (files, size, links) = own_files(dir);
                let linkable = !has_install_scripts(&pkg) && !dir.join("binding.gyp").exists() && !links;
                out.push(Found { path: rel.to_string(), name: name.into(), version: version.into(), id, linkable, files, size });
            }
        }
    }
    let nested = dir.join("node_modules");
    if nested.is_dir() {
        walk(&nested, &format!("{rel}/node_modules"), ids, copy_paths, out);
    }
}

/// `preinstall`, `install` or `postinstall`: the package builds files in its folder.
fn has_install_scripts(pkg: &Value) -> bool {
    ["preinstall", "install", "postinstall"]
        .iter()
        .any(|s| pkg.get("scripts").and_then(|x| x.get(*s)).and_then(|v| v.as_str()).is_some_and(|v| !v.trim().is_empty()))
}

/// A package folder's own files (not its nested `node_modules`): count, bytes, and
/// whether it holds any link.
fn own_files(dir: &Path) -> (u64, u64, bool) {
    let (mut files, mut size, mut links) = (0, 0, false);
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else { continue };
        for e in entries.flatten() {
            let Ok(t) = e.file_type() else { continue };
            if t.is_symlink() {
                links = true;
            } else if t.is_dir() {
                if !(d == dir && e.file_name() == "node_modules") {
                    stack.push(e.path());
                }
            } else {
                files += 1;
                size += e.metadata().map(|m| m.len()).unwrap_or(0);
            }
        }
    }
    (files, size, links)
}

// ---------------------------------------------------------------------------------------
// What a worktree's lockfile wants

/// A package the lockfile places for certain, with what identifies it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Want {
    /// Its place, from the Node project's folder (`node_modules/a`).
    pub path: String,
    pub name: String,
    pub version: String,
    pub id: String,
}

/// What the lockfile asks for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Wanted {
    /// The packages whose place is certain (only these can be linked).
    pub certain: Vec<Want>,
    /// Every package the lockfile lists (`name@version`), for the summary.
    pub all: BTreeSet<String>,
}

/// The project's lockfile read for the catalogue, or None when this project installs as
/// before (workspaces, Yarn 2+, pnpm, Bun, an npm lockfile older than v2).
pub fn wanted(det: &Detected) -> Option<Wanted> {
    if det.workspaces || det.berry {
        return None;
    }
    let text = std::fs::read_to_string(&det.lockfile).ok()?;
    let root = package_json(&det.dir).and_then(|p| p.get("name").and_then(|n| n.as_str()).map(String::from)).unwrap_or_default();
    let mut w = match det.pm {
        Pm::Yarn => yarn_wanted(&text)?,
        Pm::Npm => npm_wanted(&text)?,
        Pm::Pnpm | Pm::Bun => return None,
    };
    w.certain.retain(|x| x.name != root);
    Some(w)
}

/// A registry tarball (not git, a file, a link or a workspace).
fn registry_tarball(url: &str) -> bool {
    (url.starts_with("https://") || url.starts_with("http://")) && strip_fragment(url).ends_with(".tgz")
}

fn strip_fragment(url: &str) -> &str {
    url.split('#').next().unwrap_or(url)
}

/// The URL is the registry tarball of `name@version` (`.../ms/-/ms-2.1.2.tgz`).
fn tarball_of(url: &str, name: &str, version: &str) -> bool {
    let base = name.rsplit('/').next().unwrap_or(name);
    strip_fragment(url).ends_with(&format!("/-/{base}-{version}.tgz"))
}

/// `"@babel/core@^7.0.0"` → (`@babel/core`, `^7.0.0`).
fn split_pattern(p: &str) -> Option<(&str, &str)> {
    let p = p.trim().trim_matches('"');
    let at = if let Some(rest) = p.strip_prefix('@') { rest.find('@')? + 1 } else { p.find('@')? };
    Some((&p[..at], &p[at + 1..]))
}

fn unquote(s: &str) -> &str {
    s.trim().trim_matches('"')
}

/// `yarn.lock` (v1): every entry; the names with one version (and one tarball) are certain
/// to sit in the top `node_modules`.
fn yarn_wanted(text: &str) -> Option<Wanted> {
    struct Entry {
        names: Vec<String>,
        alias: bool,
        version: String,
        resolved: String,
    }
    let mut entries: Vec<Entry> = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        if !line.starts_with(' ') {
            let head = line.trim_end().strip_suffix(':')?;
            let mut names = Vec::new();
            let mut alias = false;
            for pattern in head.split(", ") {
                let (name, range) = split_pattern(pattern)?;
                alias |= range.starts_with("npm:");
                names.push(name.to_string());
            }
            entries.push(Entry { names, alias, version: String::new(), resolved: String::new() });
            continue;
        }
        // Only the entry's own fields (two spaces in), not its dependencies' lines.
        if line.starts_with("    ") {
            continue;
        }
        let Some(e) = entries.last_mut() else { continue };
        let field = line.trim();
        if let Some(v) = field.strip_prefix("version ") {
            e.version = unquote(v).to_string();
        } else if let Some(v) = field.strip_prefix("resolved ") {
            e.resolved = unquote(v).to_string();
        }
    }
    let mut versions: BTreeMap<String, BTreeSet<(String, String)>> = BTreeMap::new();
    let mut unsure: BTreeSet<String> = BTreeSet::new();
    let mut all = BTreeSet::new();
    for e in &entries {
        let names: BTreeSet<&String> = e.names.iter().collect();
        for name in names {
            all.insert(key(name, &e.version));
            if e.alias || !registry_tarball(&e.resolved) || !tarball_of(&e.resolved, name, &e.version) {
                unsure.insert(name.clone());
            }
            versions.entry(name.clone()).or_default().insert((e.version.clone(), strip_fragment(&e.resolved).to_string()));
        }
    }
    let certain = versions
        .into_iter()
        .filter(|(name, v)| v.len() == 1 && !unsure.contains(name))
        .map(|(name, v)| {
            let (version, id) = v.into_iter().next().unwrap_or_default();
            Want { path: format!("node_modules/{name}"), name, version, id }
        })
        .collect();
    Some(Wanted { certain, all })
}

/// `package-lock.json` (v2, v3): every package's place is in the lockfile.
fn npm_wanted(text: &str) -> Option<Wanted> {
    let v: Value = serde_json::from_str(text).ok()?;
    if v.get("lockfileVersion").and_then(|l| l.as_u64()).unwrap_or(1) < 2 {
        return None;
    }
    let pkgs = v.get("packages")?.as_object()?;
    let mut w = Wanted::default();
    for (path, e) in pkgs {
        let Some((_, folder)) = path.rsplit_once("node_modules/") else { continue };
        let version = e.get("version").and_then(|x| x.as_str()).unwrap_or_default();
        if version.is_empty() {
            continue;
        }
        let name = e.get("name").and_then(|x| x.as_str()).unwrap_or(folder);
        w.all.insert(key(name, version));
        let flag = |f: &str| e.get(f).and_then(|x| x.as_bool()).unwrap_or(false);
        let resolved = e.get("resolved").and_then(|x| x.as_str()).unwrap_or_default();
        let integrity = e.get("integrity").and_then(|x| x.as_str()).unwrap_or_default();
        if name != folder || flag("link") || flag("inBundle") || flag("hasInstallScript") || !registry_tarball(resolved) || integrity.is_empty() || !path.starts_with("node_modules/") {
            continue;
        }
        w.certain.push(Want { path: path.clone(), name: name.into(), version: version.into(), id: integrity.into() });
    }
    Some(w)
}

// ---------------------------------------------------------------------------------------
// The plan, and linking

/// What an install in a worktree would take from the store.
#[derive(Debug, Clone, Default)]
pub struct Plan {
    /// Packages to link: where they go, and the stored folder they come from.
    pub link: Vec<(Want, PathBuf)>,
    /// Every package the lockfile lists.
    pub total: usize,
    /// Packages the package manager installs (`name@version`), sorted.
    pub install: Vec<String>,
}

impl Plan {
    pub fn summary(&self) -> String {
        format!(
            "{} of the {} packages in the lockfile are stored already and would be linked; the package manager installs the rest (it skips optional packages for other systems)",
            self.link.len(),
            self.total
        )
    }
}

/// How many packages a `node_modules` folder holds (nested ones too).
pub fn count_installed(nm: &Path) -> usize {
    let mut n = 0;
    let mut stack = vec![nm.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || !e.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let pkgs: Vec<PathBuf> = if name.starts_with('@') {
                std::fs::read_dir(e.path()).map(|d| d.flatten().filter(|s| s.file_type().is_ok_and(|t| t.is_dir())).map(|s| s.path()).collect()).unwrap_or_default()
            } else {
                vec![e.path()]
            };
            for p in pkgs {
                if p.join("package.json").is_file() {
                    n += 1;
                }
                let nested = p.join("node_modules");
                if nested.is_dir() {
                    stack.push(nested);
                }
            }
        }
    }
    n
}

/// Compares the worktree's lockfile with the catalogue. None when the project installs
/// as before (see [`wanted`]).
pub fn plan(store: &Store, det: &Detected) -> Option<Plan> {
    let wanted = wanted(det)?;
    let cat = read(store);
    let index = store.index();
    // Untouched copies first, then the newest: the most likely to stay. An edited copy
    // still gives the packages whose own files nobody edited.
    let mut order: Vec<(&String, bool, u64)> = index.copies.iter().map(|(n, e)| (n, e.changed, e.last_used)).collect();
    order.sort_by(|a, b| a.1.cmp(&b.1).then(b.2.cmp(&a.2)).then(a.0.cmp(b.0)));
    let mut edited: HashMap<String, Option<Vec<String>>> = HashMap::new();
    let mut link: Vec<(Want, PathBuf)> = Vec::new();
    for w in wanted.certain {
        let Some(p) = cat.packages.get(&key(&w.name, &w.version)) else { continue };
        if !p.linkable || p.id != w.id {
            continue;
        }
        let source = order.iter().find_map(|(copy, _, _)| {
            let paths = p.copies.get(*copy)?;
            let changed = edited.entry((*copy).clone()).or_insert_with(|| edited_files(store, copy)).as_ref()?;
            paths.iter().filter(|rel| !touched(rel, changed)).map(|rel| store.copy_dir(copy).join(rel)).find(|d| d.join("package.json").is_file())
        });
        if let Some(src) = source {
            link.push((w, src));
        }
    }
    // A nested package only with every package above it (npm): never a folder without its
    // package.json above a linked one.
    link.sort_by(|a, b| a.0.path.cmp(&b.0.path));
    let mut placed: BTreeSet<String> = BTreeSet::new();
    link.retain(|(w, _)| {
        let ok = ancestors(&w.path).iter().all(|a| placed.contains(a));
        if ok {
            placed.insert(w.path.clone());
        }
        ok
    });
    let linked: BTreeSet<String> = link.iter().map(|(w, _)| key(&w.name, &w.version)).collect();
    let install: Vec<String> = wanted.all.iter().filter(|k| !linked.contains(*k)).cloned().collect();
    Some(Plan { total: wanted.all.len(), install, link })
}

/// The package places above `path` (`node_modules/a/node_modules/b` → `node_modules/a`).
fn ancestors(path: &str) -> Vec<String> {
    path.match_indices("/node_modules/").map(|(i, _)| path[..i].to_string()).collect()
}

/// Puts the stored packages of `plan` in the worktree as a new `node_modules` (which must
/// not exist yet), built in the store's `.incoming` and renamed into place. Returns how
/// many packages were linked.
pub fn link(store: &Store, det: &Detected, plan: &Plan, method: Method, progress: &mut dyn FnMut(&str)) -> Result<usize> {
    let nm = det.dir.join("node_modules");
    if plan.link.is_empty() || nm.exists() || share::is_link(&nm) {
        return Ok(0);
    }
    progress(&format!("Linking {} stored packages…", plan.link.len()));
    let holder = store.incoming_dir("pkgs");
    let tmp = holder.join("node_modules");
    let parts: Vec<(PathBuf, PathBuf)> = plan
        .link
        .iter()
        .map(|(w, src)| (src.clone(), holder.join(&w.path)))
        .collect();
    // Each package's own files: its nested packages have places of their own.
    let opts = Mirror { method, skip: vec!["node_modules".into()], ..Mirror::default() };
    let built = std::fs::create_dir_all(&tmp).map_err(anyhow::Error::from).and_then(|()| share::mirror_parts(&parts, &opts));
    if let Err(e) = built {
        let _ = share::remove_tree(&holder);
        return Err(e).context("linking stored packages");
    }
    let moved = share::rename_retry(&tmp, &nm).with_context(|| format!("moving the linked packages into {}", nm.display()));
    let _ = share::remove_tree(&holder);
    moved?;
    let used: BTreeSet<String> = plan.link.iter().map(|(w, _)| key(&w.name, &w.version)).collect();
    let _ = update(store, |cat| {
        let t = now();
        for k in &used {
            if let Some(p) = cat.packages.get_mut(k) {
                p.last_used = t;
            }
        }
    });
    Ok(plan.link.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    const YARN_LOCK: &str = r#"# THIS IS AN AUTOGENERATED FILE. DO NOT EDIT THIS FILE DIRECTLY.
# yarn lockfile v1


"@babel/code-frame@^7.0.0", "@babel/code-frame@^7.22.13":
  version "7.24.2"
  resolved "https://registry.npmjs.org/@babel/code-frame/-/code-frame-7.24.2.tgz"
  integrity sha512-abc
  dependencies:
    "@babel/highlight" "^7.24.2"

debug@4.3.4:
  version "4.3.4"
  resolved "https://registry.yarnpkg.com/debug/-/debug-4.3.4.tgz#1319f6579357f2338d3337d2cdd4914bb5dcc865"
  dependencies:
    ms "2.1.2"

ms@2.0.0:
  version "2.0.0"
  resolved "https://registry.yarnpkg.com/ms/-/ms-2.0.0.tgz#5608aeadfc00be6c2901df5f9861788de0d597c8"

ms@2.1.2:
  version "2.1.2"
  resolved "https://registry.yarnpkg.com/ms/-/ms-2.1.2.tgz#d09d1f357b443f493382a8eb3ccd183872ae6009"

local@file:../local:
  version "1.0.0"

str@npm:string-width@^4:
  version "4.2.3"
  resolved "https://registry.yarnpkg.com/string-width/-/string-width-4.2.3.tgz"
"#;

    #[test]
    fn yarn_names_with_one_version_are_certain() {
        let w = yarn_wanted(YARN_LOCK).unwrap();
        let certain: Vec<&str> = w.certain.iter().map(|x| x.path.as_str()).collect();
        assert_eq!(certain, ["node_modules/@babel/code-frame", "node_modules/debug"]);
        assert_eq!(w.certain[1].id, "https://registry.yarnpkg.com/debug/-/debug-4.3.4.tgz", "the URL without its hash");
        assert!(w.all.contains("ms@2.0.0") && w.all.contains("ms@2.1.2") && w.all.contains("local@1.0.0"));
        assert_eq!(w.all.len(), 6);
    }

    #[test]
    fn npm_places_come_from_the_lockfile() {
        let lock = r#"{"lockfileVersion":3,"packages":{
            "":{"name":"app"},
            "node_modules/a":{"version":"1.0.0","resolved":"https://registry.npmjs.org/a/-/a-1.0.0.tgz","integrity":"sha512-a"},
            "node_modules/a/node_modules/b":{"version":"2.0.0","resolved":"https://registry.npmjs.org/b/-/b-2.0.0.tgz","integrity":"sha512-b"},
            "node_modules/c":{"version":"1.0.0","resolved":"https://registry.npmjs.org/c/-/c-1.0.0.tgz","integrity":"sha512-c","hasInstallScript":true},
            "node_modules/d":{"version":"1.0.0","name":"e","resolved":"https://registry.npmjs.org/e/-/e-1.0.0.tgz","integrity":"sha512-e"},
            "node_modules/f":{"resolved":"packages/f","link":true}
        }}"#;
        let w = npm_wanted(lock).unwrap();
        let certain: Vec<&str> = w.certain.iter().map(|x| x.path.as_str()).collect();
        assert_eq!(certain, ["node_modules/a", "node_modules/a/node_modules/b"]);
        assert_eq!(w.all.len(), 4);
        assert!(npm_wanted(r#"{"lockfileVersion":1,"dependencies":{}}"#).is_none());
    }

    #[test]
    fn patterns_tarballs_and_ancestors() {
        assert_eq!(split_pattern("\"@s/x@^1\""), Some(("@s/x", "^1")));
        assert_eq!(split_pattern("ms@2.1.2"), Some(("ms", "2.1.2")));
        assert!(tarball_of("https://r.org/@s/x/-/x-1.2.3.tgz#abc", "@s/x", "1.2.3"));
        assert!(!tarball_of("https://r.org/x/-/x-1.2.30.tgz", "x", "1.2.3"));
        assert_eq!(ancestors("node_modules/@s/a/node_modules/b/node_modules/c"), ["node_modules/@s/a", "node_modules/@s/a/node_modules/b"]);
    }

    #[test]
    fn copies_are_added_and_forgotten() {
        let f = |copy_path: &str, id: &str, linkable| Found { path: copy_path.into(), name: "ms".into(), version: "2.1.2".into(), id: id.into(), linkable, files: 3, size: 10 };
        let mut cat = Catalogue::default();
        add(&mut cat, "c1", vec![f("node_modules/ms", "u", true)]);
        add(&mut cat, "c2", vec![f("node_modules/debug/node_modules/ms", "u", true), f("node_modules/x/node_modules/ms", "other", true)]);
        let p = &cat.packages["ms@2.1.2"];
        assert_eq!(p.copies.len(), 2);
        assert_eq!(p.copies["c2"], ["node_modules/debug/node_modules/ms"], "another id under the same name isn't taken");
        add(&mut cat, "c3", vec![f("node_modules/ms", "u", false)]);
        assert!(!cat.packages["ms@2.1.2"].linkable);
        remove(&mut cat, &["c1".into(), "c2".into(), "c3".into()]);
        assert!(cat.packages.is_empty() && cat.copies.is_empty());
    }
}

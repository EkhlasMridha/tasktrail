//! `tasktrail deps ...`: shared dependencies from the shell (PLAN-31, 31.3.15). These work
//! on the files directly, so a Worktrunk hook can run `tasktrail deps ensure .`.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use tasktrail_core::model::ProjectMeta;
use tasktrail_core::repo;
use tasktrail_core::store::Store as DataStore;
use tasktrail_setup::deps::folder::{self, RealDisks};
use tasktrail_setup::deps::store::Store;
use tasktrail_setup::deps::{self, Ctx, Options};

/// The project a folder belongs to, and the checkout the folder is in.
fn project_of(path: &Path) -> Result<(DataStore, ProjectMeta, repo::RepoInfo)> {
    let info = repo::discover(path)?;
    let data = DataStore::open_default();
    let meta = data.load_meta(&info.id).with_context(|| format!("{} isn't a TaskTrail project yet: run `tasktrail init` in it", info.primary.display()))?;
    Ok((data, meta, info))
}

fn ctx_for(data: &DataStore, meta: &ProjectMeta, checkout: &Path) -> Ctx {
    let branch = tasktrail_core::proc::git(checkout, &["rev-parse", "--abbrev-ref", "HEAD"]).ok().map(|b| b.trim().to_string()).filter(|b| b != "HEAD");
    Ctx {
        repo_id: meta.id.clone(),
        name: meta.name.clone(),
        primary: PathBuf::from(&meta.repo_path),
        settings: meta.settings.clone(),
        global: data.global_settings().deps,
        data_dir: data.data_dir().to_path_buf(),
        holder: std::env::var("TASKTRAIL_CARD").ok().filter(|c| !c.is_empty()).unwrap_or_else(|| "tasktrail deps ensure".into()),
        branch,
    }
}

/// `tasktrail deps ensure [path] [--fresh]`.
pub fn ensure(path: Option<PathBuf>, fresh: bool) -> Result<()> {
    let path = path.unwrap_or_else(|| PathBuf::from("."));
    let (data, meta, info) = project_of(&path)?;
    if tasktrail_core::paths::same_dir(&info.checkout, Path::new(&meta.repo_path)) {
        bail!("{} is the primary checkout: its node_modules is yours and TaskTrail never changes it. Run this in a task worktree.", info.checkout.display());
    }
    let ctx = ctx_for(&data, &meta, &info.checkout);
    let reports = deps::ensure(&ctx, &info.checkout, Options { fresh }, &mut |line| eprintln!("{line}"))?;
    if reports.is_empty() {
        println!("No Node project with a lockfile here: nothing to do.");
    }
    for r in &reports {
        println!("{}", r.line());
        for n in &r.notes {
            println!("  note: {n}");
        }
    }
    Ok(())
}

/// `tasktrail deps status [path]`.
pub fn status(path: Option<PathBuf>) -> Result<()> {
    let path = path.unwrap_or_else(|| PathBuf::from("."));
    let (data, meta, info) = project_of(&path)?;
    let ctx = ctx_for(&data, &meta, &info.checkout);
    let p = ctx.project();
    println!("{} ({})", meta.name, meta.id);
    println!("Sharing: {}", if meta.settings.deps.shared { "on" } else { "off (turn on with `tasktrail config set deps.shared true`)" });
    match tasktrail_core::volume::of(&p.worktrees_dir) {
        Ok(v) => println!("Worktrees: {} (on {})", p.worktrees_dir.display(), v.label()),
        Err(e) => println!("Worktrees: {} (drive unknown: {e:#})", p.worktrees_dir.display()),
    }
    let (dir, source) = folder::choose(&p, &ctx.global, &ctx.data_dir, &RealDisks);
    println!("Store folder: {} ({})", dir.display(), source.label());
    match folder::check(&p, &dir, &RealDisks) {
        Ok(m) => println!("Check: passed, files are shared as {}", m.label()),
        Err(r) => {
            println!("Check: refused: {}", r.message);
            if let Some(s) = &r.suggestion {
                println!("  For example: tasktrail config set deps.store \"{}\"", s.display().to_string().replace('\\', "\\\\"));
            }
        }
    }
    for rel in deps::ensure::node_projects(&info.checkout, &meta.settings) {
        let dir = if rel.is_empty() { info.checkout.clone() } else { info.checkout.join(&rel) };
        match deps::detect::detect(&dir) {
            Some(d) => println!("Node project {}: {}{}", if rel.is_empty() { "." } else { &rel }, d.label(), if d.shares() { "" } else { " (shares through its own store)" }),
            None => println!("Node project {}: no lockfile", if rel.is_empty() { "." } else { &rel }),
        }
    }
    let store = Store::new(&dir, &meta.id);
    let index = store.index();
    if index.copies.is_empty() {
        println!("Stored copies: none yet");
        return Ok(());
    }
    println!("Stored copies ({}):", store.dir.display());
    for (name, e) in &index.copies {
        let state = if e.changed { ", changed: not handed out" } else { "" };
        println!(
            "  {name}  {}  {:.1} MB, {} files, {} worktree(s), made from {}, last used {}{state}",
            e.pm,
            e.size as f64 / 1_048_576.0,
            e.files,
            e.worktrees.len(),
            e.branch.as_deref().unwrap_or("?"),
            tasktrail_core::proc::utc(e.last_used)
        );
    }
    Ok(())
}

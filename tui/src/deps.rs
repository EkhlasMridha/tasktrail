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
    let reports = deps::ensure(&ctx, &info.checkout, Options { fresh, adopt: true }, &mut |line| eprintln!("{line}"))?;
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

/// `tasktrail deps unlink [path]`: removes the worktree's `node_modules` links (its own
/// and its subfolder projects'), never what they point at. Needs no TaskTrail project, so
/// a Worktrunk pre-remove hook can run it in any worktree.
pub fn unlink(path: Option<PathBuf>) -> Result<()> {
    let path = path.unwrap_or_else(|| PathBuf::from("."));
    if !path.is_dir() {
        bail!("{} is not a folder", path.display());
    }
    let mut links: Vec<PathBuf> = vec![path.join("node_modules")];
    if let Ok(entries) = std::fs::read_dir(&path) {
        links.extend(entries.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path().join("node_modules")));
    }
    let links: Vec<PathBuf> = links.into_iter().filter(|l| tasktrail_core::share::is_link(l)).collect();
    deps::unlink(&path)?;
    if links.is_empty() {
        println!("No node_modules link in {}: nothing to remove.", path.display());
    }
    for l in &links {
        println!("removed the link {}", l.display());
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
    let v = deps::status_view(&meta.name, &meta.id, &ctx.primary, &meta.settings, &ctx.global, &ctx.data_dir, true);
    for l in &v.lines {
        println!("{l}");
    }
    if let Some(r) = &v.refused {
        println!("Refused: {r}");
        if let Some(s) = &v.suggestion {
            println!("  For this project: tasktrail config set deps.store \"{}\"", s.replace('\\', "\\\\"));
            if let Some(d) = &v.drive {
                println!("  For every project on {d}: tasktrail config set --global deps.drive_dirs '{{\"{d}\":\"{}\"}}'", s.replace('\\', "\\\\"));
            }
        }
    }
    let (dir, _) = folder::choose(&p, &ctx.global, &ctx.data_dir, &RealDisks);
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

/// `tasktrail deps run -- <command>`: changes the worktree's dependencies without touching
/// files it shares with other worktrees (PLAN-31, 31.3.6).
pub fn run(command: Vec<String>) -> Result<()> {
    if command.is_empty() {
        bail!("give the command after --, for example: tasktrail deps run -- yarn add zod");
    }
    let cwd = std::env::current_dir()?;
    let (data, meta, info) = project_of(&cwd)?;
    if tasktrail_core::paths::same_dir(&info.checkout, Path::new(&meta.repo_path)) {
        bail!("{} is the primary checkout: run the command there yourself, its node_modules isn't shared", info.checkout.display());
    }
    let ctx = ctx_for(&data, &meta, &info.checkout);
    let line = command.join(" ");
    let mut run = |dir: &Path| -> Result<()> {
        let status = tasktrail_core::proc::shell(&line).current_dir(dir).stdin(std::process::Stdio::inherit()).status().with_context(|| format!("running {line}"))?;
        if !status.success() {
            bail!("{line} failed ({status})");
        }
        Ok(())
    };
    match deps::ensure::run_change(&ctx, &info.checkout, &cwd, &mut run, &mut |l| eprintln!("{l}"))? {
        Some(r) => println!("{}", r.line()),
        None => println!("Done ({line} ran as it is: this worktree's node_modules isn't shared)."),
    }
    Ok(())
}

/// `tasktrail deps gc [path] [--dry-run]`: deletes unused stored copies (PLAN-31, 31.3.14).
pub fn gc(path: Option<PathBuf>, dry_run: bool) -> Result<()> {
    let path = path.unwrap_or_else(|| PathBuf::from("."));
    let (data, meta, _info) = project_of(&path)?;
    let global = data.global_settings().deps;
    let (done, drained) = deps::gc_project(&meta.name, &meta.id, Path::new(&meta.repo_path), &meta.settings, &global, data.data_dir(), dry_run);
    if done.is_empty() {
        println!("No stored copies for {}.", meta.name);
    }
    for (dir, r) in done {
        println!("{}:", dir.display());
        for l in r.lines(dry_run) {
            println!("  {l}");
        }
        if r.bytes > 0 {
            println!("  {} {}", if dry_run { "would free up to" } else { "freed up to" }, deps::usage::size_text(r.bytes));
        }
    }
    for d in drained {
        println!("{} the old folder {d} (empty)", if dry_run { "would remove" } else { "removed" });
    }
    Ok(())
}

/// `tasktrail deps move`: renames the copies in old store folders into the folder each
/// project uses now, when it is the same drive (PLAN-31, 31.3.2).
pub fn move_copies() -> Result<()> {
    crate::runtime()?.block_on(async {
        let mut c = tasktrail_client::conn::connect(tasktrail_proto::ClientKind::Tool, "deps", true).await?;
        c.link.send(tasktrail_proto::ClientMsg::MoveDepsCopies);
        let text = crate::project::wait(&mut c, |m| match m {
            tasktrail_proto::DaemonMsg::Notice { text } => Some(text),
            _ => None,
        })
        .await?;
        println!("{text}");
        Ok(())
    })
}

/// `tasktrail deps install [path] [--dry-run]`: the worktree's dependencies, taking every
/// package the store already has (the package catalogue).
pub fn install(path: Option<PathBuf>, dry_run: bool) -> Result<()> {
    if !dry_run {
        return ensure(path, false);
    }
    let path = path.unwrap_or_else(|| PathBuf::from("."));
    let (data, meta, info) = project_of(&path)?;
    if tasktrail_core::paths::same_dir(&info.checkout, Path::new(&meta.repo_path)) {
        bail!("{} is the primary checkout: its node_modules is yours and TaskTrail never changes it. Run this in a task worktree.", info.checkout.display());
    }
    let ctx = ctx_for(&data, &meta, &info.checkout);
    let previews = deps::ensure::preview(&ctx, &info.checkout)?;
    if previews.is_empty() {
        println!("No Node project with a lockfile here: nothing to do.");
    }
    for (rel, label, what) in previews {
        let at = if rel.is_empty() { ".".to_string() } else { rel };
        use deps::ensure::Preview;
        match what {
            Preview::Current { copy } => println!("{at} ({label}): current, from {copy}"),
            Preview::Share { copy } => println!("{at} ({label}): would share the stored copy {copy} (same lockfile)"),
            Preview::Own { why } => println!("{at} ({label}): own install ({why})"),
            Preview::Install { copy, plan: None } => println!("{at} ({label}): would install everything and store it as {copy} (this project's packages aren't matched one by one)"),
            Preview::Install { copy, plan: Some(plan) } => {
                println!("{at} ({label}): would store the result as {copy}");
                println!("  {}", plan.summary());
                let more = plan.install.len().saturating_sub(40);
                for k in plan.install.iter().take(40) {
                    println!("  not stored: {k}");
                }
                if more > 0 {
                    println!("  … and {more} more");
                }
            }
        }
    }
    Ok(())
}

/// `tasktrail deps packages [path] [--list]`: the store's package catalogue.
pub fn packages(path: Option<PathBuf>, list: bool) -> Result<()> {
    let path = path.unwrap_or_else(|| PathBuf::from("."));
    let (data, meta, info) = project_of(&path)?;
    let ctx = ctx_for(&data, &meta, &info.checkout);
    let (dir, _) = folder::choose(&ctx.project(), &ctx.global, &ctx.data_dir, &RealDisks);
    let store = Store::new(&dir, &meta.id);
    deps::packages::catch_up(&store, &meta.settings.deps.copy_paths)?;
    let cat = deps::packages::read(&store);
    println!("{}", store.dir.join(deps::packages::FILE).display());
    let linkable = cat.packages.values().filter(|p| p.linkable).count();
    let size: u64 = cat.packages.values().map(|p| p.size).sum();
    println!(
        "{} packages from {} stored copies, {} ({} can be linked into a new install; the rest have install scripts)",
        cat.packages.len(),
        cat.copies.len(),
        deps::usage::size_text(size),
        linkable
    );
    if list {
        for (k, p) in &cat.packages {
            println!("  {k}{}  in {}", if p.linkable { "" } else { "  (installed each time: install scripts)" }, p.copies.keys().cloned().collect::<Vec<_>>().join(", "));
        }
    }
    Ok(())
}

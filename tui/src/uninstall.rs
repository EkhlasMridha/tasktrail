//! `tasktrail uninstall`: removes TaskTrail from this computer and, when you say so, all
//! of its data (PLAN-35).
//!
//! First it looks at everything TaskTrail put on the computer and says what it found; then
//! it asks whether to remove the data too, and, if so, what to do with the task worktrees
//! and branches TaskTrail made in your repos. Nothing changes before the last answer.
//!
//! - **Always removed:** the programs (and the VS Code extension file next to them), the
//!   PATH entry and `tasktrail://` links (Windows) or the `~/.local/bin` links and the
//!   desktop file (Linux), TaskTrail's git hooks in your repos (only hooks that carry
//!   TaskTrail's marker), and the TaskTrail extension in VS Code. The daemon is stopped
//!   first; open TaskTrail windows end with it (any left are closed).
//! - **With the data:** the data folder (projects, tasks, settings, agent sessions, logs,
//!   the merges in progress), the shared dependency stores, and `data-folder.json`.
//! - **Task worktrees and branches** (only with the data): the safe ones (no uncommitted
//!   changes, work merged or pushed), all of them, or none. Your repos, your own worktrees
//!   and branches TaskTrail didn't make are never touched; `origin` is never touched.
//! - **Windows:** a running program can't delete itself, so `tasktrail.exe` and the
//!   install folder are deleted by a hidden PowerShell that waits for this process to end.
//!
//! Left alone: the port registry (shared with Worktrunk), Claude Code's and Codex's own
//! settings (folders they were told to trust).

use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use tasktrail_core::model::{BoardKind, WorkspaceOrigin};
use tasktrail_core::paths;
use tasktrail_core::proc::git;
use tasktrail_core::store::Store as DataStore;
use tasktrail_setup::cleanup::{self, Target};
use tasktrail_setup::deps::folder::{self, RealDisks};

/// What to do with the task worktrees and branches TaskTrail made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Trees {
    /// Leave them all.
    Keep,
    /// Remove those that lose nothing: no uncommitted changes, work merged or pushed.
    Safe,
    /// Remove them all, with their uncommitted and unmerged work, and the backups of
    /// deleted work.
    All,
}

pub struct Options {
    pub yes: bool,
    pub delete_data: bool,
    pub keep_data: bool,
    pub worktrees: Option<Trees>,
    pub dry_run: bool,
}

/// The VS Code extension's id (`publisher.name` in editors/vscode/package.json).
const EXTENSION: &str = "tasktrail.tasktrail-vscode";
const COMMIT_MARKER: &str = "# tasktrail prepare-commit-msg";
const PUSH_MARKER: &str = "# tasktrail pre-push";
const EXCLUDE_NOTE: &str = "# TaskTrail's shared dependencies store";

struct Project {
    repo: PathBuf,
    tasks: usize,
}

/// A task worktree (or branch) TaskTrail made.
struct Tree {
    project: String,
    target: Target,
    /// TaskTrail made the branch too (a branch you picked stays).
    own_branch: bool,
    risks: Vec<String>,
}

/// A shared dependency store: `<store folder>/<repo id>`.
struct DepStore {
    dir: PathBuf,
    bytes: u64,
    /// The project folder it is kept in (`{primary}/.tasktrail-deps`): its exclude line.
    exclude: Option<(PathBuf, String)>,
}

#[derive(Default)]
struct Survey {
    install: PathBuf,
    /// The programs and the files next to them that go in any case.
    programs: Vec<PathBuf>,
    /// `data-folder.json`: goes with the data (it says where the data is).
    choice_file: Option<PathBuf>,
    /// Linux and macOS: `~/.local/bin` links and the `tasktrail://` desktop file.
    links: Vec<PathBuf>,
    /// Windows: the user PATH has the install folder; `tasktrail://` is ours.
    on_path: bool,
    protocol: bool,
    data: PathBuf,
    data_bytes: u64,
    /// Why the data folder can't be deleted as a whole (it would take more than TaskTrail's).
    data_refused: Option<String>,
    projects: Vec<Project>,
    merges: usize,
    stores: Vec<DepStore>,
    hooks: Vec<PathBuf>,
    trees: Vec<Tree>,
    /// Hidden refs that keep deleted work (`refs/tasktrail/deleted/...`), per repo.
    backups: Vec<(PathBuf, Vec<String>)>,
    /// The editor command with the extension in it.
    editor: Option<String>,
    /// Other TaskTrail programs running from the install folder (windows, the editor link).
    others: Vec<u32>,
    registry: Option<PathBuf>,
}

pub fn run(o: Options) -> Result<()> {
    if std::env::var_os("TASKTRAIL_SESSION").is_some_and(|s| !s.is_empty()) {
        bail!("an agent can't uninstall TaskTrail: run `tasktrail uninstall` in your own terminal");
    }
    let interactive = std::io::stdin().is_terminal();
    if !interactive && !o.yes && !o.dry_run {
        bail!("no terminal to ask in: add --yes (data is kept unless you add --delete-data)");
    }
    println!("Looking at what TaskTrail put on this computer...");
    let s = survey();
    print_survey(&s);
    if o.dry_run {
        println!("\nDry run: nothing was changed.");
        return Ok(());
    }

    // The answers, before anything changes.
    let delete_data = if o.delete_data {
        true
    } else if o.keep_data || o.yes {
        false
    } else {
        println!();
        ask("Remove all TaskTrail data too? It can't be brought back. [y/N] ")?.starts_with(['y', 'Y'])
    };
    let trees = if !delete_data || s.trees.is_empty() {
        Trees::Keep
    } else if let Some(t) = o.worktrees {
        t
    } else if o.yes {
        Trees::Keep
    } else {
        ask_trees(&s)?
    };
    if !delete_data && o.worktrees.is_some_and(|t| t != Trees::Keep) {
        println!("Task worktrees and branches stay: they go only with the data (--delete-data).");
    }

    println!("\nUninstalling TaskTrail...");
    let mut done: Vec<String> = Vec::new();
    let mut kept: Vec<String> = Vec::new();

    // 1. Nothing of TaskTrail's may run: the daemon (agents stop with it), then the windows
    //    and editor links, which end by themselves when it goes; any left are closed.
    stop_daemon(&s.install)?;
    close_others(&s.install, &mut done);

    // 2. What it put in your editor and your repos.
    if let Some(editor) = &s.editor {
        match uninstall_extension(editor) {
            Ok(()) => done.push(format!("removed the TaskTrail extension from {editor}")),
            Err(e) => kept.push(format!("the TaskTrail extension in {editor}: {e:#} (remove it in the editor's Extensions view)")),
        }
    }
    for hook in &s.hooks {
        match remove_hook(hook) {
            Ok(true) => done.push(format!("removed TaskTrail's git hook {}", hook.display())),
            Ok(false) => {}
            Err(e) => kept.push(format!("{}: {e:#}", hook.display())),
        }
    }

    // 3. The data, when asked.
    if delete_data {
        remove_trees(&s, trees, &mut done, &mut kept);
        if trees == Trees::All {
            for (repo, refs) in &s.backups {
                for r in refs {
                    if git(repo, &["update-ref", "-d", r]).is_ok() {
                        done.push(format!("deleted the backup {r} in {}", repo.display()));
                    }
                }
            }
        }
        for store in &s.stores {
            match remove_folder(&store.dir) {
                Ok(()) => {
                    done.push(format!("deleted the shared dependencies {}", store.dir.display()));
                    if let Some(parent) = store.dir.parent() {
                        // Only an empty folder: it may be one you chose for other things too.
                        let _ = std::fs::remove_dir(parent);
                    }
                    if let Some((file, line)) = &store.exclude {
                        let _ = remove_exclude(file, line);
                    }
                }
                Err(e) => kept.push(format!("{}: {e:#}", store.dir.display())),
            }
        }
        match &s.data_refused {
            Some(why) => kept.push(format!("{}: not deleted, {why}", s.data.display())),
            None if s.data.exists() => {
                unlink_merges(&s.data);
                match remove_folder(&s.data) {
                    Ok(()) => done.push(format!("deleted TaskTrail's data {}", s.data.display())),
                    Err(e) => kept.push(format!("{}: {e:#}", s.data.display())),
                }
            }
            None => {}
        }
        if let Some(f) = &s.choice_file {
            if std::fs::remove_file(f).is_ok() {
                done.push(format!("deleted {}", f.display()));
            }
        }
        // The merge worktrees were in the data folder: git forgets them.
        for p in &s.projects {
            let _ = git(&p.repo, &["worktree", "prune"]);
        }
    } else {
        if s.data.exists() {
            kept.push(format!("TaskTrail's data {} (delete it by hand when you want, or install TaskTrail again and uninstall with the data)", s.data.display()));
        }
        for st in &s.stores {
            kept.push(format!("the shared dependencies {}", st.dir.display()));
        }
    }

    // 4. The programs and how they are found.
    remove_registration(&s, &mut done, &mut kept);
    let later = remove_programs(&s, &mut done, &mut kept);

    // 5. What happened.
    if trees == Trees::Keep && !s.trees.is_empty() {
        kept.push(format!("{} task worktree(s) and branch(es) TaskTrail made: remove them with git when you're done with them", s.trees.len()));
    }
    if trees != Trees::All && s.backups.iter().any(|(_, r)| !r.is_empty()) {
        kept.push("backups of deleted work in hidden git refs: `git for-each-ref refs/tasktrail` lists them, `git branch <name> <ref>` brings one back".into());
    }
    if !done.is_empty() {
        println!("\nDone:");
        for d in &done {
            println!("  - {d}");
        }
    }
    if !kept.is_empty() {
        println!("\nKept:");
        for k in &kept {
            println!("  - {k}");
        }
    }
    println!();
    if later {
        println!("TaskTrail is uninstalled. tasktrail.exe and its folder go once this command ends.");
        println!("Open a new terminal: this one still has the old PATH.");
    } else {
        println!("TaskTrail is uninstalled.");
    }
    Ok(())
}

// ------------------------------------------------------------------ looking

fn survey() -> Survey {
    let install = paths::install_dir();
    let mut s = Survey { install: install.clone(), ..Survey::default() };
    for name in ["tasktrail", "tasktraild"] {
        let p = paths::sibling_exe(name);
        if p.exists() {
            s.programs.push(p);
        }
    }
    let vsix = install.join("tasktrail-vscode.vsix");
    if vsix.exists() {
        s.programs.push(vsix);
    }
    let choice = paths::choice_path();
    s.choice_file = choice.exists().then_some(choice);
    registration(&mut s);

    let data = DataStore::open_default();
    s.data = data.data_dir().to_path_buf();
    if s.data.exists() {
        s.data_bytes = tasktrail_setup::remove_tree::count(&s.data).1;
        s.merges = std::fs::read_dir(s.data.join("merges")).map(|d| d.flatten().map(|p| std::fs::read_dir(p.path()).map(|m| m.count()).unwrap_or(0)).sum()).unwrap_or(0);
    }
    let global = data.global_settings();
    s.registry = global.port_registry_path();
    let mut repos: Vec<PathBuf> = Vec::new();
    for reg in data.projects() {
        let repo = PathBuf::from(&reg.repo_path);
        push_repo(&mut repos, &repo);
        let Ok(state) = data.load(&reg.id) else {
            s.projects.push(Project { repo, tasks: 0 });
            continue;
        };
        let destinations: Vec<String> = state
            .boards
            .iter()
            .filter_map(|b| match &b.kind {
                BoardKind::Destination { branch, .. } => Some(branch.clone()),
                _ => None,
            })
            .collect();
        for c in state.cards.values() {
            if let Some(ws) = &c.workspace {
                let helpers = c.placements.iter().filter_map(|pl| pl.picked.as_ref().map(|k| k.branch.clone())).collect();
                let copies = c.placements.iter().any(|pl| pl.picked.is_some() && pl.state.is_in() && !pl.newer_commits);
                add_tree(&mut s.trees, &state.meta.name, &repo, ws, helpers, &destinations, copies);
            }
            for l in &c.linked {
                let other = PathBuf::from(&l.repo);
                push_repo(&mut repos, &other);
                add_tree(&mut s.trees, &l.project, &other, &l.workspace, Vec::new(), &destinations, false);
            }
        }
        // Shared dependencies: the project's store folder, and the old ones still drained.
        let p = folder::Project::new(&state.meta.name, &repo, &state.meta.settings);
        let (dir, _) = folder::choose(&p, &global.deps, data.data_dir(), &RealDisks);
        let mut dirs = vec![dir];
        dirs.extend(tasktrail_setup::deps::gc::old_dirs(&global.deps, data.data_dir()));
        for d in dirs {
            let store = d.join(&state.meta.id);
            if store.is_dir() && !s.stores.iter().any(|x| paths::same_dir(&x.dir, &store)) && !store.starts_with(&s.data) {
                let exclude = store_exclude(&repo, &d);
                let bytes = tasktrail_setup::remove_tree::count(&store).1;
                s.stores.push(DepStore { dir: store, bytes, exclude });
            }
        }
        s.projects.push(Project { repo, tasks: state.cards.len() });
    }
    for repo in &repos {
        if let Ok(hooks) = git(repo, &["rev-parse", "--path-format=absolute", "--git-path", "hooks"]) {
            let hooks = PathBuf::from(hooks.trim());
            for (name, marker) in [("prepare-commit-msg", COMMIT_MARKER), ("pre-push", PUSH_MARKER)] {
                let f = hooks.join(name);
                if std::fs::read_to_string(&f).is_ok_and(|t| t.contains(marker)) {
                    s.hooks.push(f);
                }
            }
        }
        if let Ok(out) = git(repo, &["for-each-ref", "--format=%(refname)", "refs/tasktrail/"]) {
            let refs: Vec<String> = out.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect();
            if !refs.is_empty() {
                s.backups.push((repo.clone(), refs));
            }
        }
    }
    s.data_refused = refuse_data(&s.data, &repos, &s.trees, &install);
    s.editor = editor_with_extension(&global.editor);
    s.others = running_from(&install).into_iter().filter(|(pid, name)| *pid != std::process::id() && !name.starts_with("tasktraild")).map(|(pid, _)| pid).collect();
    s
}

fn push_repo(repos: &mut Vec<PathBuf>, repo: &Path) {
    if repo.exists() && !repos.iter().any(|r| paths::same_dir(r, repo)) {
        repos.push(repo.to_path_buf());
    }
}

fn add_tree(trees: &mut Vec<Tree>, project: &str, repo: &Path, ws: &tasktrail_core::model::Workspace, helpers: Vec<String>, destinations: &[String], copies: bool) {
    // Only what TaskTrail made: never the primary checkout or a worktree you made.
    if !ws.created || ws.in_primary {
        return;
    }
    let tree = PathBuf::from(&ws.worktree);
    if let Some(t) = trees.iter_mut().find(|t| paths::same_dir(&t.target.repo, repo) && t.target.branch == ws.branch) {
        // Cards that shared one worktree: one entry.
        t.target.helpers.extend(helpers);
        t.target.landed_as_copies |= copies;
        return;
    }
    let target = Target {
        repo: repo.to_path_buf(),
        branch: ws.branch.clone(),
        worktree: Some(tree),
        created: true,
        in_primary: false,
        helpers,
        destinations: destinations.to_vec(),
        landed_as_copies: copies,
        shared_with: Vec::new(),
    };
    let own_branch = ws.origin != WorkspaceOrigin::Existing;
    let exists = target.worktree.as_ref().is_some_and(|w| w.exists()) || (own_branch && tasktrail_setup::git::exists(repo, &format!("refs/heads/{}", ws.branch)));
    if !exists {
        return;
    }
    let mut risks = cleanup::work_at_risk(&target);
    if !own_branch {
        // Your own branch stays: only its worktree's changes count.
        risks.retain(|r| r == "uncommitted changes");
    }
    trees.push(Tree { project: project.to_string(), target, own_branch, risks });
}

/// The exclude line for a store kept inside the project (`{primary}/.tasktrail-deps`).
fn store_exclude(primary: &Path, store_folder: &Path) -> Option<(PathBuf, String)> {
    let rel = store_folder.strip_prefix(primary).ok()?.to_string_lossy().replace('\\', "/");
    if rel.is_empty() {
        return None;
    }
    let common = git(primary, &["rev-parse", "--path-format=absolute", "--git-common-dir"]).ok()?;
    Some((Path::new(common.trim()).join("info").join("exclude"), format!("/{}/", rel.trim_matches('/'))))
}

/// Why the data folder can't go as a whole, if it can't: it must be TaskTrail's alone.
fn refuse_data(data: &Path, repos: &[PathBuf], trees: &[Tree], install: &Path) -> Option<String> {
    if !data.exists() {
        return None;
    }
    if data.components().count() <= 2 {
        return Some("it is a drive or a top folder".into());
    }
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from);
    if home.as_ref().is_some_and(|h| h.starts_with(data)) {
        return Some("it holds your home folder".into());
    }
    if install.starts_with(data) && !paths::same_dir(install, data) {
        return Some("it holds the programs' folder".into());
    }
    if let Some(r) = repos.iter().find(|r| r.starts_with(data)) {
        return Some(format!("it holds your repo {}", r.display()));
    }
    if let Some(t) = trees.iter().filter_map(|t| t.target.worktree.as_ref()).find(|w| w.starts_with(data)) {
        return Some(format!("it holds the worktree {}", t.display()));
    }
    if !paths::has_data(data) && !paths::same_dir(data, &paths::default_data_dir()) {
        return Some("it doesn't look like TaskTrail's data folder (no config.json)".into());
    }
    None
}

fn editor_with_extension(editor: &str) -> Option<String> {
    let program = crate::editor::program_of(editor);
    if program.is_empty() || !crate::editor::installs_extensions(&program) {
        return None;
    }
    let quoted = if program.contains(' ') { format!("\"{program}\"") } else { program.clone() };
    let out = tasktrail_core::proc::run(tasktrail_core::proc::shell(&format!("{quoted} --list-extensions")), Duration::from_secs(30)).ok()?;
    out.lines().any(|l| l.trim().eq_ignore_ascii_case(EXTENSION)).then_some(program)
}

fn print_survey(s: &Survey) {
    println!("\nThis removes TaskTrail from this computer:");
    let names: Vec<String> = s.programs.iter().filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())).collect();
    if names.is_empty() {
        println!("  - the programs' folder {} (no programs found in it)", s.install.display());
    } else {
        println!("  - the programs in {}: {}", s.install.display(), names.join(", "));
    }
    if s.on_path {
        println!("  - that folder on your PATH");
    }
    if s.protocol {
        println!("  - the tasktrail:// links");
    }
    for l in &s.links {
        println!("  - {}", l.display());
    }
    if let Some(e) = &s.editor {
        println!("  - the TaskTrail extension in {e}");
    }
    if !s.hooks.is_empty() {
        println!("  - TaskTrail's git hooks in your repos ({}): commit tagging and the agents' push stop", s.hooks.len());
    }
    if !s.others.is_empty() {
        println!("  - TaskTrail is open in {} other window(s) or editor(s): they close when the daemon stops", s.others.len());
    }
    println!("The daemon is stopped first, and agents that are working stop with it.");
    println!("Your repos and the work in them stay as they are.");

    println!("\nTaskTrail's data (kept unless you say to remove it):");
    if s.data.exists() {
        let tasks: usize = s.projects.iter().map(|p| p.tasks).sum();
        println!(
            "  - {}: {} project(s), {tasks} task(s), their stories, plans, agent sessions and history, your settings and logs ({})",
            s.data.display(),
            s.projects.len(),
            size(s.data_bytes)
        );
        if s.merges > 0 {
            println!("    including {} merge(s) in progress, which are dropped", s.merges);
        }
        if let Some(why) = &s.data_refused {
            println!("    this folder is kept even then: {why}");
        }
    } else {
        println!("  - no data folder ({} isn't there)", s.data.display());
    }
    for st in &s.stores {
        println!("  - shared dependencies {} ({})", st.dir.display(), size(st.bytes));
    }
    if let Some(f) = &s.choice_file {
        println!("  - {} (where the data folder is)", f.display());
    }
    if !s.trees.is_empty() {
        let risky: Vec<&Tree> = s.trees.iter().filter(|t| !t.risks.is_empty()).collect();
        println!(
            "\nTask worktrees and branches TaskTrail made in your repos: {} ({} safe to remove, {} hold work that would be lost)",
            s.trees.len(),
            s.trees.len() - risky.len(),
            risky.len()
        );
        for t in &risky {
            let what = match t.target.worktree.as_ref().filter(|w| w.exists()) {
                Some(w) => format!("{} ({})", w.display(), t.target.branch),
                None => t.target.branch.clone(),
            };
            println!("  - {}: {what}: {}", t.project, t.risks.join(", "));
        }
    }
    let backups: usize = s.backups.iter().map(|(_, r)| r.len()).sum();
    if backups > 0 {
        println!("Backups TaskTrail kept of work it deleted (hidden git refs): {backups}");
    }
}

fn ask_trees(s: &Survey) -> Result<Trees> {
    let risky = s.trees.iter().filter(|t| !t.risks.is_empty()).count();
    let safe = s.trees.len() - risky;
    println!("\nThe task worktrees and branches TaskTrail made ({}):", s.trees.len());
    println!("  s  remove the {safe} safe one(s): no uncommitted changes, work merged or pushed (the default)");
    if risky > 0 {
        println!("  a  remove all {}, with the work in the {risky} listed above, and the backups: it can't be brought back", s.trees.len());
    } else {
        println!("  a  remove all {}, and the backups of deleted work", s.trees.len());
    }
    println!("  k  keep them all");
    loop {
        let a = ask("Your choice [S/a/k] ")?;
        match a.trim().to_lowercase().as_str() {
            "" | "s" => return Ok(Trees::Safe),
            "a" => return Ok(Trees::All),
            "k" => return Ok(Trees::Keep),
            _ => println!("  Type s, a or k."),
        }
    }
}

fn ask(question: &str) -> Result<String> {
    print!("{question}");
    std::io::stdout().flush()?;
    let mut line = String::new();
    if std::io::stdin().lock().read_line(&mut line)? == 0 {
        bail!("no answer: nothing was changed");
    }
    Ok(line.trim().to_string())
}

fn size(bytes: u64) -> String {
    let b = bytes as f64;
    match bytes {
        0..=1023 => format!("{bytes} B"),
        1024..=1_048_575 => format!("{:.0} KB", b / 1024.0),
        1_048_576..=1_073_741_823 => format!("{:.1} MB", b / 1_048_576.0),
        _ => format!("{:.1} GB", b / 1_073_741_824.0),
    }
}

// ------------------------------------------------------------------ removing

fn close_others(install: &Path, done: &mut Vec<String>) {
    let left = || running_from(install).into_iter().filter(|(pid, _)| *pid != std::process::id()).map(|(pid, _)| pid).collect::<Vec<u32>>();
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut pids = left();
    while !pids.is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(250));
        pids = left();
    }
    for pid in pids {
        if kill(pid) {
            done.push(format!("closed a TaskTrail window that was still open (process {pid})"));
        }
    }
}

/// Stops the daemon and waits for it to end: its program can't be deleted while it runs.
fn stop_daemon(install: &Path) -> Result<()> {
    let ours = |list: &[(u32, String)]| list.iter().filter(|(_, n)| n.starts_with("tasktraild")).map(|(p, _)| *p).collect::<Vec<u32>>();
    crate::tools::daemon_stop()?;
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if ours(&running_from(install)).is_empty() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    bail!("the TaskTrail daemon didn't stop: run `tasktrail daemon stop`, then `tasktrail uninstall` again (nothing else was removed yet)")
}

fn uninstall_extension(program: &str) -> Result<()> {
    let quoted = if program.contains(' ') { format!("\"{program}\"") } else { program.to_string() };
    tasktrail_core::proc::run(tasktrail_core::proc::shell(&format!("{quoted} --uninstall-extension {EXTENSION}")), Duration::from_secs(60))?;
    Ok(())
}

/// Removes a hook that is still TaskTrail's.
fn remove_hook(path: &Path) -> Result<bool> {
    let Ok(text) = std::fs::read_to_string(path) else { return Ok(false) };
    if !(text.contains(COMMIT_MARKER) || text.contains(PUSH_MARKER)) {
        return Ok(false);
    }
    std::fs::remove_file(path).with_context(|| format!("removing {}", path.display()))?;
    Ok(true)
}

fn remove_trees(s: &Survey, choice: Trees, done: &mut Vec<String>, kept: &mut Vec<String>) {
    if choice == Trees::Keep {
        return;
    }
    for t in &s.trees {
        if choice == Trees::Safe && !t.risks.is_empty() {
            kept.push(format!("{}: {} ({})", t.project, t.target.worktree.as_ref().filter(|w| w.exists()).map(|w| w.display().to_string()).unwrap_or_else(|| t.target.branch.clone()), t.risks.join(", ")));
            continue;
        }
        if choice == Trees::All {
            // git won't remove a worktree with changes unless forced; links go first.
            if let Some(w) = t.target.worktree.as_ref().filter(|w| w.exists()) {
                if dirty(w) {
                    let ws = w.display().to_string();
                    match tasktrail_setup::deps::unlink(w).and_then(|()| git(&t.target.repo, &["worktree", "remove", "--force", &ws])) {
                        Ok(_) => done.push(format!("{}: removed the worktree {ws} (with its uncommitted changes)", t.project)),
                        Err(e) => kept.push(format!("{}: couldn't remove {ws}: {e:#}", t.project)),
                    }
                }
            }
        }
        let r = cleanup::remove(&t.target, t.own_branch, choice == Trees::All, s.registry.as_deref());
        for n in r.notes {
            if n.contains(": removed") || n.contains(": deleted") || n.contains(": freed") {
                done.push(n);
            } else if !n.contains("origin/") {
                kept.push(n);
            }
        }
    }
}

/// Uncommitted or untracked files (ignored ones don't count).
fn dirty(tree: &Path) -> bool {
    git(tree, &["status", "--porcelain"]).map_or(true, |o| !o.trim().is_empty())
}

/// The merge worktrees in the data folder link `node_modules` to your checkout: the links
/// go first, so nothing is deleted through them.
fn unlink_merges(data: &Path) {
    let Ok(projects) = std::fs::read_dir(data.join("merges")) else { return };
    for p in projects.flatten() {
        for m in std::fs::read_dir(p.path()).into_iter().flatten().flatten() {
            let _ = tasktrail_setup::deps::unlink(&m.path());
        }
    }
}

/// Deletes a folder TaskTrail owns without following a link: renamed aside first (TaskTrail's
/// own remover only deletes such folders), else in place.
fn remove_folder(dir: &Path) -> Result<()> {
    let aside = tasktrail_setup::remove_tree::deleting_name(dir, "uninstall");
    let target = match tasktrail_core::share::rename_retry(dir, &aside) {
        Ok(()) => aside,
        Err(_) => return tasktrail_core::share::remove_tree(dir),
    };
    tasktrail_setup::remove_tree::remove(&target, &mut |_| {}).map(|_| ()).map_err(|e| anyhow::anyhow!("{e}"))
}

fn remove_exclude(file: &Path, line: &str) -> Result<()> {
    let text = std::fs::read_to_string(file)?;
    let mut out: Vec<&str> = Vec::new();
    for l in text.lines() {
        if l.trim() == line {
            if out.last().is_some_and(|p| p.trim() == EXCLUDE_NOTE) {
                out.pop();
            }
            continue;
        }
        out.push(l);
    }
    let mut new = out.join("\n");
    if !new.is_empty() {
        new.push('\n');
    }
    if new != text {
        std::fs::write(file, new)?;
    }
    Ok(())
}

// ------------------------------------------------------------------ the platforms

#[cfg(windows)]
fn registration(s: &mut Survey) {
    let out = powershell(&registration_script(&s.install, false)).unwrap_or_default();
    s.on_path = out.lines().any(|l| l.trim() == "path");
    s.protocol = out.lines().any(|l| l.trim() == "protocol");
}

#[cfg(not(windows))]
fn registration(s: &mut Survey) {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let bin = std::env::var_os("TASKTRAIL_BIN_DIR").map(PathBuf::from).unwrap_or_else(|| home.join(".local/bin"));
    for name in ["tasktrail", "tasktraild"] {
        let link = bin.join(name);
        let ours = std::fs::read_link(&link).is_ok_and(|to| to.parent().is_some_and(|d| same_file_dir(d, &s.install)));
        if ours {
            s.links.push(link);
        }
    }
    let apps = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".local/share")).join("applications");
    let desktop = apps.join("tasktrail-url.desktop");
    if std::fs::read_to_string(&desktop).is_ok_and(|t| t.contains(&*s.install.to_string_lossy())) {
        s.links.push(desktop);
    }
}

#[cfg(not(windows))]
fn same_file_dir(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

#[cfg(windows)]
fn remove_registration(s: &Survey, done: &mut Vec<String>, kept: &mut Vec<String>) {
    if !s.on_path && !s.protocol {
        return;
    }
    match powershell(&registration_script(&s.install, true)) {
        Ok(out) => {
            if out.lines().any(|l| l.trim() == "path removed") {
                done.push(format!("removed {} from your user PATH", s.install.display()));
            }
            if out.lines().any(|l| l.trim() == "protocol removed") {
                done.push("removed the tasktrail:// links".into());
            }
        }
        Err(e) => kept.push(format!("the PATH entry and tasktrail:// links: {e:#}")),
    }
}

#[cfg(not(windows))]
fn remove_registration(s: &Survey, done: &mut Vec<String>, kept: &mut Vec<String>) {
    for l in &s.links {
        match std::fs::remove_file(l) {
            Ok(()) => done.push(format!("removed {}", l.display())),
            Err(e) => kept.push(format!("{}: {e}", l.display())),
        }
    }
}

/// Deletes the programs. Returns whether some are deleted after this process ends (Windows).
#[cfg(not(windows))]
fn remove_programs(s: &Survey, done: &mut Vec<String>, kept: &mut Vec<String>) -> bool {
    for p in &s.programs {
        match std::fs::remove_file(p) {
            Ok(()) => done.push(format!("deleted {}", p.display())),
            Err(e) => kept.push(format!("{}: {e}", p.display())),
        }
    }
    // Only an empty folder: it is never deleted with what's in it.
    if std::fs::remove_dir(&s.install).is_ok() {
        done.push(format!("deleted the folder {}", s.install.display()));
    }
    false
}

#[cfg(windows)]
fn remove_programs(s: &Survey, done: &mut Vec<String>, kept: &mut Vec<String>) -> bool {
    let me = std::env::current_exe().ok();
    let mut later: Vec<PathBuf> = Vec::new();
    for p in &s.programs {
        if me.as_ref().is_some_and(|m| paths::same_dir(m, p)) {
            later.push(p.clone());
            continue;
        }
        match std::fs::remove_file(p) {
            Ok(()) => done.push(format!("deleted {}", p.display())),
            // Still open somewhere (an editor's extension, a window): after this ends.
            Err(_) => later.push(p.clone()),
        }
    }
    if later.is_empty() {
        if std::fs::remove_dir(&s.install).is_ok() {
            done.push(format!("deleted the folder {}", s.install.display()));
        }
        return false;
    }
    match spawn_cleaner(&later, &s.install) {
        Ok(()) => true,
        Err(e) => {
            for p in &later {
                kept.push(format!("{}: {e:#} (delete it by hand)", p.display()));
            }
            false
        }
    }
}

/// `path` / `protocol` for what is registered; with `apply`, removes them and prints
/// `path removed` / `protocol removed`. The PATH keeps its registry type (REG_EXPAND_SZ
/// stays one, so `%USERPROFILE%` entries keep working).
#[cfg(any(windows, test))]
fn registration_script(install: &Path, apply: bool) -> String {
    let dir = ps_quote(&install.display().to_string());
    let exe = ps_quote(&install.join("tasktrail.exe").display().to_string());
    let apply = if apply { "$true" } else { "$false" };
    format!(
        r#"$ErrorActionPreference = 'Stop'
$dir = {dir}.TrimEnd('\')
$exe = {exe}
$apply = {apply}
$key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $apply)
if ($key) {{
    $raw = $key.GetValue('Path', $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
    if ($raw) {{
        $parts = @($raw -split ';' | Where-Object {{ $_ -ne '' }})
        $kept = @($parts | Where-Object {{ [Environment]::ExpandEnvironmentVariables($_).TrimEnd('\') -ine $dir }})
        if ($kept.Count -ne $parts.Count) {{
            if ($apply) {{
                $key.SetValue('Path', ($kept -join ';'), $key.GetValueKind('Path'))
                # Setting a user variable tells open programs (Explorer) that the environment changed.
                [Environment]::SetEnvironmentVariable('TASKTRAIL_UNINSTALLED', '1', 'User')
                [Environment]::SetEnvironmentVariable('TASKTRAIL_UNINSTALLED', [NullString]::Value, 'User')
                'path removed'
            }} else {{ 'path' }}
        }}
    }}
    $key.Close()
}}
$command = (Get-ItemProperty -LiteralPath 'HKCU:\Software\Classes\tasktrail\shell\open\command' -ErrorAction SilentlyContinue).'(default)'
if ($command -and $command.IndexOf($exe, [StringComparison]::OrdinalIgnoreCase) -ge 0) {{
    if ($apply) {{
        Remove-Item -LiteralPath 'HKCU:\Software\Classes\tasktrail' -Recurse -Force
        'protocol removed'
    }} else {{ 'protocol' }}
}}
"#
    )
}

/// Waits for this process to end, then deletes the files and the install folder if it is
/// empty, retrying for two minutes (an editor may still hold `tasktrail.exe`). Writes how it
/// went to `%TEMP%\tasktrail-uninstall.log`.
#[cfg(any(windows, test))]
fn cleaner_script(pid: u32, files: &[PathBuf], dir: &Path) -> String {
    let files: Vec<String> = files.iter().map(|f| ps_quote(&f.display().to_string())).collect();
    let dir = ps_quote(&dir.display().to_string());
    format!(
        r#"$ErrorActionPreference = 'SilentlyContinue'
$log = Join-Path $env:TEMP 'tasktrail-uninstall.log'
Wait-Process -Id {pid} -Timeout 60
$files = @({files})
for ($i = 0; $i -lt 240; $i++) {{
    $left = @($files | Where-Object {{ Test-Path -LiteralPath $_ }})
    if ($left.Count -eq 0) {{ break }}
    foreach ($f in $left) {{ Remove-Item -LiteralPath $f -Force }}
    Start-Sleep -Milliseconds 500
}}
$dir = {dir}
if ((Test-Path -LiteralPath $dir) -and -not (Get-ChildItem -LiteralPath $dir -Force)) {{ Remove-Item -LiteralPath $dir -Force }}
$left = @($files | Where-Object {{ Test-Path -LiteralPath $_ }})
if ($left.Count -gt 0) {{
    Add-Content -LiteralPath $log -Value "$(Get-Date -Format s) TaskTrail uninstall: couldn't delete $($left -join ', ') (still in use): delete it by hand"
}} else {{
    Add-Content -LiteralPath $log -Value "$(Get-Date -Format s) TaskTrail uninstall: the programs are deleted"
}}
"#,
        files = files.join(", ")
    )
}

/// A PowerShell single-quoted string.
#[cfg(any(windows, test))]
fn ps_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// `-EncodedCommand`'s text: the script as UTF-16LE, in base64.
#[cfg(any(windows, test))]
fn encoded(script: &str) -> String {
    use base64::Engine;
    let bytes: Vec<u8> = script.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

#[cfg(windows)]
fn powershell(script: &str) -> Result<String> {
    let mut cmd = tasktrail_core::proc::command("powershell.exe");
    cmd.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-EncodedCommand", &encoded(script)]);
    tasktrail_core::proc::run(cmd, Duration::from_secs(60))
}

#[cfg(windows)]
fn spawn_cleaner(files: &[PathBuf], dir: &Path) -> Result<()> {
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    let script = encoded(&cleaner_script(std::process::id(), files, dir));
    let make = || {
        let mut c = std::process::Command::new("powershell.exe");
        c.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-WindowStyle", "Hidden", "-EncodedCommand", &script])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            // Not from inside the install folder, which it deletes.
            .current_dir(std::env::temp_dir());
        c
    };
    let base = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW;
    // Out of the terminal's job when allowed, so closing the terminal doesn't stop it.
    if make().creation_flags(base | CREATE_BREAKAWAY_FROM_JOB).spawn().is_ok() {
        return Ok(());
    }
    make().creation_flags(base).spawn().context("starting PowerShell to delete tasktrail.exe")?;
    Ok(())
}

/// TaskTrail programs running from `dir`: (process id, file name).
#[cfg(windows)]
fn running_from(dir: &Path) -> Vec<(u32, String)> {
    let script = "Get-CimInstance Win32_Process -Filter \"Name='tasktrail.exe' OR Name='tasktraild.exe'\" | ForEach-Object { \"$($_.ProcessId)`t$($_.ExecutablePath)\" }";
    let Ok(out) = powershell(script) else { return Vec::new() };
    out.lines()
        .filter_map(|l| {
            let (pid, path) = l.trim().split_once('\t')?;
            let path = Path::new(path);
            let name = path.file_name()?.to_string_lossy().to_lowercase();
            (path.parent().is_some_and(|p| paths::same_dir(p, dir))).then_some((pid.parse().ok()?, name))
        })
        .collect()
}

#[cfg(not(windows))]
fn running_from(dir: &Path) -> Vec<(u32, String)> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else { return found };
    for e in entries.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
        let Ok(exe) = std::fs::read_link(e.path().join("exe")) else { continue };
        // A deleted program reads `<path> (deleted)`.
        let exe = PathBuf::from(exe.to_string_lossy().trim_end_matches(" (deleted)"));
        let Some(name) = exe.file_name().map(|n| n.to_string_lossy().into_owned()) else { continue };
        if (name == "tasktrail" || name == "tasktraild") && exe.parent().is_some_and(|p| same_file_dir(p, dir)) {
            found.push((pid, name));
        }
    }
    found
}

#[cfg(windows)]
fn kill(pid: u32) -> bool {
    let mut c = tasktrail_core::proc::command("taskkill");
    c.args(["/PID", &pid.to_string(), "/F"]);
    tasktrail_core::proc::run(c, Duration::from_secs(15)).is_ok()
}

#[cfg(not(windows))]
fn kill(pid: u32) -> bool {
    let mut c = tasktrail_core::proc::command("kill");
    c.arg(pid.to_string());
    tasktrail_core::proc::run(c, Duration::from_secs(15)).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_and_encodes_for_powershell() {
        assert_eq!(ps_quote("C:\\Users\\O'Neil\\tt"), "'C:\\Users\\O''Neil\\tt'");
        // "a" in UTF-16LE is 61 00.
        assert_eq!(encoded("a"), "YQA=");
        let s = cleaner_script(42, &[PathBuf::from("C:\\x\\tasktrail.exe")], Path::new("C:\\x"));
        assert!(s.contains("Wait-Process -Id 42") && s.contains("@('C:\\x\\tasktrail.exe')"));
        let r = registration_script(Path::new("C:\\x"), true);
        assert!(r.contains("$apply = $true") && r.contains("tasktrail.exe'"));
    }

    #[test]
    fn removes_only_the_exclude_line_and_its_note() {
        let dir = std::env::temp_dir().join(format!("tt-uninstall-ex-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("exclude");
        std::fs::write(&f, format!("# git's own\n*.log\n{EXCLUDE_NOTE}\n/.tasktrail-deps/\nmine/\n")).unwrap();
        remove_exclude(&f, "/.tasktrail-deps/").unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "# git's own\n*.log\nmine/\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sizes_read_well() {
        assert_eq!(size(512), "512 B");
        assert_eq!(size(3 * 1024 * 1024), "3.0 MB");
    }
}

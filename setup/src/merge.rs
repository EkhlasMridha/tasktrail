//! Merging a task branch into a destination branch (PLAN.md, Step 6 and 6.1 #1-#2), and
//! checking which branches a task is in (Step 7).
//!
//! The merge runs in a detached temporary worktree at the destination's commit, so the
//! user's checkouts are never touched; the destination branch is moved afterwards only
//! if that is safe.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use tasktrail_core::proc::git;
use tasktrail_core::model::CommitLine;
use tasktrail_core::settings::MergeSettings;

use crate::git as g;

/// What a merge needs to know.
#[derive(Debug, Clone)]
pub struct MergeCtx {
    pub primary: PathBuf,
    pub settings: MergeSettings,
    /// Where the temporary merge worktrees go.
    pub merges_dir: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The destination now has the merge commit.
    Merged { commit: String, notes: Vec<String> },
    /// The merge waits in `worktree` for the user to resolve `files`.
    Conflicts { worktree: String, base: String, files: Vec<String> },
    /// A git hook refused the merge commit; it waits in `worktree`.
    HookFailed { worktree: String, base: String, output: String },
    /// The merge commit is made, but the destination is checked out with uncommitted
    /// changes: the user commits or stashes there, then finishes.
    Blocked { worktree: String, base: String, reason: String },
}

/// Fetches the destination and fast-forwards it to `origin` (rule 1). A destination
/// ahead of `origin` (local merges not pushed yet) is fine; one that has diverged stops.
pub fn update_destination(dir: &Path, into: &str) -> Result<()> {
    if !g::exists(dir, &format!("refs/heads/{into}")) {
        if g::has_origin(dir) && git(dir, &["fetch", "--quiet", "origin", &format!("{into}:{into}")]).is_ok() {
            return Ok(());
        }
        bail!("there is no branch {into}");
    }
    if !g::has_origin(dir) || git(dir, &["fetch", "--quiet", "origin", into]).is_err() {
        return Ok(()); // Nothing to compare with: merge into it as it is.
    }
    let remote = format!("origin/{into}");
    if !g::exists(dir, &format!("refs/remotes/{remote}")) {
        return Ok(());
    }
    let local = g::commit_of(dir, into)?;
    let theirs = g::commit_of(dir, &remote)?;
    if local == theirs || is_ancestor(dir, &theirs, &local) {
        return Ok(());
    }
    if !is_ancestor(dir, &local, &theirs) {
        bail!("{into} has local commits that aren't on origin and origin has others: bring {into} up to date by hand first");
    }
    move_branch(dir, into, &theirs, &local)
}

/// Starts the merge of `task` into `into`. `task_worktree` gets the project's
/// "files removed before a merge" deleted first (rule 2).
pub fn start(ctx: &MergeCtx, task: &str, into: &str, task_worktree: Option<&Path>, progress: &mut dyn FnMut(&str)) -> Result<Outcome> {
    let dir = &ctx.primary;
    progress(&format!("Updating {into}…"));
    update_destination(dir, into)?;
    if let Some(tree) = task_worktree.filter(|t| t.exists()) {
        for f in &ctx.settings.remove_files {
            let path = tree.join(f);
            if path.is_file() {
                std::fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
            }
        }
    }
    let base = g::commit_of(dir, into)?;
    let task_tip = g::commit_of(dir, task).with_context(|| format!("there is no branch {task}"))?;
    if is_ancestor(dir, &task_tip, &base) {
        bail!("{into} already has everything in {task}");
    }

    progress("Making the merge worktree…");
    let worktree = merge_worktree_path(ctx, task, into);
    if worktree.exists() {
        remove_worktree(dir, &worktree);
        if worktree.exists() {
            bail!("the old merge worktree {} couldn't be removed", worktree.display());
        }
    }
    std::fs::create_dir_all(worktree.parent().expect("parent"))?;
    let wt = worktree.display().to_string();
    git(dir, &["worktree", "add", "--quiet", "--detach", &wt, &base])?;
    let link_note = ctx.settings.link_node_modules.then(|| link_node_modules(dir, task_worktree, &worktree)).flatten();
    if let Some(note) = &link_note {
        progress(note);
    }

    progress(&format!("Merging {task} into {into}…"));
    let message = format!("Merge branch '{task}' into {into}");
    let mut args = vec!["merge", "--no-ff", "--no-edit", "-m", &message];
    if !ctx.settings.run_hooks {
        args.push("--no-verify");
    }
    args.push(task);
    match git(&worktree, &args) {
        Ok(_) => finish_commit(ctx, &worktree, into, &base),
        Err(e) => {
            let files = conflicted(&worktree);
            if files.is_empty() {
                Ok(Outcome::HookFailed { worktree: wt, base, output: with_note(e.to_string(), link_note.as_deref()) })
            } else {
                Ok(Outcome::Conflicts { worktree: wt, base, files })
            }
        }
    }
}

/// Commits a merge whose conflicts are resolved (or whose hook passes now) and moves the
/// destination. Still-conflicted files keep it open.
pub fn finish(ctx: &MergeCtx, worktree: &Path, into: &str, base: &str) -> Result<Outcome> {
    let wt = worktree.display().to_string();
    let files = conflicted(worktree);
    if !files.is_empty() {
        return Ok(Outcome::Conflicts { worktree: wt, base: base.into(), files });
    }
    // Merging: commit it; after a hook fix or a block the commit may already exist.
    if g::exists(worktree, "MERGE_HEAD") || git(worktree, &["rev-parse", "-q", "--verify", "MERGE_HEAD"]).is_ok() {
        // A merge worktree made without the link (an older TaskTrail, or the link went
        // missing) gets it now, before the hooks run again.
        let link_note = (ctx.settings.link_node_modules && ctx.settings.run_hooks).then(|| link_node_modules(&ctx.primary, None, worktree)).flatten();
        let mut args = vec!["commit", "--no-edit"];
        if !ctx.settings.run_hooks {
            args.push("--no-verify");
        }
        if let Err(e) = git(worktree, &args) {
            return Ok(Outcome::HookFailed { worktree: wt, base: base.into(), output: with_note(e.to_string(), link_note.as_deref()) });
        }
    }
    finish_commit(ctx, worktree, into, base)
}

/// Moves the destination to the merge commit, then removes the merge worktree.
fn finish_commit(ctx: &MergeCtx, worktree: &Path, into: &str, base: &str) -> Result<Outcome> {
    let dir = &ctx.primary;
    let commit = g::commit_of(worktree, "HEAD")?;
    let mut notes = Vec::new();
    match g::worktree_of(dir, into)? {
        None => move_branch(dir, into, &commit, base)
            .with_context(|| format!("{into} moved while merging: cancel and merge again"))?,
        Some(t) => {
            let path = Path::new(&t.path);
            if !is_clean(path) {
                let reason = format!("{into} is checked out in {} with uncommitted changes: commit or stash there, then finish", t.path);
                return Ok(Outcome::Blocked { worktree: worktree.display().to_string(), base: base.into(), reason });
            }
            git(path, &["merge", "--ff-only", "--quiet", &commit])
                .with_context(|| format!("{into} in {} can't move forward to the merge", t.path))?;
            notes.push(format!("{} moved forward", t.path));
        }
    }
    remove_worktree(dir, worktree);
    Ok(Outcome::Merged { commit, notes })
}

/// Cancels an open merge: aborts it and removes its worktree.
pub fn cancel(ctx: &MergeCtx, worktree: &Path) {
    if worktree.exists() {
        let _ = git(worktree, &["merge", "--abort"]);
        let _ = git(worktree, &["cherry-pick", "--abort"]);
    }
    remove_worktree(&ctx.primary, worktree);
}

/// After the first merge: removes the task's worktree, if TaskTrail made it and it has
/// nothing uncommitted (rule 6, 6.1 #2). The branch stays.
pub fn clean_up_task(dir: &Path, task_worktree: &Path) -> Option<String> {
    if !task_worktree.exists() {
        return None;
    }
    if !is_clean(task_worktree) {
        return Some(format!("{} kept: it has uncommitted changes", task_worktree.display()));
    }
    let p = task_worktree.display().to_string();
    let _turn = crate::repo_lane::turn(dir);
    match crate::deps::unlink(task_worktree).and_then(|()| git(dir, &["worktree", "remove", &p])) {
        Ok(_) => {
            let _ = git(dir, &["worktree", "prune"]);
            Some(format!("removed the worktree {p} (the branch stays)"))
        }
        Err(e) => Some(format!("{p} kept: {}", e.to_string().lines().next().unwrap_or_default())),
    }
}

/// Files still in conflict.
pub fn conflicted(worktree: &Path) -> Vec<String> {
    git(worktree, &["diff", "--name-only", "--diff-filter=U"])
        .map(|o| o.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect())
        .unwrap_or_default()
}

/// Where a task's commits are, for each destination branch (PLAN.md, Step 7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Presence {
    /// The task's tip is in the local branch.
    pub local: bool,
    /// ... and in `origin/<branch>`.
    pub origin: bool,
}

/// Fetches origin once (when there is one); notes problems instead of failing.
pub fn fetch(dir: &Path) -> Option<String> {
    if !g::has_origin(dir) {
        return None;
    }
    git(dir, &["fetch", "--quiet", "origin"]).err().map(|e| format!("couldn't fetch: {}", e.to_string().lines().next().unwrap_or_default()))
}

/// Whether `task`'s tip is in each branch. `None` when the task has no commits of its
/// own past `fork` (it would be "in" its source from the start).
pub fn presence(dir: &Path, task: &str, fork: Option<&str>, branches: &[String]) -> Option<Vec<(String, Presence)>> {
    let tip = g::commit_of(dir, task).ok()?;
    if fork.is_some_and(|f| f == tip) {
        return None;
    }
    Some(
        branches
            .iter()
            .map(|b| {
                let local = g::commit_of(dir, b).is_ok_and(|c| is_ancestor(dir, &tip, &c));
                let origin = g::commit_of(dir, &format!("origin/{b}")).is_ok_and(|c| is_ancestor(dir, &tip, &c));
                (b.clone(), Presence { local, origin })
            })
            .collect(),
    )
}

/// Whether a commit is in `origin/<branch>`.
pub fn on_origin(dir: &Path, commit: &str, branch: &str) -> bool {
    g::commit_of(dir, &format!("origin/{branch}")).is_ok_and(|c| is_ancestor(dir, commit, &c))
}

fn is_ancestor(dir: &Path, a: &str, b: &str) -> bool {
    git(dir, &["merge-base", "--is-ancestor", a, b]).is_ok()
}

fn is_clean(dir: &Path) -> bool {
    git(dir, &["status", "--porcelain", "--untracked-files=no"]).is_ok_and(|o| o.trim().is_empty())
}

/// `git update-ref` with the old value, so it fails if the branch moved meanwhile.
fn move_branch(dir: &Path, branch: &str, to: &str, from: &str) -> Result<()> {
    git(dir, &["update-ref", &format!("refs/heads/{branch}"), to, from])?;
    Ok(())
}

fn merge_worktree_path(ctx: &MergeCtx, task: &str, into: &str) -> PathBuf {
    let safe = |s: &str| s.chars().map(|c| if c.is_ascii_alphanumeric() || "-_.".contains(c) { c } else { '-' }).collect::<String>();
    ctx.merges_dir.join(format!("{}--{}", safe(task), safe(into)))
}

/// Removes a merge worktree. Its `node_modules` junction to the primary checkout goes
/// first, and is checked gone: `git worktree remove --force` (and some other tools) have
/// deleted through a junction into its target (PLAN-31, 31.3.8). If the link can't be
/// removed, the worktree stays.
pub fn remove_worktree(dir: &Path, worktree: &Path) {
    if let Err(e) = crate::deps::unlink(worktree) {
        tracing::warn!("kept {}: {e:#}", worktree.display());
        return;
    }
    let _turn = crate::repo_lane::turn(dir);
    let _ = git(dir, &["worktree", "remove", "--force", &worktree.display().to_string()]);
    let _ = tasktrail_core::share::remove_tree(worktree);
    let _ = git(dir, &["worktree", "prune"]);
}

/// So husky's hooks find their tools in the merge worktree (rule 5): links its
/// `node_modules` to the task worktree's (the dependencies set up for the task's branch,
/// shared ones included), else to the primary checkout's. Returns a note for the user when
/// no link could be made; a worktree that has a `node_modules` already is left alone.
fn link_node_modules(primary: &Path, task_worktree: Option<&Path>, worktree: &Path) -> Option<String> {
    let to = worktree.join("node_modules");
    if to.exists() || tasktrail_core::share::is_link(&to) {
        return None;
    }
    let Some(from) = node_modules_source(primary, task_worktree) else {
        return Some("no node_modules to link into the merge worktree: git hooks that need it may fail".into());
    };
    match make_dir_link(&from, &to) {
        Ok(()) => None,
        Err(e) => {
            tracing::warn!("{e:#}");
            Some(format!("couldn't link node_modules into the merge worktree, so git hooks that need it may fail: {e:#}"))
        }
    }
}

/// The `node_modules` a merge worktree links to: the task worktree's, else the primary
/// checkout's (the task worktree may be gone after an earlier merge).
fn node_modules_source(primary: &Path, task_worktree: Option<&Path>) -> Option<PathBuf> {
    task_worktree
        .filter(|t| *t != primary)
        .map(|t| t.join("node_modules"))
        .into_iter()
        .chain([primary.join("node_modules")])
        .find(|p| p.is_dir())
}

/// A hook's output with the reason it may have failed (no `node_modules` linked) first.
fn with_note(output: String, note: Option<&str>) -> String {
    match note {
        Some(n) => format!("{n}\n{output}"),
        None => output,
    }
}

/// A folder link `to` → `from`: a junction on Windows (no Developer Mode needed), a
/// symlink elsewhere. Paths are made absolute with `\` separators first: a stored primary
/// such as `D:/repo` is a valid path, but tools that parse `/` as a switch reject it.
fn make_dir_link(from: &Path, to: &Path) -> Result<()> {
    let abs = |p: &Path| -> Result<PathBuf> {
        let p = std::path::absolute(p).with_context(|| format!("resolving {}", p.display()))?;
        #[cfg(windows)]
        let p = PathBuf::from(p.to_string_lossy().replace('/', "\\"));
        Ok(p)
    };
    let (from, to) = (abs(from)?, abs(to)?);
    #[cfg(windows)]
    junction::create(&from, &to).with_context(|| format!("making the junction {} to {}", to.display(), from.display()))?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(&from, &to).with_context(|| format!("linking {} to {}", to.display(), from.display()))?;
    #[cfg(not(any(unix, windows)))]
    bail!("can't link {} to {} here", to.display(), from.display());
    Ok(())
}

/// What a merge of `task` into a destination would bring (PLAN.md, Step 7): the task's own
/// commits and the others (work of other tasks the branch picked up from its source).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Incoming {
    /// Oldest first.
    pub own: Vec<CommitLine>,
    pub other: Vec<CommitLine>,
}

/// The commits `task` has that `into` (and `origin/into`) don't. Own = tagged with one of
/// `tags` (`#<CARD>:`), or (with `untagged`, a branch that is the card's alone) untagged
/// and made on the task branch after `fork`; merge commits and commits tagged for another
/// task are others.
pub fn incoming(dir: &Path, task: &str, into: &str, tags: &[String], fork: Option<&str>, untagged: bool) -> Result<Incoming> {
    let mut args = vec!["log".to_string(), "--reverse".into(), "--format=%H%x1f%P%x1f%s".into(), task.to_string(), "--not".into()];
    for r in [into.to_string(), format!("origin/{into}")] {
        if g::exists(dir, &format!("refs/heads/{r}")) || g::exists(dir, &format!("refs/remotes/{r}")) {
            args.push(r);
        }
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let log = git(dir, &args)?;
    let after_fork: std::collections::HashSet<String> = match fork {
        Some(f) => git(dir, &["rev-list", &format!("{f}..{task}")])?.lines().map(|l| l.trim().to_string()).collect(),
        None => Default::default(),
    };
    let mut out = Incoming::default();
    for line in log.lines().filter(|l| !l.trim().is_empty()) {
        let mut parts = line.splitn(3, '\u{1f}');
        let (hash, parents, subject) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next().unwrap_or(""));
        let upper = subject.to_uppercase();
        let tagged = tags.iter().any(|t| upper.starts_with(&format!("#{}:", t.to_uppercase())));
        let own = tagged || (untagged && !crate::commit_hook::looks_tagged(subject) && parents.split_whitespace().count() < 2 && after_fork.contains(hash));
        let c = CommitLine { hash: hash.to_string(), subject: subject.to_string() };
        if own {
            out.own.push(c);
        } else {
            out.other.push(c);
        }
    }
    Ok(out)
}

/// The card's own commits on `branch` (oldest first), to keep on the card (PLAN.md, 23.5):
/// tagged with one of `tags` (`#<CARD>:`), and, when the branch is the card's alone
/// (`untagged`), untagged ones made after `fork` too. Merge commits are never the card's.
pub fn card_commits(dir: &Path, branch: &str, tags: &[String], fork: Option<&str>, untagged: bool) -> Result<Vec<tasktrail_core::model::CommitRecord>> {
    let range = match fork {
        Some(f) => format!("{f}..{branch}"),
        None => branch.to_string(),
    };
    // Without a fork point the whole history is read: the newest few thousand are enough.
    let log = git(dir, &["log", "--reverse", "--max-count=5000", "--format=%H%x1f%P%x1f%ct%x1f%s", &range])?;
    let mut out = Vec::new();
    for line in log.lines().filter(|l| !l.trim().is_empty()) {
        let mut parts = line.splitn(4, '\u{1f}');
        let (hash, parents, at, subject) =
            (parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next().unwrap_or(""));
        if parents.split_whitespace().count() > 1 {
            continue;
        }
        let upper = subject.to_uppercase();
        let tagged = tags.iter().any(|t| upper.starts_with(&format!("#{}:", t.to_uppercase())));
        let own = tagged || (untagged && fork.is_some() && !crate::commit_hook::looks_tagged(subject));
        if own {
            out.push(tasktrail_core::model::CommitRecord {
                hash: hash.to_string(),
                subject: subject.to_string(),
                at: at.trim().parse().unwrap_or(0),
                gone: false,
            });
        }
    }
    Ok(out)
}

/// The helper branch the task's own commits are picked onto for `into`.
pub fn picked_branch(task: &str, into: &str) -> String {
    format!("{task}-only-{}", into.replace('/', "-"))
}

/// How a pick of the task's own commits ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Picking {
    /// Every commit is on the helper branch (named here), ready to merge.
    Done(String),
    /// A commit stopped on conflicts in `worktree`; `rest` are still to pick after it.
    /// The built-in resolver resolves them, then [`continue_pick`] goes on (PLAN.md, 23.6).
    Conflicts { worktree: String, base: String, files: Vec<String>, rest: Vec<String> },
}

/// Cherry-picks `commits` (oldest first) onto a new branch from `into`, in a temporary
/// worktree. Commits `into` already has are skipped. One that conflicts leaves the pick
/// open in its worktree, for the resolver; one that fails for another reason stops it
/// (nothing is left behind).
pub fn pick_own(ctx: &MergeCtx, task: &str, into: &str, commits: &[String], progress: &mut dyn FnMut(&str)) -> Result<Picking> {
    let dir = &ctx.primary;
    progress(&format!("Updating {into}…"));
    update_destination(dir, into)?;
    let base = g::commit_of(dir, into)?;
    let worktree = pick_worktree(ctx, task, into);
    remove_worktree(dir, &worktree);
    std::fs::create_dir_all(worktree.parent().expect("parent"))?;
    git(dir, &["worktree", "add", "--quiet", "--detach", &worktree.display().to_string(), &base])?;
    progress(&format!("Picking {} commit(s) of {task} onto {into}…", commits.len()));
    picks(ctx, task, into, &worktree, &base, commits)
}

/// Goes on with a pick whose conflicts are resolved and staged: commits that one, then
/// picks the `rest`.
pub fn continue_pick(ctx: &MergeCtx, task: &str, into: &str, worktree: &Path, base: &str, rest: &[String]) -> Result<Picking> {
    let wt = worktree.display().to_string();
    let files = conflicted(worktree);
    if !files.is_empty() {
        return Ok(Picking::Conflicts { worktree: wt, base: base.into(), files, rest: rest.to_vec() });
    }
    if git(worktree, &["rev-parse", "-q", "--verify", "CHERRY_PICK_HEAD"]).is_ok() {
        // The resolution may leave nothing to commit (the change is in `into` already).
        if git(worktree, &["-c", "core.editor=true", "cherry-pick", "--continue"]).is_err() {
            if is_clean(worktree) {
                git(worktree, &["cherry-pick", "--skip"])?;
            } else {
                let mut args = vec!["commit", "--no-edit"];
                if !ctx.settings.run_hooks {
                    args.push("--no-verify");
                }
                git(worktree, &args).context("committing the resolved pick")?;
            }
        }
    }
    picks(ctx, task, into, worktree, base, rest)
}

fn picks(ctx: &MergeCtx, task: &str, into: &str, worktree: &Path, base: &str, commits: &[String]) -> Result<Picking> {
    let dir = &ctx.primary;
    let name = picked_branch(task, into);
    for (i, c) in commits.iter().enumerate() {
        if let Err(e) = git(worktree, &["cherry-pick", "-x", c]) {
            // Already in `into`: an empty pick is skipped.
            if conflicted(worktree).is_empty() && is_clean(worktree) && git(worktree, &["cherry-pick", "--skip"]).is_ok() {
                continue;
            }
            let files = conflicted(worktree);
            if !files.is_empty() {
                return Ok(Picking::Conflicts { worktree: worktree.display().to_string(), base: base.into(), files, rest: commits[i + 1..].to_vec() });
            }
            let _ = git(worktree, &["cherry-pick", "--abort"]);
            remove_worktree(dir, worktree);
            let subject = git(dir, &["log", "-1", "--format=%s", c]).unwrap_or_default();
            bail!(
                "{} \"{}\" doesn't apply onto {into}: merge the whole branch, or cherry-pick by hand ({})",
                &c[..c.len().min(10)],
                subject.trim(),
                e.to_string().lines().next().unwrap_or_default()
            );
        }
    }
    let done = (|| -> Result<String> {
        let head = g::commit_of(worktree, "HEAD")?;
        if head == base {
            bail!("{into} already has every commit of {task}");
        }
        git(dir, &["branch", "-f", &name, &head])?;
        Ok(name.clone())
    })();
    remove_worktree(dir, worktree);
    done.map(Picking::Done)
}

/// Where a task's commits are picked for `into`.
fn pick_worktree(ctx: &MergeCtx, task: &str, into: &str) -> PathBuf {
    merge_worktree_path(ctx, &picked_branch(task, into), "pick")
}

/// The sharing cards (name, their commits) whose commits `own` builds on (PLAN.md, 23.6):
/// one of theirs comes before one of `own` on the branch and changes a file it changes.
pub fn depends_on(dir: &Path, own: &[String], others: &[(String, Vec<String>)]) -> Vec<String> {
    let files = |c: &str| -> Vec<String> {
        git(dir, &["diff-tree", "--no-commit-id", "--name-only", "-r", "--root", c])
            .map(|o| o.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect())
            .unwrap_or_default()
    };
    let own: Vec<(String, Vec<String>)> = own.iter().map(|c| (c.clone(), files(c))).collect();
    let mut out = Vec::new();
    for (card, commits) in others {
        let builds_on = commits.iter().any(|theirs| {
            let touched = files(theirs);
            own.iter().any(|(mine, mine_files)| {
                mine != theirs && mine_files.iter().any(|f| touched.contains(f)) && is_ancestor(dir, theirs, mine)
            })
        });
        if builds_on {
            out.push(card.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(root: &Path) -> PathBuf {
        let dir = root.join("app");
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]).unwrap();
        git(&dir, &["config", "user.email", "t@example.com"]).unwrap();
        git(&dir, &["config", "user.name", "t"]).unwrap();
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        git(&dir, &["add", "."]).unwrap();
        git(&dir, &["commit", "-q", "-m", "first"]).unwrap();
        git(&dir, &["branch", "dev"]).unwrap();
        dir
    }

    fn commit(dir: &Path, file: &str, text: &str, msg: &str) {
        std::fs::write(dir.join(file), text).unwrap();
        git(dir, &["add", file]).unwrap();
        git(dir, &["commit", "-q", "-m", msg]).unwrap();
    }

    #[test]
    fn finds_the_tasks_own_commits_and_picks_only_those() {
        let root = std::env::temp_dir().join(format!("tt-pick-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = repo(&root);
        let ctx = MergeCtx { primary: dir.clone(), settings: MergeSettings::default(), merges_dir: root.join("merges") };
        // dev has someone else's unapproved work; the task starts from dev.
        git(&dir, &["checkout", "-q", "dev"]).unwrap();
        commit(&dir, "other.txt", "other\n", "#TT-OTHER: other work");
        let fork = g::commit_of(&dir, "dev").unwrap();
        git(&dir, &["checkout", "-q", "-b", "feature/x"]).unwrap();
        commit(&dir, "b.txt", "task\n", "#TT-1: task work");
        commit(&dir, "c.txt", "more\n", "untagged follow-up");
        git(&dir, &["checkout", "-q", "main"]).unwrap();

        let tags = vec!["TT-1".to_string()];
        let into_main = incoming(&dir, "feature/x", "main", &tags, Some(&fork), true).unwrap();
        let subjects = |v: &[CommitLine]| v.iter().map(|c| c.subject.clone()).collect::<Vec<_>>();
        assert_eq!(subjects(&into_main.own), ["#TT-1: task work", "untagged follow-up"]);
        assert_eq!(subjects(&into_main.other), ["#TT-OTHER: other work"]);
        let into_dev = incoming(&dir, "feature/x", "dev", &tags, Some(&fork), true).unwrap();
        assert!(into_dev.other.is_empty() && into_dev.own.len() == 2, "{into_dev:?}");
        // On a shared branch an untagged commit is nobody's own.
        let shared_dev = incoming(&dir, "feature/x", "dev", &tags, Some(&fork), false).unwrap();
        assert_eq!(subjects(&shared_dev.own), ["#TT-1: task work"]);

        // The card keeps its own commits: tagged ones always, untagged ones only on its
        // own branch.
        let kept = card_commits(&dir, "feature/x", &tags, Some(&fork), true).unwrap();
        assert_eq!(kept.iter().map(|c| c.subject.as_str()).collect::<Vec<_>>(), ["#TT-1: task work", "untagged follow-up"]);
        assert!(kept.iter().all(|c| c.hash.len() == 40 && c.at > 0));
        let shared = card_commits(&dir, "feature/x", &tags, Some(&fork), false).unwrap();
        assert_eq!(shared.len(), 1);
        let other = card_commits(&dir, "feature/x", &["TT-OTHER".to_string()], None, false).unwrap();
        assert_eq!(other.len(), 1, "a tagged commit is found without a fork point too");
        let hashes: Vec<String> = into_main.own.iter().map(|c| c.hash.clone()).collect();
        let Picking::Done(branch) = pick_own(&ctx, "feature/x", "main", &hashes, &mut |_| {}).unwrap() else { panic!() };
        assert_eq!(branch, "feature/x-only-main");
        let Outcome::Merged { .. } = start(&ctx, &branch, "main", None, &mut |_| {}).unwrap() else { panic!() };
        assert!(dir.join("b.txt").exists() && dir.join("c.txt").exists());
        assert!(!dir.join("other.txt").exists(), "the other task's work stays out of main");
        // Picking again: main has them all now.
        assert!(pick_own(&ctx, "feature/x", "main", &hashes, &mut |_| {}).unwrap_err().to_string().contains("already has every commit"));
        // A commit that conflicts leaves the pick open for the resolver; resolving it and
        // going on picks the rest and makes the helper branch.
        git(&dir, &["checkout", "-q", "feature/x"]).unwrap();
        commit(&dir, "b.txt", "task changed\n", "#TT-1: change b");
        commit(&dir, "d.txt", "d\n", "#TT-1: add d");
        git(&dir, &["checkout", "-q", "main"]).unwrap();
        commit(&dir, "b.txt", "main changed\n", "main changes b");
        let log = git(&dir, &["log", "--reverse", "--format=%H", "-2", "feature/x"]).unwrap();
        let two: Vec<String> = log.lines().map(String::from).collect();
        let Picking::Conflicts { worktree, base, files, rest } = pick_own(&ctx, "feature/x", "main", &two, &mut |_| {}).unwrap() else { panic!() };
        assert_eq!((files.as_slice(), rest.len()), (["b.txt".to_string()].as_slice(), 1));
        let wt = PathBuf::from(&worktree);
        assert!(matches!(continue_pick(&ctx, "feature/x", "main", &wt, &base, &rest).unwrap(), Picking::Conflicts { .. }), "still conflicted");
        std::fs::write(wt.join("b.txt"), "both\n").unwrap();
        git(&wt, &["add", "b.txt"]).unwrap();
        let Picking::Done(helper) = continue_pick(&ctx, "feature/x", "main", &wt, &base, &rest).unwrap() else { panic!() };
        assert!(!wt.exists());
        let files_on = git(&dir, &["ls-tree", "--name-only", &helper]).unwrap();
        assert!(files_on.contains("d.txt"));
        assert_eq!(git(&dir, &["show", &format!("{helper}:b.txt")]).unwrap().trim(), "both");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn finds_the_cards_a_card_builds_on() {
        let root = std::env::temp_dir().join(format!("tt-deps-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = repo(&root);
        git(&dir, &["checkout", "-q", "-b", "feature/shared"]).unwrap();
        commit(&dir, "x.txt", "x\n", "#TT-A: add x");
        let a = g::commit_of(&dir, "HEAD").unwrap();
        commit(&dir, "y.txt", "y\n", "#TT-C: add y");
        let c = g::commit_of(&dir, "HEAD").unwrap();
        commit(&dir, "x.txt", "x and b\n", "#TT-B: change x");
        let b = g::commit_of(&dir, "HEAD").unwrap();
        let others = vec![("TT-A".to_string(), vec![a.clone()]), ("TT-C".to_string(), vec![c])];
        assert_eq!(depends_on(&dir, &[b], &others), ["TT-A"], "B changes x after A made it; C is unrelated");
        assert!(depends_on(&dir, &[a], &[("TT-B".to_string(), vec![g::commit_of(&dir, "HEAD").unwrap()])]).is_empty(), "later commits aren't a base");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn merges_in_a_side_worktree_and_handles_conflicts() {
        let root = std::env::temp_dir().join(format!("tt-merge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = repo(&root);
        let ctx = MergeCtx { primary: dir.clone(), settings: MergeSettings::default(), merges_dir: root.join("merges") };
        let task_tree = root.join("app.task");
        git(&dir, &["worktree", "add", "-q", "-b", "feature/x", &task_tree.display().to_string(), "main"]).unwrap();
        commit(&task_tree, "b.txt", "task\n", "task work");
        std::fs::write(task_tree.join("tsconfig.tsbuildinfo"), "x").unwrap();
        let mut ctx_rm = ctx.clone();
        ctx_rm.settings.remove_files = vec!["tsconfig.tsbuildinfo".into()];

        // dev isn't checked out anywhere: the ref moves; main (checked out, clean) isn't touched.
        assert_eq!(presence(&dir, "feature/x", None, &["dev".into()]).unwrap()[0].1, Presence::default());
        let Outcome::Merged { commit: m, .. } = start(&ctx_rm, "feature/x", "dev", Some(&task_tree), &mut |_| {}).unwrap() else { panic!() };
        assert_eq!(g::commit_of(&dir, "dev").unwrap(), m);
        assert!(!task_tree.join("tsconfig.tsbuildinfo").exists());
        assert_eq!(git(&dir, &["log", "-1", "--format=%s", "dev"]).unwrap().trim(), "Merge branch 'feature/x' into dev");
        assert!(presence(&dir, "feature/x", None, &["dev".into()]).unwrap()[0].1.local);
        assert!(start(&ctx, "feature/x", "dev", None, &mut |_| {}).unwrap_err().to_string().contains("already has"));

        // main is checked out in the primary checkout and clean: it moves forward there.
        let Outcome::Merged { notes, .. } = start(&ctx, "feature/x", "main", None, &mut |_| {}).unwrap() else { panic!() };
        assert!(notes[0].contains("moved forward"), "{notes:?}");
        assert!(dir.join("b.txt").exists());

        // A conflict: the merge waits; resolving and finishing commits it.
        commit(&dir, "a.txt", "main side\n", "main change");
        commit(&task_tree, "a.txt", "task side\n", "task change");
        let Outcome::Conflicts { worktree, base, files } = start(&ctx, "feature/x", "main", None, &mut |_| {}).unwrap() else { panic!() };
        assert_eq!(files, ["a.txt"]);
        let wt = PathBuf::from(&worktree);
        assert!(matches!(finish(&ctx, &wt, "main", &base).unwrap(), Outcome::Conflicts { .. }));
        std::fs::write(wt.join("a.txt"), "both\n").unwrap();
        git(&wt, &["add", "a.txt"]).unwrap();
        // Uncommitted changes where main is checked out: blocked until they are gone.
        std::fs::write(dir.join("a.txt"), "dirty\n").unwrap();
        let Outcome::Blocked { .. } = finish(&ctx, &wt, "main", &base).unwrap() else { panic!() };
        git(&dir, &["checkout", "--", "a.txt"]).unwrap();
        let Outcome::Merged { .. } = finish(&ctx, &wt, "main", &base).unwrap() else { panic!() };
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap().replace('\r', ""), "both\n");
        assert!(!wt.exists());

        // Cancel leaves the destination alone.
        commit(&task_tree, "a.txt", "task again\n", "more");
        commit(&dir, "a.txt", "main again\n", "more main");
        let before = g::commit_of(&dir, "main").unwrap();
        let Outcome::Conflicts { worktree, .. } = start(&ctx, "feature/x", "main", None, &mut |_| {}).unwrap() else { panic!() };
        cancel(&ctx, Path::new(&worktree));
        assert_eq!(g::commit_of(&dir, "main").unwrap(), before);
        assert!(!Path::new(&worktree).exists());

        // Cleanup removes the task worktree only when it is clean; the branch stays.
        std::fs::write(task_tree.join("a.txt"), "uncommitted\n").unwrap();
        assert!(clean_up_task(&dir, &task_tree).unwrap().contains("kept"));
        git(&task_tree, &["checkout", "--", "a.txt"]).unwrap();
        assert!(clean_up_task(&dir, &task_tree).unwrap().contains("removed"));
        assert!(!task_tree.exists() && g::exists(&dir, "refs/heads/feature/x"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn removing_a_merge_worktree_leaves_the_primary_node_modules_alone() {
        // PLAN-31, 31.3.8: the junction (symlink here) goes first, never what it points at.
        let root = std::env::temp_dir().join(format!("tt-merge-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = repo(&root);
        std::fs::write(dir.join(".gitignore"), "node_modules\n").unwrap();
        std::fs::create_dir_all(dir.join("node_modules/husky")).unwrap();
        std::fs::write(dir.join("node_modules/husky/index.js"), "keep").unwrap();
        let mut settings = MergeSettings::default();
        settings.link_node_modules = true;
        let ctx = MergeCtx { primary: dir.clone(), settings, merges_dir: root.join("merges") };
        let task_tree = root.join("app.task");
        git(&dir, &["worktree", "add", "-q", "-b", "feature/x", &task_tree.display().to_string(), "main"]).unwrap();
        commit(&dir, "a.txt", "main side\n", "main change");
        commit(&task_tree, "a.txt", "task side\n", "task change");
        let Outcome::Conflicts { worktree, .. } = start(&ctx, "feature/x", "main", None, &mut |_| {}).unwrap() else { panic!() };
        let wt = PathBuf::from(&worktree);
        assert!(tasktrail_core::share::is_link(&wt.join("node_modules")), "the merge worktree has the link");
        cancel(&ctx, &wt);
        assert!(!wt.exists());
        assert_eq!(std::fs::read_to_string(dir.join("node_modules/husky/index.js")).unwrap(), "keep");
        // A leftover merge worktree is removed the same way when a merge starts again.
        let Outcome::Conflicts { worktree, .. } = start(&ctx, "feature/x", "main", None, &mut |_| {}).unwrap() else { panic!() };
        let Outcome::Conflicts { .. } = start(&ctx, "feature/x", "main", None, &mut |_| {}).unwrap() else { panic!() };
        cancel(&ctx, Path::new(&worktree));
        assert_eq!(std::fs::read_to_string(dir.join("node_modules/husky/index.js")).unwrap(), "keep");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_merge_worktree_links_the_task_worktrees_node_modules_first() {
        let root = std::env::temp_dir().join(format!("tt-merge-src-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = repo(&root);
        std::fs::write(dir.join(".gitignore"), "node_modules\n").unwrap();
        git(&dir, &["add", ".gitignore"]).unwrap();
        git(&dir, &["commit", "-q", "-m", "ignore"]).unwrap();
        std::fs::create_dir_all(dir.join("node_modules/husky")).unwrap();
        std::fs::write(dir.join("node_modules/husky/index.js"), "primary").unwrap();
        let task_tree = root.join("app.task");
        git(&dir, &["worktree", "add", "-q", "-b", "feature/x", &task_tree.display().to_string(), "main"]).unwrap();
        std::fs::create_dir_all(task_tree.join("node_modules/husky")).unwrap();
        std::fs::write(task_tree.join("node_modules/husky/index.js"), "task").unwrap();
        commit(&dir, "a.txt", "main side\n", "main change");
        commit(&task_tree, "a.txt", "task side\n", "task change");
        let settings = MergeSettings { link_node_modules: true, ..MergeSettings::default() };
        let ctx = MergeCtx { primary: dir.clone(), settings, merges_dir: root.join("merges") };

        // The task worktree's dependencies, when it has them.
        let Outcome::Conflicts { worktree, .. } = start(&ctx, "feature/x", "main", Some(&task_tree), &mut |_| {}).unwrap() else { panic!() };
        let wt = PathBuf::from(&worktree);
        assert_eq!(std::fs::read_to_string(wt.join("node_modules/husky/index.js")).unwrap(), "task");
        cancel(&ctx, &wt);
        assert_eq!(std::fs::read_to_string(task_tree.join("node_modules/husky/index.js")).unwrap(), "task", "cancel leaves the target alone");

        // The primary checkout's, when the task worktree has none.
        std::fs::remove_dir_all(task_tree.join("node_modules")).unwrap();
        let Outcome::Conflicts { worktree, .. } = start(&ctx, "feature/x", "main", Some(&task_tree), &mut |_| {}).unwrap() else { panic!() };
        let wt = PathBuf::from(&worktree);
        assert_eq!(std::fs::read_to_string(wt.join("node_modules/husky/index.js")).unwrap(), "primary");
        cancel(&ctx, &wt);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn links_node_modules_when_the_primary_path_uses_forward_slashes() {
        // A stored primary like `D:/repo`: `mklink` read `/repo\node_modules` as a switch
        // and no link was made, so husky's lint failed in every merge worktree.
        let root = std::env::temp_dir().join(format!("tt-merge-slash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = repo(&root);
        std::fs::create_dir_all(dir.join("node_modules/husky")).unwrap();
        std::fs::write(dir.join("node_modules/husky/index.js"), "primary").unwrap();
        let slashed = PathBuf::from(dir.display().to_string().replace('\\', "/"));
        let worktree = root.join("merge");
        std::fs::create_dir_all(&worktree).unwrap();
        assert_eq!(link_node_modules(&slashed, None, &worktree), None);
        assert_eq!(std::fs::read_to_string(worktree.join("node_modules/husky/index.js")).unwrap(), "primary");
        // Already linked: left alone.
        assert_eq!(link_node_modules(&slashed, None, &worktree), None);
        crate::deps::unlink(&worktree).unwrap();
        assert!(dir.join("node_modules/husky/index.js").exists());
        // Nothing to link: a note says why hooks may fail.
        let empty = root.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert!(link_node_modules(&empty, None, &worktree).is_some_and(|n| n.contains("no node_modules")));
        let _ = std::fs::remove_dir_all(&root);
    }
}

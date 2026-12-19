//! Deleting a card's worktree folder and branch (PLAN-32, 32.3.3 and 32.3.4): the safety
//! checks the dialog shows and the job runs again, and the two git steps of the job.
//!
//! Every step is safe to run twice: a folder already gone or a branch already deleted
//! counts as done, and a folder already moved aside is removed from where it is.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tasktrail_core::jobs::{Backup, PartPreview};
use tasktrail_core::proc::git;

use crate::cleanup::{landed_in, pushed, Target};
use crate::git as g;
use crate::holders;
use crate::ports::Registry;
use crate::remove_tree::{self, Progress};

/// What the checks say about one part in one repo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Nothing there (no folder, no branch).
    Gone,
    /// It can go: nothing would be lost. The note says why ("it is in develop").
    Go(Option<String>),
    /// It can go, but this would be lost: the warning line and the button's words.
    Warn { warning: String, loses: String },
    /// It can't go: the reason, in a few words ("kept: TT-14 also works here").
    Cant(String),
}

fn repo_name(t: &Target) -> String {
    t.repo.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// The worktree folder's verdict.
pub fn worktree_verdict(t: &Target) -> Verdict {
    let Some(tree) = t.worktree.as_ref().filter(|w| w.exists()) else { return Verdict::Gone };
    if !t.shared_with.is_empty() {
        return Verdict::Cant(format!("kept: {} also works here", t.shared_with.join(", ")));
    }
    if t.in_primary {
        return Verdict::Cant("kept: your primary checkout".into());
    }
    if !t.created {
        return Verdict::Cant("kept: TaskTrail didn't make this folder".into());
    }
    let changed = git(tree, &["status", "--porcelain"]).map(|o| o.lines().filter(|l| !l.trim().is_empty()).count());
    match changed {
        Ok(0) => Verdict::Go(None),
        Ok(n) => Verdict::Warn {
            warning: format!("{} changed or new, not committed", plural(n, "file", "files")),
            loses: format!("{} not committed", plural(n, "file", "files")),
        },
        // git can't read it: treat it as holding changes (safe side).
        Err(_) => Verdict::Warn { warning: "git can't read this folder: it may hold changes".into(), loses: "a folder git can't read".into() },
    }
}

/// The branch's verdict. `folder_goes`: the folder is ticked too (in the dialog), or is
/// gone already (in the job); otherwise a branch checked out there can't go.
pub fn branch_verdict(t: &Target, folder_goes: bool) -> Verdict {
    let local = format!("refs/heads/{}", t.branch);
    if !g::exists(&t.repo, &local) {
        return Verdict::Gone;
    }
    if !t.shared_with.is_empty() {
        return Verdict::Cant(format!("kept: {} also works on it", t.shared_with.join(", ")));
    }
    if t.in_primary {
        return Verdict::Cant("kept: your primary checkout's branch".into());
    }
    let tree_there = t.worktree.as_ref().is_some_and(|w| w.exists());
    if tree_there && !t.created {
        return Verdict::Cant("kept: checked out in a folder TaskTrail didn't make".into());
    }
    if tree_there && !folder_goes {
        return Verdict::Cant("kept: still checked out in the folder".into());
    }
    // Checked out in some other folder (not the card's own).
    if let Ok(Some(w)) = g::worktree_of(&t.repo, &t.branch) {
        let own = t.worktree.as_ref().is_some_and(|o| tasktrail_core::paths::same_dir(o, Path::new(&w.path)));
        if !own {
            return Verdict::Cant(format!("kept: checked out in {}", w.path));
        }
    }
    if let Some(d) = landed_in(t) {
        return Verdict::Go(Some(format!("it is in {d}")));
    }
    if t.landed_as_copies {
        return Verdict::Go(Some("its commits were picked into a destination".into()));
    }
    let remote = format!("refs/remotes/origin/{}", t.branch);
    if g::exists(&t.repo, &remote) {
        if pushed(t) {
            return Verdict::Go(Some("it is on origin".into()));
        }
        let n = count(&t.repo, &[&local, "--not", &remote]);
        return Verdict::Warn {
            warning: format!("{} not pushed to origin/{}", plural(n, "commit", "commits"), t.branch),
            loses: format!("{} not pushed", plural(n, "commit", "commits")),
        };
    }
    // Commits in no destination and on no remote: the work only here.
    let n = only_here(t);
    if n == 0 {
        return Verdict::Go(Some("its commits are on origin".into()));
    }
    let dests: Vec<&str> = t.destinations.iter().map(String::as_str).filter(|d| g::exists(&t.repo, d)).take(2).collect();
    let where_not = if dests.is_empty() { "not on origin".to_string() } else { format!("not in {}, not on origin", dests.join(" or ")) };
    Verdict::Warn {
        warning: format!("{} only here ({where_not})", plural(n, "commit is", "commits are")),
        loses: format!("{} only here", plural(n, "commit that is", "commits that are")),
    }
}

/// The branch's commits that are in no destination and on no remote.
fn only_here(t: &Target) -> usize {
    let mut args = vec![format!("refs/heads/{}", t.branch), "--not".into()];
    for d in &t.destinations {
        for r in [d.clone(), format!("origin/{d}")] {
            if g::exists(&t.repo, &r) {
                args.push(r);
            }
        }
    }
    args.push("--remotes".into());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    count(&t.repo, &refs)
}

fn count(repo: &Path, args: &[&str]) -> usize {
    let mut a = vec!["rev-list", "--count"];
    a.extend_from_slice(args);
    git(repo, &a).ok().and_then(|o| o.trim().parse().ok()).unwrap_or(0)
}

/// How long ago `origin` was last fetched, when that is more than a day: "3 days".
pub fn fetch_age(repo: &Path) -> Option<String> {
    let common = git(repo, &["rev-parse", "--git-common-dir"]).ok()?;
    let common = PathBuf::from(common.trim());
    let common = if common.is_absolute() { common } else { repo.join(common) };
    let age = std::fs::metadata(common.join("FETCH_HEAD")).and_then(|m| m.modified()).ok()?.elapsed().ok()?;
    let days = age.as_secs() / 86_400;
    (days >= 1).then(|| plural(days as usize, "day", "days"))
}

/// The preview of the folder and branch boxes over the card's own repo and its linked
/// repos (32.3.2): one row each, a warning in any repo makes the row start unticked.
pub fn preview(targets: &[(Option<String>, Target)], folder_ticked: bool) -> (PartPreview, PartPreview, Vec<String>) {
    let mut wt = PartPreview::default();
    let mut br = PartPreview::default();
    let mut lines = Vec::new();
    let linked = targets.len() > 1;
    let mut folders = Vec::new();
    let mut branches = Vec::new();
    for (_, t) in targets {
        let label = |what: String| if linked { format!("{}: {what}", repo_name(t)) } else { what };
        match worktree_verdict(t) {
            Verdict::Gone => {}
            v => {
                folders.push(t.worktree.as_ref().map(|w| w.display().to_string()).unwrap_or_default());
                fold(&mut wt, &v, linked.then(|| repo_name(t)));
                if linked {
                    wt.details.push(label(verdict_text(&v, &t.worktree.as_ref().map(|w| w.display().to_string()).unwrap_or_default())));
                }
            }
        }
        match branch_verdict(t, folder_ticked) {
            Verdict::Gone => {}
            v => {
                branches.push(t.branch.clone());
                fold(&mut br, &v, linked.then(|| repo_name(t)));
                if linked {
                    br.details.push(label(verdict_text(&v, &t.branch)));
                }
                if matches!(v, Verdict::Warn { .. }) {
                    if let Some(age) = fetch_age(&t.repo) {
                        br.details.push(format!("origin last fetched {age} ago (F fetches)"));
                    }
                }
            }
        }
        if g::exists(&t.repo, &format!("refs/remotes/origin/{}", t.branch)) {
            lines.push(format!("origin/{} stays on the server", t.branch));
        }
    }
    wt.what = match folders.len() {
        0 => String::new(),
        1 => folders.remove(0),
        n => format!("{n} folders"),
    };
    br.what = match branches.len() {
        0 => String::new(),
        1 => branches.remove(0),
        n => format!("{n} branches"),
    };
    lines.dedup();
    (wt, br, lines)
}

fn verdict_text(v: &Verdict, what: &str) -> String {
    match v {
        Verdict::Gone => format!("{what}: gone"),
        Verdict::Go(_) => what.to_string(),
        Verdict::Warn { warning, .. } => format!("{what}: {warning}"),
        Verdict::Cant(r) => format!("{what}: {r}"),
    }
}

/// Folds one repo's verdict into the row: present; can go when any repo's part can; a
/// warning from any repo; the reason when none can.
fn fold(p: &mut PartPreview, v: &Verdict, repo: Option<String>) {
    let first = !p.present;
    p.present = true;
    match v {
        Verdict::Go(_) | Verdict::Warn { .. } => p.can = true,
        _ => {}
    }
    if let Verdict::Cant(r) = v {
        if first || !p.can {
            p.reason = Some(r.clone());
        }
    }
    if p.can {
        p.reason = None;
    }
    if let Verdict::Warn { warning, loses } = v {
        let w = match &repo {
            Some(r) => format!("{r}: {warning}"),
            None => warning.clone(),
        };
        p.warning = Some(match p.warning.take() {
            Some(old) => format!("{old}; {w}"),
            None => w,
        });
        p.loses = Some(match p.loses.take() {
            Some(old) => format!("{old} and {loses}"),
            None => loses.clone(),
        });
    }
}

/// What a step did.
#[derive(Debug, Clone, Default)]
pub struct Outcome {
    /// Done; else skipped with `kept` as the reason.
    pub kept: Option<String>,
    pub notes: Vec<String>,
    pub freed: u64,
    pub backup: Option<Backup>,
}

/// Why a step failed: the error, who holds the folder, what to do next, where.
#[derive(Debug, Clone)]
pub struct Fail {
    pub error: String,
    pub holder: Option<String>,
    pub next: String,
    pub folder: Option<PathBuf>,
}

/// What the folder step is given.
pub struct FolderJob<'a> {
    pub target: &'a Target,
    pub card: &'a str,
    pub title: &'a str,
    pub job: &'a str,
    /// The user ticked it with its warning showing (or `--force`): it goes, after a backup.
    pub force: bool,
    /// How long to keep trying while something holds the folder.
    pub patience: Duration,
    /// Keep a backup of uncommitted changes before a forced removal (off when the
    /// setting keeps no backups).
    pub backup: bool,
}

/// Removes a worktree folder in five steps (32.3.4): checks it can still go, removes
/// `node_modules` links, moves it aside and lets git forget it, removes it with progress.
/// (Tidying the store index and the CLI trust entries is the caller's.)
pub fn remove_folder(j: &FolderJob, report: &mut dyn FnMut(Progress)) -> Result<Outcome, Fail> {
    let t = j.target;
    let mut out = Outcome::default();
    let Some(tree) = t.worktree.clone() else { return Ok(out) };
    let aside = remove_tree::deleting_name(&tree, j.job);
    if !aside.exists() {
        match worktree_verdict(t) {
            Verdict::Gone => {
                let _ = git(&t.repo, &["worktree", "prune"]);
                return Ok(out);
            }
            Verdict::Cant(r) => {
                out.kept = Some(r.replace("kept:", "kept the folder:"));
                return Ok(out);
            }
            Verdict::Warn { loses, .. } if !j.force => {
                out.kept = Some(format!("kept the folder: {loses}"));
                return Ok(out);
            }
            Verdict::Warn { .. } if !j.backup => {}
            Verdict::Warn { .. } => {
                // The changes go into the backup first (decision 6).
                match crate::backup::keep_changes(&tree, &t.repo, j.card, &t.branch) {
                    Ok(Some(w)) => {
                        let tip = g::commit_of(&tree, "HEAD").unwrap_or_default();
                        out.backup = Some(Backup { card: j.card.into(), title: j.title.into(), repo: t.repo.display().to_string(), branch: t.branch.clone(), tip, changes: Some(w), commits: 0, at: tasktrail_core::model::now(), job: j.job.into() });
                        out.notes.push("uncommitted changes kept in a backup".into());
                    }
                    Ok(None) => {}
                    Err(e) => return Err(Fail { error: format!("couldn't back up the uncommitted changes: {e:#}"), holder: None, next: "Retry, or skip to keep the folder".into(), folder: Some(tree) }),
                }
            }
            Verdict::Go(_) => {}
        }
        // Links go first, always (PLAN-31 31.3.8).
        if let Err(e) = crate::deps::unlink(&tree) {
            return Err(Fail { error: format!("couldn't remove the node_modules link: {e:#}"), holder: None, next: "Retry".into(), folder: Some(tree) });
        }
        // Move it out of git's way: same parent, same drive, instant.
        let start = Instant::now();
        let mut wait = Duration::from_millis(250);
        loop {
            match std::fs::rename(&tree, &aside) {
                Ok(()) => break,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
                Err(e) if start.elapsed() >= j.patience => {
                    let holder = holders::describe(&holders::find(&tree, None));
                    return Err(Fail {
                        error: format!("couldn't move {} aside: {e}", tree.display()),
                        next: if holder.is_some() { "Close it, then retry".into() } else { "Close what uses the folder, then retry".into() },
                        holder,
                        folder: Some(tree),
                    });
                }
                Err(_) => {
                    std::thread::sleep(wait);
                    wait = (wait * 2).min(Duration::from_secs(4));
                }
            }
        }
    }
    // Git drops its record of the folder; from here the branch is free to delete.
    let _ = git(&t.repo, &["worktree", "prune"]);
    let start = Instant::now();
    let mut wait = Duration::from_millis(250);
    loop {
        match remove_tree::remove(&aside, report) {
            Ok(p) => {
                out.freed = p.bytes;
                out.notes.push(format!("removed {}", tree.display()));
                return Ok(out);
            }
            Err(f) if start.elapsed() >= j.patience || f.error.kind() == std::io::ErrorKind::InvalidInput => {
                let holder = holders::describe(&holders::find(&aside, Some(&f.path)));
                let full = f.error.raw_os_error() == Some(112) || f.error.to_string().contains("No space");
                return Err(Fail {
                    error: format!("couldn't remove {}: {}", f.path.display(), f.error),
                    next: if full { "Free some disk space, then retry".into() } else if holder.is_some() { "Close it, then retry".into() } else { "Close what uses the folder, then retry".into() },
                    holder,
                    folder: Some(aside),
                });
            }
            Err(_) => {
                std::thread::sleep(wait);
                wait = (wait * 2).min(Duration::from_secs(4));
            }
        }
    }
}

/// Deletes the card's local branch, its helper branches and its port block (32.3.3): a
/// branch whose work is only here goes only with `force`, after a backup.
pub fn delete_branch(t: &Target, card: &str, title: &str, job: &str, force: bool, backup: bool, registry: Option<&Path>) -> Result<Outcome, Fail> {
    let mut out = Outcome::default();
    let fail = |e: String| Fail { error: e, holder: None, next: "Retry".into(), folder: None };
    let folder_gone = t.worktree.as_ref().is_none_or(|w| !w.exists());
    match branch_verdict(t, folder_gone) {
        Verdict::Gone => {}
        Verdict::Cant(r) => {
            out.kept = Some(r.replace("kept:", "kept the branch:"));
            return Ok(out);
        }
        Verdict::Warn { loses, .. } if !force => {
            out.kept = Some(format!("kept the branch: {loses}"));
            return Ok(out);
        }
        v => {
            if matches!(v, Verdict::Warn { .. }) && backup {
                let commits = only_here(t) as u32;
                let tip = crate::backup::keep_branch(&t.repo, card, &t.branch).map_err(|e| fail(format!("couldn't back up {}: {e:#}", t.branch)))?;
                out.backup = Some(Backup { card: card.into(), title: title.into(), repo: t.repo.display().to_string(), branch: t.branch.clone(), tip, changes: None, commits, at: tasktrail_core::model::now(), job: job.into() });
                out.notes.push("backup kept 30 days".into());
            }
            git(&t.repo, &["branch", "-D", &t.branch]).map_err(|e| fail(format!("couldn't delete {}: {e:#}", t.branch)))?;
            out.notes.push(format!("deleted {}", t.branch));
        }
    }
    for h in t.helpers.iter().filter(|h| g::exists(&t.repo, &format!("refs/heads/{h}"))) {
        if git(&t.repo, &["branch", "-D", h]).is_ok() {
            out.notes.push(format!("deleted the helper branch {h}"));
        }
    }
    if let Some(path) = registry {
        if Registry::load(path).and_then(|mut reg| reg.remove(&t.branch)).unwrap_or(false) {
            out.notes.push(format!("freed the port block of {}", t.branch));
        }
    }
    if g::exists(&t.repo, &format!("refs/remotes/origin/{}", t.branch)) {
        out.notes.push(format!("origin/{b} stays on the server. To delete it: `git push origin --delete {b}`", b = t.branch));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_git(dir: &Path, args: &[&str]) {
        git(dir, args).unwrap();
    }

    fn repo(root: &Path) -> (PathBuf, PathBuf, Target) {
        let repo = root.join("app");
        std::fs::create_dir_all(&repo).unwrap();
        run_git(&repo, &["init", "-q", "-b", "main"]);
        run_git(&repo, &["config", "user.email", "t@example.com"]);
        run_git(&repo, &["config", "user.name", "t"]);
        std::fs::write(repo.join("a.txt"), "a").unwrap();
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-qm", "first"]);
        let tree = root.join("app.task");
        run_git(&repo, &["worktree", "add", "-q", "-b", "feature/x", &tree.display().to_string()]);
        for i in 0..3 {
            std::fs::write(tree.join(format!("b{i}.txt")), "b").unwrap();
            run_git(&tree, &["add", "."]);
            run_git(&tree, &["commit", "-qm", &format!("task {i}")]);
        }
        let t = Target {
            repo: repo.clone(),
            branch: "feature/x".into(),
            worktree: Some(tree.clone()),
            created: true,
            in_primary: false,
            helpers: vec![],
            destinations: vec!["main".into()],
            landed_as_copies: false,
            shared_with: vec![],
        };
        (repo, tree, t)
    }

    #[test]
    fn the_checks_name_what_would_be_lost() {
        let root = std::env::temp_dir().join(format!("tt-delete-checks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (repo, tree, t) = repo(&root);
        assert_eq!(worktree_verdict(&t), Verdict::Go(None));
        match branch_verdict(&t, true) {
            Verdict::Warn { warning, loses } => {
                assert_eq!(warning, "3 commits are only here (not in main, not on origin)");
                assert_eq!(loses, "3 commits that are only here");
            }
            v => panic!("{v:?}"),
        }
        assert_eq!(branch_verdict(&t, false), Verdict::Cant("kept: still checked out in the folder".into()));
        std::fs::write(tree.join("dirty.txt"), "x").unwrap();
        std::fs::write(tree.join("a.txt"), "x").unwrap();
        assert!(matches!(worktree_verdict(&t), Verdict::Warn { warning, .. } if warning == "2 files changed or new, not committed"));
        assert!(matches!(worktree_verdict(&Target { shared_with: vec!["TT-14".into()], ..t.clone() }), Verdict::Cant(r) if r == "kept: TT-14 also works here"));
        assert!(matches!(worktree_verdict(&Target { created: false, ..t.clone() }), Verdict::Cant(r) if r.contains("didn't make")));
        assert!(matches!(worktree_verdict(&Target { in_primary: true, ..t.clone() }), Verdict::Cant(r) if r.contains("primary")));
        // Pushed, but origin is behind.
        let origin = root.join("origin.git");
        run_git(&root, &["init", "-q", "--bare", &origin.display().to_string()]);
        run_git(&repo, &["remote", "add", "origin", &origin.display().to_string()]);
        run_git(&repo, &["push", "-q", "origin", "feature/x~1:refs/heads/feature/x"]);
        run_git(&repo, &["fetch", "-q", "origin"]);
        assert!(matches!(branch_verdict(&t, true), Verdict::Warn { warning, .. } if warning == "1 commit not pushed to origin/feature/x"), "{:?}", branch_verdict(&t, true));
        run_git(&repo, &["push", "-q", "origin", "feature/x"]);
        run_git(&repo, &["fetch", "-q", "origin"]);
        assert_eq!(branch_verdict(&t, true), Verdict::Go(Some("it is on origin".into())));
        let (_, br, lines) = preview(&[(None, t.clone())], true);
        assert!(br.present && br.can && br.warning.is_none(), "{br:?}");
        assert_eq!(lines, ["origin/feature/x stays on the server"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_folder_and_branch_steps_keep_what_would_be_lost_unless_forced() {
        let root = std::env::temp_dir().join(format!("tt-delete-steps-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (repo, tree, t) = repo(&root);
        // node_modules linked to a canary outside: the link goes, the canary stays.
        std::fs::write(repo.join(".git/info/exclude"), "node_modules\n").unwrap();
        let canary = root.join("store");
        std::fs::create_dir_all(&canary).unwrap();
        std::fs::write(canary.join("keep.js"), "k").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&canary, tree.join("node_modules")).unwrap();
        std::fs::write(tree.join("dirty.txt"), "x").unwrap();
        let j = FolderJob { target: &t, card: "TT-1", title: "x", job: "j1", force: false, patience: Duration::from_secs(1), backup: true };
        let o = remove_folder(&j, &mut |_| {}).unwrap();
        assert_eq!(o.kept.as_deref(), Some("kept the folder: 1 file not committed"));
        assert!(tree.exists());
        let j = FolderJob { force: true, ..j };
        let o = remove_folder(&j, &mut |_| {}).unwrap();
        assert!(o.kept.is_none() && o.backup.as_ref().unwrap().changes.is_some(), "{o:?}");
        assert!(!tree.exists() && !remove_tree::deleting_name(&tree, "j1").exists());
        assert!(canary.join("keep.js").exists());
        assert!(!git(&repo, &["worktree", "list"]).unwrap().contains("app.task"));
        // Again: already gone, done.
        assert!(remove_folder(&j, &mut |_| {}).unwrap().kept.is_none());
        // The branch: kept without force, backed up and deleted with it.
        let o = delete_branch(&t, "TT-1", "x", "j1", false, true, None).unwrap();
        assert_eq!(o.kept.as_deref(), Some("kept the branch: 3 commits that are only here"));
        let o = delete_branch(&t, "TT-1", "x", "j1", true, true, None).unwrap();
        assert!(o.kept.is_none() && !g::exists(&repo, "refs/heads/feature/x"));
        assert_eq!(o.backup.as_ref().unwrap().commits, 3);
        assert!(g::exists(&repo, &crate::backup::ref_name("TT-1", "feature/x")));
        assert!(delete_branch(&t, "TT-1", "x", "j1", true, true, None).unwrap().kept.is_none(), "already gone: done");
        let _ = std::fs::remove_dir_all(&root);
    }
}

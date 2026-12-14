//! Cleaning up a finished task (PLAN.md, 6.1 #2 and #9; build step 10): its worktree (only
//! one TaskTrail made), its local branch once the work is in a destination, the helper
//! branches of "only its own commits", and its port block. `origin` is never touched.

use std::path::{Path, PathBuf};

use anyhow::Result;
use tasktrail_core::proc::git;

use crate::git as g;
use crate::ports::Registry;

/// One repo's part of a task.
#[derive(Debug, Clone)]
pub struct Target {
    /// The repo's primary checkout.
    pub repo: PathBuf,
    pub branch: String,
    pub worktree: Option<PathBuf>,
    /// TaskTrail made the worktree (only those are removed).
    pub created: bool,
    pub in_primary: bool,
    /// `<task>-only-<dest>` branches.
    pub helpers: Vec<String>,
    /// Where the work may be.
    pub destinations: Vec<String>,
    /// The work is in a destination even if the tip isn't (its commits were picked and
    /// nothing came after).
    pub landed_as_copies: bool,
    /// Other cards still working in the same worktree and branch (PLAN.md, 23.6): both
    /// stay until the last of them is done.
    pub shared_with: Vec<String>,
}

/// What a cleanup would do, or why it can't.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    pub steps: Vec<String>,
    pub blocked: Vec<String>,
}

fn landed_in(t: &Target) -> Option<String> {
    let tip = g::commit_of(&t.repo, &format!("refs/heads/{}", t.branch)).ok()?;
    t.destinations.iter().find_map(|d| {
        [d.clone(), format!("origin/{d}")]
            .into_iter()
            .find(|r| g::exists(&t.repo, r) && git(&t.repo, &["merge-base", "--is-ancestor", &tip, r]).is_ok())
    })
}

/// Uncommitted or untracked files (ignored ones don't count).
fn has_changes(tree: &Path) -> bool {
    git(tree, &["status", "--porcelain"]).map_or(true, |o| !o.trim().is_empty())
}

/// The steps, checked against git.
pub fn plan(t: &Target) -> Plan {
    let mut p = Plan::default();
    let name = t.repo.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    if !t.shared_with.is_empty() {
        let tree = t.worktree.as_ref().map(|w| format!("{} and ", w.display())).unwrap_or_default();
        p.steps.push(format!("{name}: keep {tree}{} ({} still work there)", t.branch, t.shared_with.join(", ")));
        for h in t.helpers.iter().filter(|h| g::exists(&t.repo, &format!("refs/heads/{h}"))) {
            p.steps.push(format!("{name}: delete the helper branch {h}"));
        }
        return p;
    }
    if let Some(tree) = t.worktree.as_ref().filter(|w| w.exists()) {
        if t.in_primary || !t.created {
            p.steps.push(format!("{name}: keep {} (TaskTrail didn't make it)", tree.display()));
        } else if has_changes(tree) {
            p.blocked.push(format!("{name}: {} has uncommitted changes", tree.display()));
        } else {
            p.steps.push(format!("{name}: remove the worktree {}", tree.display()));
        }
    }
    let branch_exists = g::exists(&t.repo, &format!("refs/heads/{}", t.branch));
    if branch_exists {
        if t.in_primary {
            p.blocked.push(format!("{name}: {} is the primary checkout's branch: switch it to another branch first", t.branch));
        } else if t.worktree.as_ref().is_some_and(|w| w.exists()) && !t.created {
            p.blocked.push(format!("{name}: {} is checked out in a worktree TaskTrail didn't make", t.branch));
        } else {
            match landed_in(t) {
                Some(d) => p.steps.push(format!("{name}: delete the local branch {} (it is in {d})", t.branch)),
                None if t.landed_as_copies => p.steps.push(format!("{name}: delete the local branch {} (its commits were picked into a destination)", t.branch)),
                None => p.blocked.push(format!("{name}: {} isn't in any destination branch yet", t.branch)),
            }
        }
        if g::exists(&t.repo, &format!("refs/remotes/origin/{}", t.branch)) {
            p.steps.push(format!("{name}: origin/{} stays (delete it on the server when you want)", t.branch));
        }
    }
    for h in t.helpers.iter().filter(|h| g::exists(&t.repo, &format!("refs/heads/{h}"))) {
        p.steps.push(format!("{name}: delete the helper branch {h}"));
    }
    p
}

/// Does it (after [`plan`] showed no blocker). Notes say what happened.
pub fn run(t: &Target, registry: Option<&Path>) -> Result<Vec<String>> {
    let p = plan(t);
    if let Some(b) = p.blocked.first() {
        anyhow::bail!("{b}");
    }
    let mut notes = Vec::new();
    if !t.shared_with.is_empty() {
        for h in t.helpers.iter().filter(|h| g::exists(&t.repo, &format!("refs/heads/{h}"))) {
            git(&t.repo, &["branch", "-D", h])?;
            notes.push(format!("deleted {h}"));
        }
        notes.push(format!("kept {} for {}", t.branch, t.shared_with.join(", ")));
        return Ok(notes);
    }
    if let Some(tree) = t.worktree.as_ref().filter(|w| w.exists() && t.created && !t.in_primary) {
        let s = tree.display().to_string();
        git(&t.repo, &["worktree", "remove", &s])?;
        let _ = git(&t.repo, &["worktree", "prune"]);
        notes.push(format!("removed {s}"));
    }
    if g::exists(&t.repo, &format!("refs/heads/{}", t.branch)) {
        git(&t.repo, &["branch", "-D", &t.branch])?;
        notes.push(format!("deleted {}", t.branch));
    }
    for h in t.helpers.iter().filter(|h| g::exists(&t.repo, &format!("refs/heads/{h}"))) {
        git(&t.repo, &["branch", "-D", h])?;
        notes.push(format!("deleted {h}"));
    }
    if let Some(path) = registry {
        if Registry::load(path)?.remove(&t.branch)? {
            notes.push(format!("freed the port block of {}", t.branch));
        }
    }
    Ok(notes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_git(dir: &Path, args: &[&str]) {
        git(dir, args).unwrap();
    }

    #[test]
    fn cleans_up_only_what_is_safe() {
        let root = std::env::temp_dir().join(format!("tt-cleanup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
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
        std::fs::write(tree.join("b.txt"), "b").unwrap();
        run_git(&tree, &["add", "."]);
        run_git(&tree, &["commit", "-qm", "task"]);
        let registry = root.join("port-blocks.txt");
        std::fs::write(&registry, "other 3 10\nfeature/x 7 10\n").unwrap();
        let t = Target {
            repo: repo.clone(),
            branch: "feature/x".into(),
            worktree: Some(tree.clone()),
            created: true,
            in_primary: false,
            helpers: vec!["feature/x-only-main".into()],
            destinations: vec!["main".into()],
            landed_as_copies: false,
            shared_with: vec![],
        };
        // Another card still works there: the worktree and the branch stay, unmerged or not.
        let shared = Target { shared_with: vec!["TT-2".into()], ..t.clone() };
        let p = plan(&shared);
        assert!(p.blocked.is_empty() && p.steps[0].contains("keep") && p.steps[0].contains("TT-2"), "{p:?}");
        assert!(run(&shared, Some(&registry)).unwrap().iter().any(|n| n.contains("kept feature/x")));
        assert!(tree.exists() && g::exists(&repo, "refs/heads/feature/x"));
        // Not merged yet: blocked.
        let p = plan(&t);
        assert!(p.blocked.iter().any(|b| b.contains("isn't in any destination")), "{p:?}");
        assert!(run(&t, Some(&registry)).is_err());
        // Merged, but the worktree has changes: blocked.
        run_git(&repo, &["merge", "-q", "--no-ff", "-m", "merge", "feature/x"]);
        std::fs::write(tree.join("c.txt"), "dirty").unwrap();
        assert!(plan(&t).blocked.iter().any(|b| b.contains("uncommitted")));
        std::fs::remove_file(tree.join("c.txt")).unwrap();
        let p = plan(&t);
        assert!(p.blocked.is_empty() && p.steps.iter().any(|s| s.contains("it is in main")), "{p:?}");
        let notes = run(&t, Some(&registry)).unwrap();
        assert!(!tree.exists() && !g::exists(&repo, "refs/heads/feature/x"), "{notes:?}");
        assert_eq!(std::fs::read_to_string(&registry).unwrap(), "other 3 10\n");
        // A worktree TaskTrail didn't make is kept, and its branch with it.
        let mine = root.join("app.mine");
        run_git(&repo, &["worktree", "add", "-q", "-b", "feature/y", &mine.display().to_string()]);
        let y = Target { branch: "feature/y".into(), worktree: Some(mine.clone()), created: false, helpers: vec![], ..t };
        let p = plan(&y);
        assert!(p.steps[0].contains("keep") && p.blocked[0].contains("didn't make"), "{p:?}");
        let _ = std::fs::remove_dir_all(&root);
    }
}

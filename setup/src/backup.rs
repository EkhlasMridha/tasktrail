//! Backups of unsaved work before a delete (PLAN-32, 32.3.3, decision 5).
//!
//! Before a job deletes a branch whose work is only here, or a worktree with uncommitted
//! changes, it writes a hidden local ref: `refs/tasktrail/deleted/<card>/<branch>` (the
//! branch tip) and `…/<branch>-changes` (the changes as a stash commit). Git's default
//! push sends only branches and tags, so these refs never reach origin, and because a ref
//! points at them `git gc` keeps the commits. **`u`** in the Background window, or
//! `tasktrail deleted restore`, brings the branch back.

use std::path::Path;

use anyhow::{Context, Result};
use tasktrail_core::jobs::Backup;
use tasktrail_core::proc::{command, git, run};

use crate::git as g;

/// The ref that keeps a deleted branch's tip.
pub fn ref_name(card: &str, branch: &str) -> String {
    format!("refs/tasktrail/deleted/{card}/{branch}")
}

/// The ref that keeps a deleted worktree's uncommitted changes.
pub fn changes_ref(card: &str, branch: &str) -> String {
    format!("{}-changes", ref_name(card, branch))
}

/// Keeps the branch tip. Returns it.
pub fn keep_branch(repo: &Path, card: &str, branch: &str) -> Result<String> {
    let tip = g::commit_of(repo, &format!("refs/heads/{branch}"))?;
    git(repo, &["update-ref", &ref_name(card, branch), &tip])?;
    Ok(tip)
}

/// Keeps the worktree's uncommitted and untracked files as a stash commit (`git stash`
/// shape: the work commit has HEAD and an index commit as parents), built in a temporary
/// index so the worktree's own index is left alone. Ignored files aren't kept. Returns the
/// commit, or `None` when there was nothing to keep.
pub fn keep_changes(worktree: &Path, repo: &Path, card: &str, branch: &str) -> Result<Option<String>> {
    if git(worktree, &["status", "--porcelain"])?.trim().is_empty() {
        return Ok(None);
    }
    let head = git(worktree, &["rev-parse", "HEAD"])?.trim().to_string();
    let git_dir = git(worktree, &["rev-parse", "--absolute-git-dir"])?.trim().to_string();
    let index = Path::new(&git_dir).join(format!("tasktrail-keep-{}.index", std::process::id()));
    let with_index = |args: &[&str]| -> Result<String> {
        let mut c = command("git");
        c.arg("-C").arg(worktree).args(args).env("GIT_INDEX_FILE", &index);
        run(c, std::time::Duration::from_secs(600))
    };
    let result = (|| -> Result<String> {
        with_index(&["read-tree", "HEAD"])?;
        with_index(&["add", "-A"])?;
        let tree = with_index(&["write-tree"])?.trim().to_string();
        let msg = format!("TaskTrail: {card}'s uncommitted changes, kept when the card was deleted");
        let i = git(worktree, &["commit-tree", &tree, "-p", &head, "-m", &format!("index on {branch}: {msg}")])?.trim().to_string();
        let w = git(worktree, &["commit-tree", &tree, "-p", &head, "-p", &i, "-m", &format!("On {branch}: {msg}")])?.trim().to_string();
        git(repo, &["update-ref", &changes_ref(card, branch), &w])?;
        Ok(w)
    })();
    let _ = std::fs::remove_file(&index);
    result.map(Some)
}

/// Brings a deleted branch back: under its old name, or `<branch>-restored` when that is
/// taken. Kept changes become a stash entry (`git stash list`), to apply in the branch's
/// worktree once there is one. The backup refs go. Returns the branch name and notes.
pub fn restore(b: &Backup, as_name: Option<&str>) -> Result<(String, Vec<String>)> {
    let repo = Path::new(&b.repo);
    let mut name = as_name.unwrap_or(&b.branch).to_string();
    if g::exists(repo, &format!("refs/heads/{name}")) {
        if as_name.is_some() {
            anyhow::bail!("a branch {name} already exists");
        }
        let base = format!("{}-restored", b.branch);
        name = base.clone();
        let mut n = 2;
        while g::exists(repo, &format!("refs/heads/{name}")) {
            name = format!("{base}-{n}");
            n += 1;
        }
    }
    git(repo, &["branch", &name, &b.tip]).with_context(|| format!("making {name} again"))?;
    let mut notes = vec![format!("{} is back as {name}", b.branch)];
    if let Some(w) = &b.changes {
        git(repo, &["stash", "store", "-m", &format!("TaskTrail: {}'s uncommitted changes ({})", b.card, b.branch), w]).context("keeping the changes as a stash entry")?;
        notes.push(format!("its uncommitted changes are a stash entry: in a worktree of {name} (w), run `git stash pop`"));
    }
    forget(b);
    Ok((name, notes))
}

/// Removes the backup refs (now, or when they are older than the setting).
pub fn forget(b: &Backup) {
    let repo = Path::new(&b.repo);
    let _ = git(repo, &["update-ref", "-d", &ref_name(&b.card, &b.branch)]);
    if b.changes.is_some() {
        let _ = git(repo, &["update-ref", "-d", &changes_ref(&b.card, &b.branch)]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_git(dir: &Path, args: &[&str]) {
        git(dir, args).unwrap();
    }

    #[test]
    fn keeps_and_restores_a_branch_and_its_changes() {
        let root = std::env::temp_dir().join(format!("tt-backup-{}", std::process::id()));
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
        std::fs::write(tree.join("a.txt"), "changed").unwrap();
        std::fs::write(tree.join("new.txt"), "untracked").unwrap();

        let tip = keep_branch(&repo, "TT-1", "feature/x").unwrap();
        let w = keep_changes(&tree, &repo, "TT-1", "feature/x").unwrap().unwrap();
        // The worktree's own index is untouched.
        assert!(git(&tree, &["diff", "--cached", "--name-only"]).unwrap().trim().is_empty());
        // The refs aren't branches: a default push never sends them.
        assert!(!git(&repo, &["for-each-ref", "refs/heads"]).unwrap().contains("tasktrail"));
        run_git(&repo, &["worktree", "remove", "--force", &tree.display().to_string()]);
        run_git(&repo, &["branch", "-D", "feature/x"]);
        // The commits survive a gc because the refs point at them.
        run_git(&repo, &["gc", "-q", "--prune=now"]);

        let b = Backup { card: "TT-1".into(), title: "x".into(), repo: repo.display().to_string(), branch: "feature/x".into(), tip: tip.clone(), changes: Some(w), commits: 1, at: 0, job: "j".into() };
        let (name, notes) = restore(&b, None).unwrap();
        assert_eq!(name, "feature/x");
        assert_eq!(g::commit_of(&repo, "refs/heads/feature/x").unwrap(), tip);
        assert!(notes.iter().any(|n| n.contains("git stash pop")), "{notes:?}");
        assert!(!g::exists(&repo, &ref_name("TT-1", "feature/x")));
        // The changes come back with `git stash pop` in a worktree of the branch.
        run_git(&repo, &["worktree", "add", "-q", &tree.display().to_string(), "feature/x"]);
        run_git(&tree, &["stash", "pop", "-q"]);
        assert_eq!(std::fs::read_to_string(tree.join("a.txt")).unwrap(), "changed");
        assert_eq!(std::fs::read_to_string(tree.join("new.txt")).unwrap(), "untracked");

        // The name taken: it comes back as -restored.
        let tip2 = keep_branch(&repo, "TT-2", "feature/x").unwrap();
        let b2 = Backup { card: "TT-2".into(), tip: tip2, changes: None, ..b };
        assert_eq!(restore(&b2, None).unwrap().0, "feature/x-restored");
        let _ = std::fs::remove_dir_all(&root);
    }
}

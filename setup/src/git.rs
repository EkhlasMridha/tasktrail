//! The git facts a workspace needs: branches, worktrees, fork points.

use std::path::Path;

use anyhow::Result;
use tasktrail_core::proc::git;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worktree {
    pub path: String,
    pub branch: Option<String>,
}

/// Every worktree of the repo, the primary checkout first.
pub fn worktrees(dir: &Path) -> Result<Vec<Worktree>> {
    // Another git program (the user's own, or a worktree being made) may be writing a file
    // under `.git/worktrees/` this very moment: git then fails reading it. Up to three
    // more tries, after 100, 300 and 900 ms (PLAN-34 34.3.7 item 2).
    let mut waits = [100u64, 300, 900].into_iter();
    // TaskTrail's own worktree steps take turns (PLAN-34 34.3.7): the retry is for others.
    let _turn = crate::repo_lane::turn(dir);
    let out = loop {
        match git(dir, &["worktree", "list", "--porcelain"]) {
            Ok(out) => break out,
            Err(e) if is_worktree_race(&format!("{e:#}")) => match waits.next() {
                Some(ms) => std::thread::sleep(std::time::Duration::from_millis(ms)),
                None => return Err(e),
            },
            Err(e) => return Err(e),
        }
    };
    let mut list = Vec::new();
    let mut current: Option<Worktree> = None;
    for line in out.lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            list.extend(current.take());
            current = Some(Worktree { path: p.to_string(), branch: None });
        } else if let Some(b) = line.strip_prefix("branch refs/heads/") {
            if let Some(w) = current.as_mut() {
                w.branch = Some(b.to_string());
            }
        }
    }
    list.extend(current);
    Ok(list)
}

/// Git failed reading one of its worktree records, as it does while another git program
/// writes it (a `locked` or `gitdir` file half written).
fn is_worktree_race(message: &str) -> bool {
    let m = message.to_lowercase();
    m.contains("worktrees") && (m.contains("locked") || m.contains("gitdir") || m.contains("unable to read") || m.contains("failed to read") || m.contains("no such file"))
}

pub fn worktree_of(dir: &Path, branch: &str) -> Result<Option<Worktree>> {
    Ok(worktrees(dir)?.into_iter().find(|w| w.branch.as_deref() == Some(branch)))
}

pub fn local_branches(dir: &Path) -> Result<Vec<String>> {
    let out = git(dir, &["for-each-ref", "--format=%(refname:short)", "--sort=-committerdate", "refs/heads"])?;
    Ok(out.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect())
}

/// Branches on `origin`, without the `origin/` part.
pub fn remote_branches(dir: &Path) -> Result<Vec<String>> {
    let out = git(dir, &["for-each-ref", "--format=%(refname:short)", "--sort=-committerdate", "refs/remotes/origin"])?;
    Ok(out
        .lines()
        .filter_map(|l| l.trim().strip_prefix("origin/"))
        .filter(|b| *b != "HEAD" && !b.is_empty())
        .map(String::from)
        .collect())
}

pub fn has_origin(dir: &Path) -> bool {
    git(dir, &["remote", "get-url", "origin"]).is_ok()
}

pub fn exists(dir: &Path, reference: &str) -> bool {
    git(dir, &["rev-parse", "--verify", "--quiet", &format!("{reference}^{{commit}}")]).is_ok()
}

pub fn commit_of(dir: &Path, reference: &str) -> Result<String> {
    Ok(git(dir, &["rev-parse", &format!("{reference}^{{commit}}")])?.trim().to_string())
}

/// The local branch, else `origin/<branch>`; `None` when neither exists.
pub fn resolve(dir: &Path, branch: &str) -> Option<String> {
    if exists(dir, &format!("refs/heads/{branch}")) {
        Some(branch.to_string())
    } else if exists(dir, &format!("refs/remotes/origin/{branch}")) {
        Some(format!("origin/{branch}"))
    } else {
        None
    }
}

/// The candidate `branch` came from most likely: the one it is fewest commits ahead of
/// (as vivasync's `branchOrigin`), with the commit they share.
pub fn fork_point(dir: &Path, branch: &str, candidates: &[String]) -> Option<(String, String)> {
    let mut best: Option<(u64, String, String)> = None;
    for c in candidates {
        if c == branch {
            continue;
        }
        let Some(base) = resolve(dir, c) else { continue };
        let Ok(count) = git(dir, &["rev-list", "--count", &format!("{base}..{branch}")]) else { continue };
        let Ok(count) = count.trim().parse::<u64>() else { continue };
        let Ok(commit) = git(dir, &["merge-base", &base, branch]) else { continue };
        if best.as_ref().is_none_or(|(n, _, _)| count < *n) {
            best = Some((count, c.clone(), commit.trim().to_string()));
        }
    }
    best.map(|(_, b, c)| (b, c))
}

/// Brings a source branch up to date with `origin` before a branch is made from it
/// (PLAN.md, Step 2, option B). Only fast-forwards; returns a note when it couldn't.
pub fn update_source(dir: &Path, source: &str) -> Option<String> {
    if !has_origin(dir) {
        return None;
    }
    if let Err(e) = git(dir, &["fetch", "--quiet", "origin", source]) {
        return Some(format!("couldn't fetch {source}: {}", first_line(&e.to_string())));
    }
    if !exists(dir, &format!("refs/heads/{source}")) {
        return None; // Made from origin/<source>, which is now current.
    }
    // Checked out somewhere: fast-forward there; else move the branch directly.
    let result = match worktree_of(dir, source) {
        Ok(Some(w)) => git(Path::new(&w.path), &["merge", "--ff-only", "--quiet", &format!("origin/{source}")]).map(|_| ()),
        _ => git(dir, &["fetch", "--quiet", "origin", &format!("{source}:{source}")]).map(|_| ()),
    };
    result.err().map(|e| format!("{source} not fast-forwarded ({}); using it as it is", first_line(&e.to_string())))
}

fn first_line(s: &str) -> &str {
    s.lines().find(|l| !l.trim().is_empty()).unwrap_or(s).trim()
}

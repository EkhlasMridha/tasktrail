//! Every branch tip of a repo, and which branches each destination holds, from a few git
//! processes instead of five to seven per card (PLAN-34 34.3.2).
//!
//! `git for-each-ref` lists every branch tip, local and `origin`, in one process; per
//! destination `D`, `git for-each-ref --merged=D refs/heads` lists the branches whose tip is
//! in `D`, which is exactly what `merge-base --is-ancestor <tip> D` asked per card. A card's
//! presence in `D` is then a lookup.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::Result;
use tasktrail_core::proc::git;

use crate::merge::Presence;

/// A repo's branch tips and what its destinations hold, at one moment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitSnapshot {
    /// `refs/heads/<b>` and `refs/remotes/origin/<b>` → commit.
    pub tips: HashMap<String, String>,
    /// Destination as git was asked (`dev`, `origin/dev`) → the local branches it holds.
    pub merged: HashMap<String, HashSet<String>>,
    /// The destination's tip when its `merged` was listed (to know it can be kept).
    pub merged_at: HashMap<String, String>,
}

impl GitSnapshot {
    /// Reads the tips, then lists what each destination holds. `last`, the previous
    /// snapshot of the same repo, keeps a destination's list when neither it nor any
    /// branch moved since (34.3.2 item 3): then the check costs one git process.
    pub fn take(dir: &Path, destinations: &[String], last: Option<&GitSnapshot>) -> Result<GitSnapshot> {
        let out = git(dir, &["for-each-ref", "--format=%(refname) %(objectname)", "refs/heads", "refs/remotes/origin"])?;
        let tips: HashMap<String, String> = out
            .lines()
            .filter_map(|l| {
                let (name, commit) = l.trim().rsplit_once(' ')?;
                Some((name.to_string(), commit.to_string()))
            })
            .collect();
        // Any local branch moved, appeared or went: a kept list could be wrong for it.
        let heads_same = last.is_some_and(|l| {
            let heads = |t: &HashMap<String, String>| t.iter().filter(|(k, _)| k.starts_with("refs/heads/")).map(|(k, v)| (k.clone(), v.clone())).collect::<HashMap<_, _>>();
            heads(&l.tips) == heads(&tips)
        });
        let mut snap = GitSnapshot { tips, ..Default::default() };
        for d in destinations {
            for name in [d.clone(), format!("origin/{d}")] {
                let Some(at) = snap.resolve(&name) else { continue };
                if let Some(l) = last.filter(|_| heads_same) {
                    if l.merged_at.get(&name) == Some(&at) {
                        if let Some(set) = l.merged.get(&name) {
                            snap.merged.insert(name.clone(), set.clone());
                            snap.merged_at.insert(name, at);
                            continue;
                        }
                    }
                }
                let out = git(dir, &["for-each-ref", "--format=%(refname)", &format!("--merged={name}"), "refs/heads"])?;
                let set = out.lines().filter_map(|l| l.trim().strip_prefix("refs/heads/")).map(str::to_string).collect();
                snap.merged.insert(name.clone(), set);
                snap.merged_at.insert(name, at);
            }
        }
        Ok(snap)
    }

    /// The commit of a destination as named (`dev` is the local branch, `origin/dev` the
    /// remote one), when the snapshot has it.
    fn resolve(&self, name: &str) -> Option<String> {
        match name.strip_prefix("origin/") {
            Some(b) if !self.tips.contains_key(&format!("refs/heads/{name}")) => self.tips.get(&format!("refs/remotes/origin/{b}")).cloned(),
            _ => self.tips.get(&format!("refs/heads/{name}")).cloned(),
        }
    }

    /// A local branch's tip.
    pub fn tip(&self, branch: &str) -> Option<&str> {
        self.tips.get(&format!("refs/heads/{branch}")).map(String::as_str)
    }

    /// `origin/<branch>`'s tip.
    pub fn origin_tip(&self, branch: &str) -> Option<&str> {
        self.tips.get(&format!("refs/remotes/origin/{branch}")).map(String::as_str)
    }

    /// As [`crate::merge::presence`]: whether `task`'s tip is in each destination, `None`
    /// when it has no commits past `fork`. `None` too when the task isn't a local branch
    /// of this snapshot: the caller asks git, as before.
    pub fn presence(&self, task: &str, fork: Option<&str>, destinations: &[String]) -> Option<Option<Vec<(String, Presence)>>> {
        let tip = self.tip(task)?;
        if fork.is_some_and(|f| f == tip) {
            return Some(None);
        }
        let holds = |name: &str| self.merged.get(name).is_some_and(|s| s.contains(task));
        Some(Some(destinations.iter().map(|d| (d.clone(), Presence { local: holds(d), origin: holds(&format!("origin/{d}")) })).collect()))
    }

    /// The local branches whose tip differs from `last`'s (moved, new or gone).
    pub fn moved_since(&self, last: &GitSnapshot) -> HashSet<String> {
        let heads = |t: &HashMap<String, String>| t.iter().filter_map(|(k, v)| Some((k.strip_prefix("refs/heads/")?.to_string(), v.clone()))).collect::<HashMap<_, _>>();
        let (now, before) = (heads(&self.tips), heads(&last.tips));
        now.iter().filter(|(k, v)| before.get(*k) != Some(*v)).map(|(k, _)| k.clone()).chain(before.keys().filter(|k| !now.contains_key(*k)).cloned()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::merge;

    fn run(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git").current_dir(dir).args(args).env_remove("TASKTRAIL_GUARD").output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    fn commit(dir: &Path, file: &str) {
        std::fs::write(dir.join(file), file).unwrap();
        run(dir, &["add", file]);
        run(dir, &["commit", "-q", "-m", file]);
    }

    /// PLAN-34 34.5: the snapshot gives the same presence as asking git per card, for
    /// branches merged, not merged, at their fork point, picked into a destination, only
    /// on origin, and with a destination deleted.
    #[test]
    fn the_snapshot_answers_as_git_does_per_card() {
        let root = std::env::temp_dir().join(format!("tt-snapshot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (origin, dir) = (root.join("origin.git"), root.join("repo"));
        std::fs::create_dir_all(&dir).unwrap();
        run(&root, &["init", "-q", "--bare", origin.to_str().unwrap()]);
        run(&dir, &["init", "-q", "-b", "main"]);
        run(&dir, &["config", "user.name", "t"]);
        run(&dir, &["config", "user.email", "t@t"]);
        run(&dir, &["remote", "add", "origin", origin.to_str().unwrap()]);
        commit(&dir, "base");
        run(&dir, &["branch", "dev"]);
        run(&dir, &["branch", "staging"]);
        // merged: in dev, pushed.
        run(&dir, &["checkout", "-q", "-b", "merged"]);
        commit(&dir, "m");
        run(&dir, &["checkout", "-q", "dev"]);
        run(&dir, &["merge", "-q", "--no-ff", "-m", "merge", "merged"]);
        run(&dir, &["push", "-q", "origin", "dev", "main"]);
        // only-local: merged into dev after the push.
        run(&dir, &["checkout", "-q", "-b", "later", "main"]);
        commit(&dir, "l");
        run(&dir, &["checkout", "-q", "dev"]);
        run(&dir, &["merge", "-q", "--no-ff", "-m", "merge later", "later"]);
        // not merged.
        run(&dir, &["checkout", "-q", "-b", "open", "main"]);
        commit(&dir, "o");
        // at its fork point.
        run(&dir, &["branch", "fresh", "main"]);
        // picked: its commit copied into staging.
        run(&dir, &["checkout", "-q", "-b", "picked", "main"]);
        commit(&dir, "p");
        let p = git(&dir, &["rev-parse", "picked"]).unwrap();
        run(&dir, &["checkout", "-q", "staging"]);
        run(&dir, &["cherry-pick", p.trim()]);
        run(&dir, &["checkout", "-q", "main"]);
        let main_tip = git(&dir, &["rev-parse", "main"]).unwrap().trim().to_string();
        let dests: Vec<String> = ["dev", "staging", "gone", "main"].iter().map(|s| s.to_string()).collect();
        let snap = GitSnapshot::take(&dir, &dests, None).unwrap();
        for task in ["merged", "later", "open", "fresh", "picked"] {
            let fork = (task == "fresh").then_some(main_tip.as_str());
            assert_eq!(snap.presence(task, fork, &dests), Some(merge::presence(&dir, task, fork, &dests)), "{task}");
        }
        // A branch only on origin is not a local branch: the caller asks git.
        assert_eq!(snap.presence("nowhere", None, &dests), None);
        // Nothing moved: the lists are kept, and one git process is enough.
        let before = tasktrail_core::metrics::git_here();
        let again = GitSnapshot::take(&dir, &dests, Some(&snap)).unwrap();
        assert_eq!(tasktrail_core::metrics::git_here() - before, 1);
        assert_eq!(again, snap);
        // A branch moves: the lists are made again, and it is the one that moved.
        run(&dir, &["checkout", "-q", "open"]);
        commit(&dir, "o2");
        let moved = GitSnapshot::take(&dir, &dests, Some(&snap)).unwrap();
        assert_eq!(moved.moved_since(&snap), HashSet::from(["open".to_string()]));
        let _ = std::fs::remove_dir_all(&root);
    }
}

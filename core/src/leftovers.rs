//! What is left uncommitted in a worktree, without the caches that tools write there by
//! themselves. Such a file is nobody's work: no commit takes it, so nothing may wait for it
//! (a `tsconfig.tsbuildinfo` from the Reviewer's type check held a whole queue).

use std::path::Path;

use anyhow::Result;

/// Names of files and folders that tools leave behind.
const CACHES: [&str; 12] = [
    ".DS_Store", ".coverage", ".eslintcache", ".mypy_cache", ".parcel-cache", ".phpunit.result.cache", ".pytest_cache", ".ruff_cache", ".stylelintcache", ".turbo", "Thumbs.db", "__pycache__",
];

/// Whether an untracked file is a tool's cache: by its own name, or a folder it is in.
fn is_cache(path: &str) -> bool {
    path.split('/').any(|part| CACHES.contains(&part) || part.ends_with(".tsbuildinfo") || part.ends_with(".pyc"))
}

/// The changed files in `git status --porcelain -z`. A cache git tracks counts as a change.
fn parse(status: &str) -> Vec<String> {
    let mut out = vec![];
    let mut entries = status.split('\0').filter(|e| !e.is_empty());
    while let Some(e) = entries.next() {
        let (Some(state), Some(path)) = (e.get(..2), e.get(3..)) else { continue };
        // A renamed file's old name comes after it, as an entry of its own.
        if state.contains(['R', 'C']) {
            entries.next();
        }
        if state != "??" || !is_cache(path) {
            out.push(path.to_string());
        }
    }
    out
}

/// The files with work that isn't committed: changed ones, and new ones that aren't caches.
pub fn uncommitted_work(worktree: &Path) -> Result<Vec<String>> {
    Ok(parse(&crate::proc::git(worktree, &["status", "--porcelain", "-z"])?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caches_are_not_work() {
        let status = "?? tsconfig.tsbuildinfo\0?? tools/__pycache__/\0?? .eslintcache\0";
        assert!(parse(status).is_empty());
        let status = "?? tsconfig.tsbuildinfo\0 M src/a.ts\0R  new.ts\0old.ts\0?? src/b c.ts\0 M web/tsconfig.tsbuildinfo\0";
        assert_eq!(parse(status), ["src/a.ts", "new.ts", "src/b c.ts", "web/tsconfig.tsbuildinfo"], "tracked files always count");
        assert!(parse("").is_empty());
    }
}

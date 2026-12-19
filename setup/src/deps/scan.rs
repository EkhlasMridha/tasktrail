//! Finding the Node projects in a worktree (PLAN-31, 31.3.12).

use std::path::Path;

use tasktrail_core::settings::DepsSettings;

use super::detect::Detected;

/// The Node projects in a worktree, relative to it (empty: the root): the folders in
/// `deps.paths`, else the root when it has a `package.json`.
pub fn node_projects(worktree: &Path, deps: &DepsSettings) -> Vec<String> {
    if !deps.paths.is_empty() {
        return deps.paths.iter().map(|p| p.trim().trim_matches(['/', '\\']).replace('\\', "/")).filter(|p| p != ".").collect();
    }
    if worktree.join("package.json").is_file() {
        vec![String::new()]
    } else {
        vec![]
    }
}

/// A workspace's package folders, relative to its root.
pub fn workspace_dirs(_det: &Detected) -> Vec<String> {
    vec![]
}

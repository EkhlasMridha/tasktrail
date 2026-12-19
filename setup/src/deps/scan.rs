//! Finding the Node projects in a worktree and the packages of a workspace (PLAN-31,
//! 31.3.12).

use std::path::{Path, PathBuf};

use serde_json::Value;
use tasktrail_core::settings::DepsSettings;

use super::detect::{package_json, Detected};

const LOCKFILES: [&str; 6] = ["package-lock.json", "npm-shrinkwrap.json", "yarn.lock", "pnpm-lock.yaml", "bun.lock", "bun.lockb"];

fn has_lockfile(dir: &Path) -> bool {
    LOCKFILES.iter().any(|f| dir.join(f).is_file())
}

/// The Node projects in a worktree, relative to it with `/` (empty: the root): the folders
/// in `deps.paths`, else every folder with a `package.json` and a lockfile next to it, up
/// to `deps.scan_depth` folders deep, leaving out `node_modules`, hidden folders and
/// folders git ignores. A workspace's packages (no lockfile of their own) belong to it.
pub fn node_projects(worktree: &Path, deps: &DepsSettings) -> Vec<String> {
    if !deps.paths.is_empty() {
        return deps
            .paths
            .iter()
            .map(|p| p.trim().trim_matches(['/', '\\']).replace('\\', "/"))
            .map(|p| if p == "." { String::new() } else { p })
            .collect();
    }
    let mut found = Vec::new();
    let mut candidates: Vec<(String, usize)> = vec![(String::new(), 0)];
    while let Some((rel, depth)) = candidates.pop() {
        let here = if rel.is_empty() { worktree.to_path_buf() } else { worktree.join(&rel) };
        if here.join("package.json").is_file() && has_lockfile(&here) {
            found.push(rel.clone());
        }
        if depth >= deps.scan_depth as usize {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&here) else { continue };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name == "node_modules" || name.starts_with('.') || !e.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let child = if rel.is_empty() { name } else { format!("{rel}/{name}") };
            candidates.push((child, depth + 1));
        }
    }
    let ignored = ignored(worktree, &found);
    let mut out: Vec<String> = found.into_iter().filter(|f| f.is_empty() || !ignored.contains(f)).collect();
    out.sort();
    out
}

/// Which of `rels` git ignores (one `git check-ignore` call).
fn ignored(worktree: &Path, rels: &[String]) -> Vec<String> {
    let list: Vec<&String> = rels.iter().filter(|r| !r.is_empty()).collect();
    if list.is_empty() {
        return vec![];
    }
    use std::io::Write;
    let mut cmd = tasktrail_core::proc::command("git");
    cmd.arg("-C").arg(worktree).args(["check-ignore", "--stdin"]).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null());
    let Ok(mut child) = cmd.spawn() else { return vec![] };
    if let Some(mut stdin) = child.stdin.take() {
        for r in &list {
            let _ = writeln!(stdin, "{r}/");
        }
    }
    let Ok(out) = child.wait_with_output() else { return vec![] };
    String::from_utf8_lossy(&out.stdout).lines().map(|l| l.trim().trim_end_matches('/').to_string()).collect()
}

/// The `workspaces` globs of a `package.json`: an array, or `{ "packages": [...] }`.
fn globs(pkg: &Value) -> Vec<String> {
    let w = match pkg.get("workspaces") {
        Some(Value::Array(a)) => a.clone(),
        Some(Value::Object(o)) => o.get("packages").and_then(Value::as_array).cloned().unwrap_or_default(),
        _ => vec![],
    };
    w.iter().filter_map(Value::as_str).map(|s| s.trim().trim_start_matches("./").trim_end_matches('/').to_string()).filter(|s| !s.is_empty() && !s.starts_with('!')).collect()
}

/// A workspace's package folders, relative to its root, sorted: the folders its
/// `workspaces` globs match (`packages/*`, `apps/**`, `tools/cli`) that hold a
/// `package.json`.
pub fn workspace_dirs(det: &Detected) -> Vec<String> {
    let Some(pkg) = package_json(&det.dir) else { return vec![] };
    let mut out = Vec::new();
    for g in globs(&pkg) {
        let parts: Vec<&str> = g.split('/').collect();
        expand(&det.dir, PathBuf::new(), &parts, &mut out);
    }
    out.sort();
    out.dedup();
    out
}

fn expand(root: &Path, at: PathBuf, parts: &[&str], out: &mut Vec<String>) {
    let here = root.join(&at);
    let Some((first, rest)) = parts.split_first() else {
        if here.join("package.json").is_file() && !at.as_os_str().is_empty() {
            out.push(at.to_string_lossy().replace('\\', "/"));
        }
        return;
    };
    let children = || -> Vec<String> {
        std::fs::read_dir(&here)
            .map(|d| {
                d.flatten()
                    .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                    .map(|e| e.file_name().to_string_lossy().to_string())
                    .filter(|n| n != "node_modules" && !n.starts_with('.'))
                    .collect()
            })
            .unwrap_or_default()
    };
    match *first {
        "**" => {
            // Zero or more folders.
            expand(root, at.clone(), rest, out);
            for c in children() {
                expand(root, at.join(&c), parts, out);
            }
        }
        p if p.contains('*') => {
            for c in children().into_iter().filter(|c| tasktrail_core::rules::text_matches(p, c)) {
                expand(root, at.join(&c), rest, out);
            }
        }
        p => expand(root, at.join(p), rest, out),
    }
}

/// The `node_modules` folders of a Node project that exist: its own, and each workspace
/// package's (relative to the project, `/`).
pub fn module_folders(det: &Detected) -> Vec<String> {
    let mut out = vec!["node_modules".to_string()];
    for w in workspace_dirs(det) {
        let f = format!("{w}/node_modules");
        if det.dir.join(&f).is_dir() {
            out.push(f);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::detect::detect;
    use super::*;

    #[test]
    fn finds_subfolder_projects_and_workspace_packages() {
        let d = std::env::temp_dir().join(format!("tt-scan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for dir in ["web", "server", "docs", "packages/ui", "packages/api", "apps/x/y", "web/node_modules/z", ".hidden"] {
            std::fs::create_dir_all(d.join(dir)).unwrap();
        }
        let pkg = |p: &str, text: &str| std::fs::write(d.join(p).join("package.json"), text).unwrap();
        let lock = |p: &str| std::fs::write(d.join(p).join("package-lock.json"), "{}").unwrap();
        pkg("web", "{}");
        lock("web");
        pkg("server", "{}");
        std::fs::write(d.join("server/yarn.lock"), "").unwrap();
        pkg("docs", "{}"); // no lockfile: not a project
        pkg("web/node_modules/z", "{}");
        lock("web/node_modules/z");
        pkg(".hidden", "{}");
        lock(".hidden");
        let deps = DepsSettings::default();
        assert_eq!(node_projects(&d, &deps), ["server", "web"]);
        // A workspace at the root.
        pkg("", r#"{"workspaces":["packages/*","apps/**"]}"#);
        lock("");
        pkg("packages/ui", "{}");
        pkg("packages/api", "{}");
        pkg("apps/x/y", "{}");
        assert_eq!(node_projects(&d, &deps), ["", "server", "web"]);
        let det = detect(&d).unwrap();
        assert_eq!(workspace_dirs(&det), ["apps/x/y", "packages/api", "packages/ui"]);
        std::fs::create_dir_all(d.join("packages/ui/node_modules")).unwrap();
        assert_eq!(module_folders(&det), ["node_modules", "packages/ui/node_modules"]);
        // Yarn's object form.
        pkg("", r#"{"workspaces":{"packages":["packages/ui"]}}"#);
        assert_eq!(workspace_dirs(&detect(&d).unwrap()), ["packages/ui"]);
        // Folders set by hand win.
        let set = DepsSettings { paths: vec!["./".into(), "web".into()], ..DepsSettings::default() };
        assert_eq!(node_projects(&d, &set), ["", "web"]);
        let _ = std::fs::remove_dir_all(&d);
    }
}

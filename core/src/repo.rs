//! Finding the git repo a path belongs to, and its project id (PLAN.md, Step 9: storage).
//!
//! The id comes from the `origin` remote (host + path, as prdigger keys its repos), so every
//! clone and worktree of a repo finds the same project. Without a remote, a hash of the
//! primary checkout's path is used.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{bail, Context, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoInfo {
    /// Project id, e.g. `gitlab.example.com-group-project`.
    pub id: String,
    /// Display name: the last part of the remote path, or the folder name.
    pub name: String,
    /// The primary checkout (not a linked worktree).
    pub primary: PathBuf,
    /// The checkout the path is in (can be a linked worktree).
    pub checkout: PathBuf,
    pub origin: Option<String>,
}

pub fn discover(path: &Path) -> Result<RepoInfo> {
    let out = git(path, &["rev-parse", "--path-format=absolute", "--show-toplevel", "--git-common-dir"])
        .with_context(|| format!("{} is not inside a git repository", path.display()))?;
    let mut lines = out.lines();
    let checkout = PathBuf::from(lines.next().context("git gave no top level")?.trim());
    let common = lines.next().context("git gave no git dir")?.trim();
    let common = if Path::new(common).is_absolute() { PathBuf::from(common) } else { path.join(common) };
    // `<primary>/.git` for the primary checkout and its worktrees alike.
    let primary = match common.file_name().and_then(|n| n.to_str()) {
        Some(".git") => common.parent().map(Path::to_path_buf).unwrap_or_else(|| checkout.clone()),
        _ => checkout.clone(),
    };
    let primary = normalize(&primary);
    let origin = git(path, &["config", "--get", "remote.origin.url"]).ok().map(|s| s.trim().to_string());

    let (id, name) = match origin.as_deref().and_then(parse_remote) {
        Some((host, repo_path)) => {
            let name = repo_path.rsplit('/').next().unwrap_or(&repo_path).to_string();
            (sanitize(&format!("{host}-{}", repo_path.replace('/', "-"))), name)
        }
        None => {
            let name = primary.file_name().and_then(|n| n.to_str()).unwrap_or("repo").to_string();
            (format!("local-{:016x}", fnv1a(primary.to_string_lossy().to_lowercase().as_bytes())), name)
        }
    };
    Ok(RepoInfo { id, name, primary, checkout: normalize(&checkout), origin })
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .context("running git")?;
    if !out.status.success() {
        bail!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `https://host/group/repo.git`, `git@host:group/repo.git`, `ssh://git@host:22/group/repo`
/// → (host, `group/repo`).
pub fn parse_remote(url: &str) -> Option<(String, String)> {
    let url = url.trim();
    let (host, path) = if let Some(rest) = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")) {
        let (hostpart, path) = rest.split_once('/')?;
        (hostpart.rsplit('@').next()?.split(':').next()?.to_string(), path)
    } else if let Some(rest) = url.strip_prefix("ssh://") {
        let (hostpart, path) = rest.split_once('/')?;
        (hostpart.rsplit('@').next()?.split(':').next()?.to_string(), path)
    } else if let Some((left, path)) = url.split_once(':') {
        (left.rsplit('@').next()?.to_string(), path)
    } else {
        return None;
    };
    if host.is_empty() || path.is_empty() {
        return None;
    }
    let path = path.trim_end_matches('/').trim_end_matches(".git").to_string();
    Some((host, path))
}

/// Safe as a folder name on every platform.
fn sanitize(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '-' })
        .collect()
}

/// Git on Windows prints `C:/x/y`; keep one spelling so paths compare equal.
fn normalize(p: &Path) -> PathBuf {
    PathBuf::from(p.to_string_lossy().replace('\\', "/"))
}

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ *b as u64).wrapping_mul(0x0100_0000_01b3))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remotes() {
        let want = Some(("gitlab.example.io".to_string(), "financfy/financfy_frontend".to_string()));
        assert_eq!(parse_remote("git@gitlab.example.io:financfy/financfy_frontend.git"), want);
        assert_eq!(parse_remote("https://gitlab.example.io/financfy/financfy_frontend.git"), want);
        assert_eq!(parse_remote("https://user@gitlab.example.io/financfy/financfy_frontend"), want);
        assert_eq!(parse_remote("ssh://git@gitlab.example.io:2222/financfy/financfy_frontend.git"), want);
        assert_eq!(parse_remote("not a url"), None);
    }

    #[test]
    fn discovers_this_repo_and_a_remote_less_one() {
        let dir = std::env::temp_dir().join(format!("tt-repo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        git(&dir, &["init", "-q"]).unwrap();
        let info = discover(&dir.join("sub")).unwrap();
        assert!(info.id.starts_with("local-"));
        assert_eq!(info.primary, info.checkout);
        git(&dir, &["remote", "add", "origin", "git@host.io:team/app.git"]).unwrap();
        let info = discover(&dir).unwrap();
        assert_eq!(info.id, "host.io-team-app");
        assert_eq!(info.name, "app");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

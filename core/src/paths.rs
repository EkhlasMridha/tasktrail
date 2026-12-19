//! Where TaskTrail keeps its files (PLAN.md, Step 9: storage).
//!
//! Everything lives in a data folder: `data\` next to the installed binaries, or the folder
//! chosen in Settings → All projects (kept in `data-folder.json` next to the binaries, as
//! the data folder can't say where it is itself). `TASKTRAIL_DATA` overrides both (tests,
//! development, and the daemon's own children: see `pin_data_dir`).

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

/// The folder the running executable is in.
pub fn install_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// `data\` next to the binaries: the data folder when none is chosen.
pub fn default_data_dir() -> PathBuf {
    install_dir().join("data")
}

/// `TASKTRAIL_DATA` when set, else the chosen data folder, else `data\` next to the binaries.
pub fn data_dir() -> PathBuf {
    match std::env::var_os("TASKTRAIL_DATA") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => read_choice().map(|c| c.folder).unwrap_or_else(default_data_dir),
    }
}

/// The data folder chosen in the settings: where it is, and where its data comes from on
/// the next daemon start (the folder used before it was chosen).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataChoice {
    pub folder: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub move_from: Option<PathBuf>,
}

/// `data-folder.json` next to the binaries.
pub fn choice_path() -> PathBuf {
    install_dir().join("data-folder.json")
}

/// The chosen data folder; `None`: the default one.
pub fn read_choice() -> Option<DataChoice> {
    let text = std::fs::read_to_string(choice_path()).ok()?;
    serde_json::from_str::<DataChoice>(&text).ok().filter(|c| !c.folder.as_os_str().is_empty())
}

/// Chooses the data folder for the next daemon start (`None`: back to the default). What
/// the current folder holds is copied there then, unless it holds TaskTrail data already.
/// Returns whether data will be moved.
pub fn choose_data_dir(folder: Option<&Path>, current: &Path) -> Result<bool> {
    let path = choice_path();
    let default = default_data_dir();
    let folder = folder.map(Path::to_path_buf).unwrap_or_else(|| default.clone());
    if !folder.is_absolute() {
        bail!("the data folder must be a full path, like D:\\tasktrail-data");
    }
    let move_from = (!same_dir(&folder, current) && !has_data(&folder) && has_data(current)).then(|| current.to_path_buf());
    if let Some(from) = &move_from {
        if folder.starts_with(from) || from.starts_with(&folder) {
            bail!("the data folder can't be inside the current one ({}), or hold it", from.display());
        }
    }
    let moving = move_from.is_some();
    if same_dir(&folder, &default) && !moving {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e).with_context(|| format!("removing {}", path.display())),
            _ => Ok(false),
        };
    }
    std::fs::create_dir_all(&folder).with_context(|| format!("creating {}", folder.display()))?;
    let choice = DataChoice { folder, move_from };
    crate::store::write_atomic(&path, &serde_json::to_vec_pretty(&choice)?)?;
    Ok(moving)
}

/// The same folder, as Windows sees it (case and a trailing slash don't count).
pub fn same_dir(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| p.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase();
    norm(a) == norm(b)
}

/// The folder holds TaskTrail's data (its `config.json`).
pub fn has_data(dir: &Path) -> bool {
    dir.join("config.json").is_file()
}

/// For the daemon, before anything else: moves the data into a newly chosen folder (once),
/// then pins the data folder in `TASKTRAIL_DATA`, so everything it starts (agents, hooks,
/// `tasktrail` calls) uses the same folder even if the choice changes while it runs.
/// Returns what the move did, for the log.
pub fn pin_data_dir() -> Result<Option<String>> {
    let mut note = None;
    if std::env::var_os("TASKTRAIL_DATA").is_none_or(|d| d.is_empty()) {
        if let Some(mut choice) = read_choice() {
            if let Some(from) = choice.move_from.take() {
                if !has_data(&choice.folder) && from.is_dir() {
                    match copy_data(&from, &choice.folder) {
                        Ok(n) => note = Some(format!("moved TaskTrail's data from {} to {} ({n} files); the old folder is left as it was", from.display(), choice.folder.display())),
                        Err(e) => {
                            // This run stays on the old folder; the next start tries again.
                            std::env::set_var("TASKTRAIL_DATA", &from);
                            return Err(e.context(format!("copying {} to {}: still using the old folder", from.display(), choice.folder.display())));
                        }
                    }
                }
                let path = choice_path();
                if same_dir(&choice.folder, &default_data_dir()) {
                    let _ = std::fs::remove_file(&path);
                } else {
                    crate::store::write_atomic(&path, &serde_json::to_vec_pretty(&choice)?)?;
                }
            }
        }
    }
    std::env::set_var("TASKTRAIL_DATA", data_dir());
    Ok(note)
}

/// Copies the data folder's files, without the daemon's runtime files (`daemon\`), the
/// temporary merge worktrees (`merges\`, git's and only valid where they are) and the
/// shared dependencies (`deps\`, PLAN-31). `config.json`
/// goes last: a copy cut short doesn't look like a data folder (`has_data`).
fn copy_data(from: &Path, to: &Path) -> Result<usize> {
    fn copy(from: &Path, to: &Path, n: &mut usize) -> Result<()> {
        std::fs::create_dir_all(to).with_context(|| format!("creating {}", to.display()))?;
        for entry in std::fs::read_dir(from).with_context(|| format!("reading {}", from.display()))? {
            let entry = entry?;
            let target = to.join(entry.file_name());
            if entry.file_type()?.is_dir() {
                copy(&entry.path(), &target, n)?;
            } else {
                std::fs::copy(entry.path(), &target).with_context(|| format!("copying {}", entry.path().display()))?;
                *n += 1;
            }
        }
        Ok(())
    }
    let mut n = 0;
    std::fs::create_dir_all(to).with_context(|| format!("creating {}", to.display()))?;
    for entry in std::fs::read_dir(from).with_context(|| format!("reading {}", from.display()))? {
        let entry = entry?;
        let name = entry.file_name();
        if entry.file_type()?.is_dir() {
            // Shared dependencies stay where they are (PLAN-31, 31.3.2): copying many GB
            // would be slow and would stop the sharing.
            if name == "daemon" || name == "merges" || name == "deps" {
                continue;
            }
            copy(&entry.path(), &to.join(&name), &mut n)?;
        } else if name != "config.json" {
            std::fs::copy(entry.path(), to.join(&name)).with_context(|| format!("copying {}", entry.path().display()))?;
            n += 1;
        }
    }
    if from.join("config.json").is_file() {
        std::fs::copy(from.join("config.json"), to.join("config.json")).context("copying config.json")?;
        n += 1;
    }
    Ok(n)
}

/// `data\daemon\`: pid, session files, logs.
pub fn daemon_dir() -> PathBuf {
    data_dir().join("daemon")
}

/// A sibling binary of the running one (`tasktrail.exe` next to `tasktraild.exe`).
pub fn sibling_exe(name: &str) -> PathBuf {
    let file = if cfg!(windows) { format!("{name}.exe") } else { name.to_string() };
    install_dir().join(file)
}

/// Name of the daemon's local socket (a named pipe on Windows), one per user.
/// `TASKTRAIL_PIPE` overrides it so tests can run their own daemon.
pub fn pipe_name() -> String {
    if let Ok(name) = std::env::var("TASKTRAIL_PIPE") {
        if !name.is_empty() {
            return name;
        }
    }
    let user = std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_else(|_| "user".into());
    let user: String = user.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    format!("tasktrail-{user}.sock")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copying_leaves_out_the_daemon_and_merge_folders() {
        let root = std::env::temp_dir().join(format!("tasktrail-paths-{}", std::process::id()));
        let (from, to) = (root.join("old"), root.join("new"));
        for dir in ["projects/p/cards/TK-1", "daemon/sessions", "merges/p/m", "deps/p/npm10-x/node_modules"] {
            std::fs::create_dir_all(from.join(dir)).unwrap();
        }
        std::fs::write(from.join("config.json"), "{}").unwrap();
        std::fs::write(from.join("projects/p/cards/TK-1/card.json"), "{}").unwrap();
        std::fs::write(from.join("daemon/daemon.log"), "x").unwrap();
        std::fs::write(from.join("merges/p/m/f"), "x").unwrap();
        assert_eq!(copy_data(&from, &to).unwrap(), 2);
        assert!(has_data(&to) && to.join("projects/p/cards/TK-1/card.json").is_file());
        assert!(!to.join("daemon").exists() && !to.join("merges").exists() && !to.join("deps").exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}

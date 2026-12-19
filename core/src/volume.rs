//! Which disk a path is on (PLAN-31, 31.3.2): hard links and clones only work within one
//! volume, so every store folder must be on its projects' drive.
//!
//! On Windows a volume is its root (`D:\`, or a mounted folder) and serial number; on Linux
//! and macOS it is the device id of the nearest existing folder and the folder it is
//! mounted at (the highest folder above the path still on that device).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Volume {
    /// Stable for one volume: `vol-1a2b3c4d` (Windows), `dev-2049` (Linux, macOS).
    pub id: String,
    /// What the user calls it: `D:` on Windows, the mount point elsewhere (`/home`).
    pub name: String,
    /// The volume's root folder (`D:\`, `/home`).
    pub root: PathBuf,
}

impl Volume {
    /// For messages: "drive D:", "the disk mounted at /home".
    pub fn label(&self) -> String {
        if cfg!(windows) || self.name.ends_with(':') {
            format!("drive {}", self.name)
        } else {
            format!("the disk mounted at {}", self.name)
        }
    }

    /// Where a store folder could go on this volume, beside `near` (a folder on it):
    /// `D:\.tasktrail-deps` on Windows, `<near>/.tasktrail-deps` elsewhere (the root of
    /// a Linux or macOS disk is rarely writable).
    pub fn suggestion(&self, near: &Path) -> PathBuf {
        if cfg!(windows) || self.name.ends_with(':') {
            self.root.join(".tasktrail-deps")
        } else {
            near.join(".tasktrail-deps")
        }
    }
}

/// The nearest folder of `path` that exists (the path itself, or one above it).
pub fn existing_ancestor(path: &Path) -> Result<PathBuf> {
    let abs = std::path::absolute(path).with_context(|| format!("{} isn't a usable path", path.display()))?;
    abs.ancestors()
        .find(|p| p.exists())
        .map(Path::to_path_buf)
        .with_context(|| format!("no part of {} exists", path.display()))
}

/// The volume `path` is on (it need not exist yet: its nearest existing folder counts).
pub fn of(path: &Path) -> Result<Volume> {
    let here = existing_ancestor(path)?;
    imp::of(&here)
}

#[cfg(unix)]
mod imp {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    pub fn of(here: &Path) -> Result<Volume> {
        let real = here.canonicalize().unwrap_or_else(|_| here.to_path_buf());
        let dev = std::fs::metadata(&real).with_context(|| format!("reading {}", real.display()))?.dev();
        let mut root = real.clone();
        while let Some(parent) = root.parent() {
            match std::fs::metadata(parent) {
                Ok(m) if m.dev() == dev => root = parent.to_path_buf(),
                _ => break,
            }
        }
        Ok(Volume { id: format!("dev-{dev}"), name: root.display().to_string(), root })
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{GetVolumeInformationW, GetVolumePathNameW};

    pub fn of(here: &Path) -> Result<Volume> {
        let wide: Vec<u16> = here.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut root = vec![0u16; 1024];
        // SAFETY: both buffers are valid for the lengths given.
        let ok = unsafe { GetVolumePathNameW(wide.as_ptr(), root.as_mut_ptr(), root.len() as u32) };
        if ok == 0 {
            anyhow::bail!("couldn't find the drive of {}: {}", here.display(), std::io::Error::last_os_error());
        }
        let len = root.iter().position(|c| *c == 0).unwrap_or(root.len());
        let root_str = String::from_utf16_lossy(&root[..len]);
        let mut serial = 0u32;
        // SAFETY: root is NUL-terminated; the other buffers are optional and left out.
        let ok = unsafe {
            GetVolumeInformationW(root.as_ptr(), std::ptr::null_mut(), 0, &mut serial, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), 0)
        };
        let id = if ok != 0 { format!("vol-{serial:08x}") } else { format!("root-{}", root_str.to_lowercase()) };
        let name = root_str.trim_start_matches(r"\\?\").trim_end_matches('\\').to_string();
        Ok(Volume { id, name, root: PathBuf::from(root_str) })
    }
}

#[cfg(not(any(unix, windows)))]
mod imp {
    use super::*;

    pub fn of(here: &Path) -> Result<Volume> {
        let root = here.ancestors().last().unwrap_or(here).to_path_buf();
        Ok(Volume { id: "unknown".into(), name: root.display().to_string(), root })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_path_counts_by_its_nearest_folder() {
        let tmp = std::env::temp_dir();
        let v = of(&tmp).unwrap();
        let w = of(&tmp.join("tt-volume-does-not-exist/deeper")).unwrap();
        assert_eq!(v, w);
        assert!(tmp.canonicalize().unwrap().starts_with(&v.root) || cfg!(windows), "{v:?}");
        assert!(!v.label().is_empty());
    }
}

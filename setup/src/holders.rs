//! Who holds a folder that can't be removed (PLAN-32, 32.3.7), so a failed delete can say
//! "in use by Code.exe (pid 4312)". Only looked up after a removal failed.
//!
//! - **Windows:** the Restart Manager names the programs that have the file open
//!   (`RmStartSession`, `RmRegisterResources`, `RmGetList`). It needs the file that failed.
//! - **Linux:** `/proc/*/cwd` and `/proc/*/fd` pointing inside the folder (only the user's
//!   own processes are readable, which are the ones that matter).
//! - **macOS:** `lsof +D <folder>` when `lsof` is there; otherwise nobody is named.

use std::path::Path;

/// A program holding a file or folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Holder {
    pub name: String,
    pub pid: u32,
}

impl Holder {
    pub fn label(&self) -> String {
        format!("{} (pid {})", self.name, self.pid)
    }
}

/// "in use by Code.exe (pid 4312)", or `None` when nobody could be named.
pub fn describe(holders: &[Holder]) -> Option<String> {
    if holders.is_empty() {
        return None;
    }
    let names: Vec<String> = holders.iter().take(3).map(Holder::label).collect();
    let more = holders.len().saturating_sub(3);
    Some(format!("in use by {}{}", names.join(", "), if more > 0 { format!(" and {more} more") } else { String::new() }))
}

/// The programs holding `folder`, or `failed` inside it (the entry that couldn't go). Never
/// lists TaskTrail's own process.
pub fn find(folder: &Path, failed: Option<&Path>) -> Vec<Holder> {
    let me = std::process::id();
    let mut v = imp::find(folder, failed);
    v.retain(|h| h.pid != me);
    v.sort_by_key(|h| h.pid);
    v.dedup_by_key(|h| h.pid);
    v
}

#[cfg(target_os = "linux")]
mod imp {
    use super::Holder;
    use std::path::Path;

    fn inside(link: &Path, folder: &Path) -> bool {
        std::fs::read_link(link).is_ok_and(|t| t.starts_with(folder))
    }

    pub fn find(folder: &Path, _failed: Option<&Path>) -> Vec<Holder> {
        let folder = std::fs::canonicalize(folder).unwrap_or_else(|_| folder.to_path_buf());
        let mut out = Vec::new();
        let Ok(procs) = std::fs::read_dir("/proc") else { return out };
        for p in procs.flatten() {
            let Some(pid) = p.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else { continue };
            let dir = p.path();
            let mut holds = inside(&dir.join("cwd"), &folder);
            if !holds {
                if let Ok(fds) = std::fs::read_dir(dir.join("fd")) {
                    holds = fds.flatten().any(|fd| inside(&fd.path(), &folder));
                }
            }
            if holds {
                let name = std::fs::read_to_string(dir.join("comm")).map(|s| s.trim().to_string()).unwrap_or_else(|_| "a program".into());
                out.push(Holder { name, pid });
            }
        }
        out
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::Holder;
    use std::path::Path;

    pub fn find(folder: &Path, _failed: Option<&Path>) -> Vec<Holder> {
        // `-F pc`: one field per line, `p<pid>` then `c<command>`.
        let Ok(out) = std::process::Command::new("lsof").args(["-F", "pc", "+D"]).arg(folder).output() else { return vec![] };
        let mut v = Vec::new();
        let mut pid = None;
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            if let Some(p) = line.strip_prefix('p') {
                pid = p.parse::<u32>().ok();
            } else if let (Some(c), Some(p)) = (line.strip_prefix('c'), pid) {
                v.push(Holder { name: c.to_string(), pid: p });
            }
        }
        v
    }
}

#[cfg(windows)]
mod imp {
    use super::Holder;
    use std::path::Path;
    use windows_sys::Win32::System::RestartManager::{RmEndSession, RmGetList, RmRegisterResources, RmStartSession, CCH_RM_SESSION_KEY, RM_PROCESS_INFO};

    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    /// The files to ask about: the one that failed, else the first files of the folder
    /// (the Restart Manager asks about files, not folders).
    fn files(folder: &Path, failed: Option<&Path>) -> Vec<std::path::PathBuf> {
        if let Some(f) = failed.filter(|f| f.is_file()) {
            return vec![f.to_path_buf()];
        }
        let mut v = Vec::new();
        let mut stack = vec![failed.filter(|f| f.is_dir()).unwrap_or(folder).to_path_buf()];
        while let Some(d) = stack.pop() {
            let Ok(list) = std::fs::read_dir(&d) else { continue };
            for e in list.flatten() {
                let Ok(m) = std::fs::symlink_metadata(e.path()) else { continue };
                if m.is_file() {
                    v.push(e.path());
                } else if m.is_dir() && !m.file_type().is_symlink() {
                    stack.push(e.path());
                }
                if v.len() >= 64 {
                    return v;
                }
            }
        }
        v
    }

    pub fn find(folder: &Path, failed: Option<&Path>) -> Vec<Holder> {
        let files = files(folder, failed);
        if files.is_empty() {
            return vec![];
        }
        let mut out = Vec::new();
        unsafe {
            let mut session: u32 = 0;
            let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
            if RmStartSession(&mut session, 0, key.as_mut_ptr()) != 0 {
                return out;
            }
            let names: Vec<Vec<u16>> = files.iter().map(|f| wide(f.as_os_str())).collect();
            let ptrs: Vec<*const u16> = names.iter().map(|n| n.as_ptr()).collect();
            if RmRegisterResources(session, ptrs.len() as u32, ptrs.as_ptr(), 0, std::ptr::null(), 0, std::ptr::null()) == 0 {
                let mut needed: u32 = 0;
                let mut count: u32 = 0;
                let mut reasons: u32 = 0;
                // First call asks how many; second fills them.
                let _ = RmGetList(session, &mut needed, &mut count, std::ptr::null_mut(), &mut reasons);
                if needed > 0 {
                    let mut info: Vec<RM_PROCESS_INFO> = vec![std::mem::zeroed(); needed as usize];
                    count = needed;
                    if RmGetList(session, &mut needed, &mut count, info.as_mut_ptr(), &mut reasons) == 0 {
                        for i in info.iter().take(count as usize) {
                            let name = &i.strAppName;
                            let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
                            out.push(Holder { name: String::from_utf16_lossy(&name[..len]), pid: i.Process.dwProcessId });
                        }
                    }
                }
            }
            RmEndSession(session);
        }
        out
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
mod imp {
    use super::Holder;
    use std::path::Path;

    pub fn find(_folder: &Path, _failed: Option<&Path>) -> Vec<Holder> {
        vec![]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_holders() {
        assert_eq!(describe(&[]), None);
        let h = Holder { name: "Code.exe".into(), pid: 4312 };
        assert_eq!(describe(&[h]).unwrap(), "in use by Code.exe (pid 4312)");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn finds_a_process_working_in_the_folder() {
        let dir = std::env::temp_dir().join(format!("tt-holders-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut child = std::process::Command::new("sleep").arg("30").current_dir(&dir).spawn().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        let found = find(&dir, None);
        let _ = child.kill();
        let _ = child.wait();
        assert!(found.iter().any(|h| h.pid == child.id() && h.name == "sleep"), "{found:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

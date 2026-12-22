//! Sharing files between folders on one disk (PLAN-31, 31.3.3, 31.3.8 and 31.3.10).
//!
//! A worktree's `node_modules` is a real folder whose files are copy-on-write clones of, or
//! hard links to, the files of a stored copy. Deleting either side, with any tool, removes
//! only that side's names: the other keeps its files. Links found inside a folder are
//! recreated as links, never pointed into the other folder.
//!
//! Long paths on Windows: the standard library turns paths over 260 characters into `\\?\`
//! paths itself for every file call made here, so a store deep in the data folder works.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

/// How a file is shared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Method {
    /// A copy-on-write clone: shares the blocks, an independent file (APFS, Btrfs, XFS,
    /// ReFS Dev Drives).
    Clone,
    /// A second name for the same file (NTFS, ext4, HFS+).
    Hardlink,
    /// A plain copy: nothing is shared (FAT, exFAT, network drives).
    Copy,
}

impl Method {
    pub fn label(self) -> &'static str {
        match self {
            Method::Clone => "copy-on-write clones",
            Method::Hardlink => "hard links",
            Method::Copy => "plain copies (this disk can't share files)",
        }
    }

    fn code(self) -> u8 {
        self as u8
    }

    fn from_code(c: u8) -> Method {
        match c {
            0 => Method::Clone,
            1 => Method::Hardlink,
            _ => Method::Copy,
        }
    }
}

/// Is `path` a link (a symlink, or a junction on Windows), not a real folder or file?
pub fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

/// Removes `path` when it is a link (a symlink, or a junction on Windows), never what it
/// points at, and checks that it is gone. Returns whether there was a link.
///
/// This is the safety step before any worktree removal (31.3.8): `git worktree remove
/// --force` and some other tools have deleted through a junction into its target.
pub fn remove_link(path: &Path) -> Result<bool> {
    let Ok(meta) = std::fs::symlink_metadata(path) else { return Ok(false) };
    if !meta.file_type().is_symlink() {
        return Ok(false);
    }
    #[cfg(windows)]
    let first = {
        use std::os::windows::fs::FileTypeExt;
        // A junction or a folder symlink goes with remove_dir, which removes the link only.
        if meta.file_type().is_symlink_dir() {
            std::fs::remove_dir(path).or_else(|_| std::fs::remove_file(path))
        } else {
            std::fs::remove_file(path).or_else(|_| std::fs::remove_dir(path))
        }
    };
    #[cfg(not(windows))]
    let first = std::fs::remove_file(path);
    if let Err(e) = first {
        if e.kind() != std::io::ErrorKind::NotFound {
            return Err(e).with_context(|| format!("removing the link {}", path.display()));
        }
    }
    if std::fs::symlink_metadata(path).is_ok() {
        bail!("the link {} is still there after removing it", path.display());
    }
    Ok(true)
}

/// Makes `link` a folder link to `target`: a junction on Windows (no Developer Mode
/// needed), a symlink elsewhere. Both paths are made absolute first, with `\` on Windows:
/// a stored path such as `D:/repo` is valid, but some tools read `/repo` as a switch.
pub fn link_dir(target: &Path, link: &Path) -> Result<()> {
    let abs = |p: &Path| -> Result<PathBuf> {
        let p = std::path::absolute(p).with_context(|| format!("resolving {}", p.display()))?;
        #[cfg(windows)]
        let p = PathBuf::from(p.to_string_lossy().replace('/', "\\"));
        Ok(p)
    };
    let (target, link) = (abs(target)?, abs(link)?);
    #[cfg(windows)]
    junction::create(&target, &link).with_context(|| format!("making the junction {} to {}", link.display(), target.display()))?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target, &link).with_context(|| format!("linking {} to {}", link.display(), target.display()))?;
    #[cfg(not(any(unix, windows)))]
    bail!("can't link {} to {} here", link.display(), target.display());
    Ok(())
}

/// Where the folder link `path` points, when it is one (a junction or a symlink).
pub fn link_target(path: &Path) -> Option<PathBuf> {
    if !is_link(path) {
        return None;
    }
    #[cfg(windows)]
    if let Ok(t) = junction::get_target(path) {
        return Some(t);
    }
    let t = std::fs::read_link(path).ok()?;
    Some(if t.is_absolute() { t } else { path.parent().unwrap_or(path).join(t) })
}

/// Renames, retrying for about 10 seconds: on Windows an antivirus or an indexer can hold
/// a file or folder briefly (31.3.10).
pub fn rename_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    let start = Instant::now();
    let mut wait = Duration::from_millis(25);
    loop {
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(e),
            Err(e) if start.elapsed() > Duration::from_secs(10) => return Err(e),
            Err(e) if !retryable(&e) => return Err(e),
            Err(_) => {
                std::thread::sleep(wait);
                wait = (wait * 2).min(Duration::from_secs(1));
            }
        }
    }
}

fn retryable(e: &std::io::Error) -> bool {
    if cfg!(windows) {
        // Access denied (5), sharing violation (32), lock violation (33).
        e.kind() == std::io::ErrorKind::PermissionDenied || matches!(e.raw_os_error(), Some(5 | 32 | 33))
    } else {
        false
    }
}

/// A file's identity on its disk (device and inode; volume serial and file index on
/// Windows): two names with the same id are one file.
pub fn file_id(path: &Path) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = std::fs::symlink_metadata(path).ok()?;
        Some((m.dev(), m.ino()))
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION};
        let f = std::fs::File::open(path).ok()?;
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: the handle is open for the call; info is a plain struct it fills.
        let ok = unsafe { GetFileInformationByHandle(f.as_raw_handle() as _, &mut info) };
        if ok == 0 {
            return None;
        }
        Some((info.dwVolumeSerialNumber as u64, ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        None
    }
}

/// How many names a file has (1 for a file nobody shares).
pub fn link_count(path: &Path) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::symlink_metadata(path).map(|m| m.nlink()).unwrap_or(1)
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION};
        let Ok(f) = std::fs::File::open(path) else { return 1 };
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: as in file_id.
        if unsafe { GetFileInformationByHandle(f.as_raw_handle() as _, &mut info) } == 0 {
            return 1;
        }
        info.nNumberOfLinks as u64
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        1
    }
}

/// The best way files can be shared between `store` and `target` (two folders, made if
/// missing): a real test, as 31.7 pick 20 chose. A small file is made in `store`, cloned or
/// hard-linked into `target`, then both are removed. [`Method::Copy`] means nothing can be
/// shared there (another disk, a network drive, FAT or exFAT).
pub fn probe(store: &Path, target: &Path) -> Result<Method> {
    std::fs::create_dir_all(store).with_context(|| format!("creating {}", store.display()))?;
    std::fs::create_dir_all(target).with_context(|| format!("creating {}", target.display()))?;
    static N: AtomicUsize = AtomicUsize::new(0);
    let name = format!(".tasktrail-probe-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed));
    let (a, b) = (store.join(&name), target.join(&name));
    std::fs::write(&a, b"tasktrail").with_context(|| format!("writing in {}", store.display()))?;
    let _ = std::fs::remove_file(&b);
    let method = if reflink_copy::reflink(&a, &b).is_ok() {
        Method::Clone
    } else {
        let _ = std::fs::remove_file(&b);
        if std::fs::hard_link(&a, &b).is_ok() && file_id(&a).is_some() && file_id(&a) == file_id(&b) {
            Method::Hardlink
        } else {
            Method::Copy
        }
    };
    let _ = std::fs::remove_file(&b);
    let _ = std::fs::remove_file(&a);
    Ok(method)
}

/// Shares one file: the method asked for, falling back to the next one (clone, hard link,
/// copy). A file at NTFS's 1024-name limit (or ext4's) is copied. Returns the method used.
pub fn share_file(src: &Path, dst: &Path, method: Method) -> std::io::Result<Method> {
    if method == Method::Clone {
        if reflink_copy::reflink(src, dst).is_ok() {
            #[cfg(unix)]
            if let Ok(m) = std::fs::metadata(src) {
                // Some clone calls make the new file with default modes: keep the
                // executable bit of `.bin` scripts and native binaries.
                let _ = std::fs::set_permissions(dst, m.permissions());
            }
            return Ok(Method::Clone);
        }
        let _ = std::fs::remove_file(dst);
    }
    if method <= Method::Hardlink {
        match std::fs::hard_link(src, dst) {
            Ok(()) => return Ok(Method::Hardlink),
            Err(e) if too_many_links(&e) => {}
            Err(e) if method == Method::Hardlink => return Err(e),
            Err(_) => {}
        }
    }
    std::fs::copy(src, dst)?;
    Ok(Method::Copy)
}

fn too_many_links(e: &std::io::Error) -> bool {
    // EMLINK (31) on Linux and macOS, ERROR_TOO_MANY_LINKS (1142) on Windows.
    matches!(e.raw_os_error(), Some(31) if cfg!(unix)) || matches!(e.raw_os_error(), Some(1142) if cfg!(windows))
}

/// What [`mirror`] does with a folder's contents.
#[derive(Debug, Clone)]
pub struct Mirror {
    /// The method to try first; files fall back as [`share_file`] says.
    pub method: Method,
    /// Paths (relative, with `/`) copied, never shared: files the package manager rewrites
    /// in place and generated folders. A path covers everything under it.
    pub copy: Vec<String>,
    /// Paths skipped: tool caches, so each folder starts its own.
    pub skip: Vec<String>,
    /// An absolute link target under the first folder is rewritten to the same place under
    /// the second (31.3.12): links never point into the source.
    pub rewrite: Option<(PathBuf, PathBuf)>,
    /// Files shared at once (Windows' slower file creation is spread out).
    pub threads: usize,
}

impl Default for Mirror {
    fn default() -> Self {
        Mirror { method: Method::Hardlink, copy: vec![], skip: vec![], rewrite: None, threads: default_threads() }
    }
}

fn default_threads() -> usize {
    std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(2, 16)
}

/// What a [`mirror`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stats {
    pub dirs: u64,
    pub cloned: u64,
    pub linked: u64,
    pub copied: u64,
    pub links: u64,
    pub skipped: u64,
    pub bytes: u64,
}

impl Stats {
    pub fn files(&self) -> u64 {
        self.cloned + self.linked + self.copied
    }
}

fn covers(list: &[String], rel: &str) -> bool {
    list.iter().map(|p| p.trim_matches('/')).filter(|p| !p.is_empty()).any(|p| {
        rel == p || (rel.len() > p.len() && rel.starts_with(p) && rel.as_bytes()[p.len()] == b'/') || (cfg!(any(windows, target_os = "macos")) && rel.eq_ignore_ascii_case(p))
    })
}

enum Item {
    File { part: usize, rel: String, copy: bool },
    Link { part: usize, rel: String },
}

/// Rebuilds `src` as `dst` (which must not exist yet): folders made fresh, files shared,
/// links recreated. On an error the half-made `dst` is left for the caller to remove.
pub fn mirror(src: &Path, dst: &Path, opts: &Mirror) -> Result<Stats> {
    mirror_parts(&[(src.to_path_buf(), dst.to_path_buf())], opts)
}

/// [`mirror`] for several folders at once, sharing one set of threads: each `(src, dst)`
/// pair is rebuilt as `mirror` does (`dst` must not exist yet; `skip` and `copy` are
/// relative to each pair's folder). Puts many small folders (packages) in one tree fast.
pub fn mirror_parts(parts: &[(PathBuf, PathBuf)], opts: &Mirror) -> Result<Stats> {
    let mut items = Vec::new();
    let mut stats = Stats::default();
    for (part, (src, dst)) in parts.iter().enumerate() {
        if dst.exists() || is_link(dst) {
            bail!("{} already exists", dst.display());
        }
        std::fs::create_dir_all(dst).with_context(|| format!("creating {}", dst.display()))?;
        stats.dirs += 1;
        // Folders first, in order, so every file's folder exists before the threads start.
        let mut stack = vec![String::new()];
        while let Some(rel) = stack.pop() {
            let here = if rel.is_empty() { src.to_path_buf() } else { src.join(&rel) };
            for entry in std::fs::read_dir(&here).with_context(|| format!("reading {}", here.display()))? {
                let entry = entry?;
                let name = entry.file_name().to_string_lossy().into_owned();
                let child = if rel.is_empty() { name } else { format!("{rel}/{name}") };
                if covers(&opts.skip, &child) {
                    stats.skipped += 1;
                    continue;
                }
                let kind = entry.file_type()?;
                if kind.is_symlink() {
                    items.push(Item::Link { part, rel: child });
                } else if kind.is_dir() {
                    std::fs::create_dir(dst.join(&child)).with_context(|| format!("creating {}", dst.join(&child).display()))?;
                    stats.dirs += 1;
                    stack.push(child);
                } else {
                    let copy = covers(&opts.copy, &child);
                    items.push(Item::File { part, rel: child, copy });
                }
            }
        }
    }
    let next = AtomicUsize::new(0);
    let method = AtomicU8::new(opts.method.code());
    let counts = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];
    let failed: std::sync::Mutex<Option<anyhow::Error>> = std::sync::Mutex::new(None);
    let threads = opts.threads.max(1).min(items.len().max(1));
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| loop {
                if failed.lock().map(|f| f.is_some()).unwrap_or(true) {
                    return;
                }
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(item) = items.get(i) else { return };
                let result = match item {
                    Item::File { part, rel, copy } => {
                        let (src, dst) = &parts[*part];
                        let (from, to) = (src.join(rel), dst.join(rel));
                        let want = if *copy { Method::Copy } else { Method::from_code(method.load(Ordering::Relaxed)) };
                        share_file(&from, &to, want).map(|used| {
                            // A disk that refuses clones won't take the next one either.
                            if want == Method::Clone && used != Method::Clone {
                                method.store(Method::Hardlink.code(), Ordering::Relaxed);
                            }
                            counts[used.code() as usize].fetch_add(1, Ordering::Relaxed);
                            if let Ok(m) = std::fs::symlink_metadata(&to) {
                                counts[4].fetch_add(m.len(), Ordering::Relaxed);
                            }
                        })
                        .with_context(|| format!("sharing {} as {}", from.display(), to.display()))
                    }
                    Item::Link { part, rel } => {
                        let (src, dst) = &parts[*part];
                        let r = relink(&src.join(rel), &dst.join(rel), opts.rewrite.as_ref());
                        if r.is_ok() {
                            counts[3].fetch_add(1, Ordering::Relaxed);
                        }
                        r
                    }
                };
                if let Err(e) = result {
                    if let Ok(mut f) = failed.lock() {
                        f.get_or_insert(e);
                    }
                    return;
                }
            });
        }
    });
    if let Some(e) = failed.into_inner().ok().flatten() {
        return Err(e);
    }
    stats.cloned = counts[0].load(Ordering::Relaxed);
    stats.linked = counts[1].load(Ordering::Relaxed);
    stats.copied = counts[2].load(Ordering::Relaxed);
    stats.links = counts[3].load(Ordering::Relaxed);
    stats.bytes = counts[4].load(Ordering::Relaxed);
    Ok(stats)
}

/// Recreates the link `from` as `to`. A relative target stays as it is; an absolute one
/// under `rewrite.0` moves to the same place under `rewrite.1`.
fn relink(from: &Path, to: &Path, rewrite: Option<&(PathBuf, PathBuf)>) -> Result<()> {
    let mut target = std::fs::read_link(from).with_context(|| format!("reading the link {}", from.display()))?;
    #[cfg(windows)]
    if junction::exists(from).unwrap_or(false) {
        if let Ok(t) = junction::get_target(from) {
            target = t;
        }
    }
    if target.is_absolute() {
        if let Some((old, new)) = rewrite {
            if let Some(rest) = strip_prefix_loose(&target, old) {
                target = new.join(rest);
            }
        }
    }
    make_link(from, &target, to)
}

/// `path` without `base` in front, comparing the way the disk does (without case on
/// Windows and macOS, and ignoring a `\\?\` prefix).
fn strip_prefix_loose(path: &Path, base: &Path) -> Option<PathBuf> {
    if let Ok(rest) = path.strip_prefix(base) {
        return Some(rest.to_path_buf());
    }
    let norm = |p: &Path| {
        let s = p.to_string_lossy().replace('\\', "/");
        let s = s.trim_start_matches("//?/").to_string();
        if cfg!(any(windows, target_os = "macos")) { s.to_lowercase() } else { s }
    };
    let (p, b) = (norm(path), norm(base));
    let b = b.trim_end_matches('/');
    let rest = p.strip_prefix(b)?;
    if !rest.is_empty() && !rest.starts_with('/') {
        return None;
    }
    // Take the same number of characters from the original spelling.
    let orig = path.to_string_lossy().replace('\\', "/");
    let orig = orig.trim_start_matches("//?/");
    let tail = &orig[orig.len() - rest.len()..];
    Some(PathBuf::from(tail.trim_start_matches('/')))
}

#[cfg(unix)]
fn make_link(_from: &Path, target: &Path, to: &Path) -> Result<()> {
    std::os::unix::fs::symlink(target, to).with_context(|| format!("linking {} to {}", to.display(), target.display()))
}

#[cfg(windows)]
fn make_link(from: &Path, target: &Path, to: &Path) -> Result<()> {
    use std::os::windows::fs::FileTypeExt;
    let dir = std::fs::symlink_metadata(from).map(|m| m.file_type().is_symlink_dir()).unwrap_or(false);
    let is_junction = junction::exists(from).unwrap_or(false);
    if is_junction {
        // A junction's target is always absolute (npm makes them for workspace packages).
        let abs = if target.is_absolute() { target.to_path_buf() } else { to.parent().unwrap_or(to).join(target) };
        return junction::create(&abs, to).with_context(|| format!("making the junction {} to {}", to.display(), abs.display()));
    }
    let r = if dir { std::os::windows::fs::symlink_dir(target, to) } else { std::os::windows::fs::symlink_file(target, to) };
    match r {
        Ok(()) => Ok(()),
        // Symlinks need Developer Mode; a folder link can be a junction instead.
        Err(_) if dir => {
            let abs = if target.is_absolute() { target.to_path_buf() } else { to.parent().unwrap_or(to).join(target) };
            junction::create(&abs, to).with_context(|| format!("making the junction {} to {}", to.display(), abs.display()))
        }
        Err(e) => Err(e).with_context(|| format!("linking {} to {}", to.display(), target.display())),
    }
}

#[cfg(not(any(unix, windows)))]
fn make_link(_from: &Path, target: &Path, to: &Path) -> Result<()> {
    bail!("can't recreate the link {} to {} here", to.display(), target.display())
}

/// Every file under `dir` (relative path with `/`, size, modified time in nanoseconds),
/// links and folders left out, sorted by path.
pub fn file_table(dir: &Path) -> Result<Vec<(String, u64, u64)>> {
    let mut out = Vec::new();
    let mut stack = vec![String::new()];
    while let Some(rel) = stack.pop() {
        let here = if rel.is_empty() { dir.to_path_buf() } else { dir.join(&rel) };
        for entry in std::fs::read_dir(&here).with_context(|| format!("reading {}", here.display()))? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let child = if rel.is_empty() { name } else { format!("{rel}/{name}") };
            let kind = entry.file_type()?;
            if kind.is_symlink() {
                continue;
            } else if kind.is_dir() {
                stack.push(child);
            } else {
                let m = entry.metadata()?;
                out.push((child, m.len(), modified_ns(&m)));
            }
        }
    }
    out.sort();
    Ok(out)
}

/// A file's modified time in nanoseconds since 1970 (0 when the disk has none).
pub fn modified_ns(m: &std::fs::Metadata) -> u64 {
    m.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos().min(u64::MAX as u128) as u64)
        .unwrap_or(0)
}

/// Removes a folder tree without following any link inside it (the standard library's
/// `remove_dir_all` doesn't follow links), after removing `path` itself if it is a link.
pub fn remove_tree(path: &Path) -> Result<()> {
    if remove_link(path)? {
        return Ok(());
    }
    match std::fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("removing {}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tt-share-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn sample(root: &Path) -> PathBuf {
        let nm = root.join("a/node_modules");
        for d in ["react/cjs", ".bin", ".cache/x", ".prisma/client", "@scope/pkg"] {
            std::fs::create_dir_all(nm.join(d)).unwrap();
        }
        std::fs::write(nm.join("react/index.js"), "module.exports = 1").unwrap();
        std::fs::write(nm.join("react/cjs/react.js"), "x".repeat(5000)).unwrap();
        std::fs::write(nm.join(".cache/x/blob"), "cache").unwrap();
        std::fs::write(nm.join(".prisma/client/index.js"), "generated").unwrap();
        std::fs::write(nm.join(".package-lock.json"), "{}").unwrap();
        std::fs::write(nm.join("@scope/pkg/tool.sh"), "#!/bin/sh\necho hi").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(nm.join("@scope/pkg/tool.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
            std::os::unix::fs::symlink("../@scope/pkg/tool.sh", nm.join(".bin/tool")).unwrap();
            std::os::unix::fs::symlink(root.join("a/packages/ui"), nm.join("@scope/ui")).unwrap();
        }
        nm
    }

    #[test]
    fn mirrors_with_shared_files_copied_state_and_no_caches() {
        let root = tmp("mirror");
        let src = sample(&root);
        let method = probe(&root.join("store"), &root.join("b")).unwrap();
        assert_ne!(method, Method::Copy, "the temp disk shares files");
        let dst = root.join("b/node_modules");
        let opts = Mirror {
            method,
            copy: vec![".package-lock.json".into(), ".prisma".into()],
            skip: vec![".cache".into()],
            rewrite: Some((root.join("a"), root.join("b"))),
            ..Mirror::default()
        };
        let stats = mirror(&src, &dst, &opts).unwrap();
        assert_eq!(stats.files(), 5, "{stats:?}");
        assert_eq!(stats.copied, 2, "{stats:?}");
        assert!(!dst.join(".cache").exists());
        assert_eq!(std::fs::read_to_string(dst.join("react/cjs/react.js")).unwrap(), "x".repeat(5000));
        // Copied files are their own files; shared ones (hard links) are the same file.
        assert_ne!(file_id(&src.join(".package-lock.json")), file_id(&dst.join(".package-lock.json")));
        if method == Method::Hardlink {
            assert_eq!(file_id(&src.join("react/index.js")), file_id(&dst.join("react/index.js")));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dst.join("@scope/pkg/tool.sh")).unwrap().permissions().mode();
            assert_eq!(mode & 0o111, 0o111, "the executable bit carries over");
            assert_eq!(std::fs::read_link(dst.join(".bin/tool")).unwrap(), PathBuf::from("../@scope/pkg/tool.sh"));
            assert_eq!(std::fs::read_link(dst.join("@scope/ui")).unwrap(), root.join("b/packages/ui"), "absolute targets move along");
            assert_eq!(stats.links, 2);
        }
        // Deleting the copy leaves the source's files.
        remove_tree(&root.join("b")).unwrap();
        assert_eq!(std::fs::read_to_string(src.join("react/index.js")).unwrap(), "module.exports = 1");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_full_file_falls_back_to_a_copy() {
        let root = tmp("limit");
        std::fs::write(root.join("a"), "a").unwrap();
        // Simulated: a copy is the last step of every method.
        assert_eq!(share_file(&root.join("a"), &root.join("b"), Method::Copy).unwrap(), Method::Copy);
        let e = std::io::Error::from_raw_os_error(if cfg!(windows) { 1142 } else { 31 });
        assert!(too_many_links(&e));
        assert!(!too_many_links(&std::io::Error::from_raw_os_error(2)));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn removes_a_link_and_never_its_target() {
        let root = tmp("unlink");
        let target = root.join("primary/node_modules");
        std::fs::create_dir_all(target.join("pkg")).unwrap();
        std::fs::write(target.join("pkg/index.js"), "keep").unwrap();
        let tree = root.join("merge");
        std::fs::create_dir_all(&tree).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, tree.join("node_modules")).unwrap();
        #[cfg(windows)]
        junction::create(&target, tree.join("node_modules")).unwrap();
        assert!(is_link(&tree.join("node_modules")));
        assert!(remove_link(&tree.join("node_modules")).unwrap());
        assert!(!tree.join("node_modules").exists());
        assert_eq!(std::fs::read_to_string(target.join("pkg/index.js")).unwrap(), "keep");
        assert!(!remove_link(&target).unwrap(), "a real folder isn't a link");
        assert!(target.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn covers_paths_and_what_is_under_them() {
        let list = vec![".cache".to_string(), "a/b/".to_string()];
        assert!(covers(&list, ".cache") && covers(&list, ".cache/x") && covers(&list, "a/b/c"));
        assert!(!covers(&list, ".cachex") && !covers(&list, "x/.cache") && !covers(&list, "a/bc"));
    }

    #[test]
    fn strips_prefixes_loosely() {
        let p = strip_prefix_loose(Path::new("/w/a/packages/ui"), Path::new("/w/a/")).unwrap();
        assert_eq!(p, PathBuf::from("packages/ui"));
        assert!(strip_prefix_loose(Path::new("/w/ab/x"), Path::new("/w/a")).is_none());
    }
}

//! The dependency fingerprint (PLAN-31, 31.3.1): a short SHA-256 over everything that
//! changes what an install puts in `node_modules`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tasktrail_core::proc;

use super::detect::{package_json, Detected, Pm};

/// The recipe's version: a later change to it can't reuse old copies.
const FORMAT: &str = "tt-deps-v1";

/// The `package.json` fields that change an install (a version bump or a script doesn't).
const FIELDS: [&str; 8] =
    ["dependencies", "devDependencies", "optionalDependencies", "peerDependencies", "overrides", "resolutions", "packageManager", "workspaces"];

/// The machine's part of the key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyEnv {
    pub os: String,
    pub arch: String,
    /// Node's module ABI (`process.versions.modules`), so native modules never meet the
    /// wrong Node.
    pub node_abi: String,
    /// The package manager's major version.
    pub pm_major: String,
}

impl KeyEnv {
    /// Asks Node and the package manager, in the project's folder (so `.nvmrc` shims and
    /// Yarn's `yarnPath` apply).
    pub fn detect(det: &Detected) -> KeyEnv {
        let ask = |line: &str| -> Option<String> {
            let mut cmd = proc::shell(line);
            cmd.current_dir(&det.dir);
            proc::run(cmd, Duration::from_secs(60)).ok().map(|o| o.trim().lines().last().unwrap_or("").trim().to_string()).filter(|s| !s.is_empty())
        };
        let node_abi = ask("node -p process.versions.modules").unwrap_or_else(|| "unknown".into());
        let pm_major = det.major.map(|m| m.to_string()).unwrap_or_else(|| {
            ask(&format!("{} --version", det.pm.name()))
                .and_then(|v| v.trim_start_matches('v').split('.').next().map(str::to_string))
                .unwrap_or_else(|| "unknown".into())
        });
        KeyEnv { os: std::env::consts::OS.into(), arch: std::env::consts::ARCH.into(), node_abi, pm_major }
    }
}

/// What goes into a key: the parts besides the Node project's own files.
#[derive(Debug, Clone, Default)]
pub struct KeyInputs {
    /// The repo's root (the worktree), for `key_files`.
    pub root: PathBuf,
    /// Files relative to `root` whose content changes what ends up in `node_modules`.
    pub key_files: Vec<String>,
    /// Workspace package folders (relative to the Node project), for workspaces (31.3.12).
    pub workspace_dirs: Vec<String>,
}

fn section(h: &mut Sha256, name: &str, bytes: &[u8]) {
    h.update(name.as_bytes());
    h.update(b"\0");
    h.update((bytes.len() as u64).to_le_bytes());
    h.update(bytes);
}

fn lf(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

/// The install-changing fields of a `package.json`, in a fixed order.
pub fn dep_fields(pkg: &Value) -> Vec<u8> {
    let picked: serde_json::Map<String, Value> =
        FIELDS.iter().filter_map(|f| pkg.get(*f).map(|v| (f.to_string(), v.clone()))).collect();
    // serde_json's map is sorted, so the text is the same however the file orders keys.
    serde_json::to_vec(&picked).unwrap_or_default()
}

/// Files under `dir` (relative, `/`), sorted.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push(p),
                Ok(t) if t.is_file() => out.push(p),
                _ => {}
            }
        }
    }
    out.sort();
    out
}

fn rel(p: &Path, base: &Path) -> String {
    p.strip_prefix(base).unwrap_or(p).to_string_lossy().replace('\\', "/")
}

/// The key: 16 hex digits.
pub fn key(det: &Detected, env: &KeyEnv, inputs: &KeyInputs) -> Result<String> {
    let mut h = Sha256::new();
    section(&mut h, "format", FORMAT.as_bytes());
    let pm = if det.pm == Pm::Yarn && det.berry { "yarn-berry" } else { det.pm.name() };
    section(&mut h, "pm", format!("{pm} {}", env.pm_major).as_bytes());
    section(&mut h, "env", format!("{} {} abi {}", env.os, env.arch, env.node_abi).as_bytes());
    let lock = std::fs::read(&det.lockfile).with_context(|| format!("reading {}", det.lockfile.display()))?;
    section(&mut h, "lockfile", &lf(&lock));
    let pkg = package_json(&det.dir).context("reading package.json")?;
    section(&mut h, "package.json", &dep_fields(&pkg));
    for f in [".npmrc", ".yarnrc", ".yarnrc.yml"] {
        if let Ok(b) = std::fs::read(det.dir.join(f)) {
            section(&mut h, f, &lf(&b));
        }
    }
    let patches = det.dir.join("patches");
    for p in files_under(&patches) {
        let b = std::fs::read(&p).with_context(|| format!("reading {}", p.display()))?;
        section(&mut h, &format!("patch {}", rel(&p, &patches)), &lf(&b));
    }
    let mut ws: Vec<&String> = inputs.workspace_dirs.iter().collect();
    ws.sort();
    for w in ws {
        let pkg = package_json(&det.dir.join(w)).unwrap_or(Value::Null);
        section(&mut h, &format!("workspace {w}"), &dep_fields(&pkg));
    }
    let mut extra: Vec<&String> = inputs.key_files.iter().collect();
    extra.sort();
    for f in extra {
        let b = std::fs::read(inputs.root.join(f)).unwrap_or_default();
        section(&mut h, &format!("key file {f}"), &lf(&b));
    }
    let digest = h.finalize();
    Ok(digest.iter().take(8).map(|b| format!("{b:02x}")).collect())
}

/// The stored folder's name: `yarn1-3f9c1a2b7d04e6f1`.
pub fn copy_name(det: &Detected, env: &KeyEnv, key: &str) -> String {
    format!("{}{}-{key}", det.pm.name(), env.pm_major)
}

#[cfg(test)]
mod tests {
    use super::super::detect::detect;
    use super::*;

    #[test]
    fn what_changes_the_key_and_what_doesnt() {
        let d = std::env::temp_dir().join(format!("tt-key-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("patches")).unwrap();
        std::fs::create_dir_all(d.join("prisma")).unwrap();
        let pkg = |deps: &str, version: &str| format!("{{\"name\":\"a\",\"version\":\"{version}\",\"scripts\":{{\"dev\":\"x\"}},\"dependencies\":{{{deps}}}}}");
        std::fs::write(d.join("package.json"), pkg("\"react\":\"19\"", "1.0.0")).unwrap();
        std::fs::write(d.join("package-lock.json"), "{\n  \"a\": 1\n}\n").unwrap();
        std::fs::write(d.join("prisma/schema.prisma"), "model A {}").unwrap();
        let env = KeyEnv { os: "linux".into(), arch: "x86_64".into(), node_abi: "127".into(), pm_major: "10".into() };
        let inputs = KeyInputs { root: d.clone(), key_files: vec!["prisma/schema.prisma".into()], workspace_dirs: vec![] };
        let k = || key(&detect(&d).unwrap(), &env, &inputs).unwrap();
        let first = k();
        assert_eq!(first.len(), 16);
        assert_eq!(k(), first, "the same inputs give the same key");
        std::fs::write(d.join("package-lock.json"), "{\r\n  \"a\": 1\r\n}\r\n").unwrap();
        assert_eq!(k(), first, "CRLF and LF lockfiles give the same key");
        std::fs::write(d.join("package.json"), pkg("\"react\":\"19\"", "2.0.0").replace("\"dev\":\"x\"", "\"dev\":\"y\"")).unwrap();
        assert_eq!(k(), first, "a version or scripts change doesn't count");
        let mut seen = vec![first.clone()];
        let mut changed = |what: &str| {
            let now = k();
            assert!(!seen.contains(&now), "{what} changes the key");
            seen.push(now);
        };
        std::fs::write(d.join("package.json"), pkg("\"react\":\"19.1\"", "2.0.0")).unwrap();
        changed("a dependency");
        std::fs::write(d.join("package-lock.json"), "{\"a\":2}").unwrap();
        changed("the lockfile");
        std::fs::write(d.join(".npmrc"), "legacy-peer-deps=true").unwrap();
        changed(".npmrc");
        std::fs::write(d.join("patches/react+19.patch"), "diff").unwrap();
        changed("a patch");
        std::fs::write(d.join("prisma/schema.prisma"), "model B {}").unwrap();
        changed("an extra key file");
        let det = detect(&d).unwrap();
        let other_abi = KeyEnv { node_abi: "131".into(), ..env.clone() };
        assert!(!seen.contains(&key(&det, &other_abi, &inputs).unwrap()), "Node's ABI changes the key");
        let other_pm = KeyEnv { pm_major: "11".into(), ..env.clone() };
        assert!(!seen.contains(&key(&det, &other_pm, &inputs).unwrap()), "the package manager's version changes the key");
        assert_eq!(copy_name(&det, &env, "abc"), "npm10-abc");
        let _ = std::fs::remove_dir_all(&d);
    }
}

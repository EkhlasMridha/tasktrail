//! Which package manager a Node project uses, and what sharing does for it (PLAN-31,
//! 31.3.9).

use std::path::{Path, PathBuf};

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pm {
    Npm,
    Yarn,
    Pnpm,
    Bun,
}

impl Pm {
    pub fn name(self) -> &'static str {
        match self {
            Pm::Npm => "npm",
            Pm::Yarn => "yarn",
            Pm::Pnpm => "pnpm",
            Pm::Bun => "bun",
        }
    }

    fn from_name(s: &str) -> Option<Pm> {
        match s {
            "npm" => Some(Pm::Npm),
            "yarn" => Some(Pm::Yarn),
            "pnpm" => Some(Pm::Pnpm),
            "bun" => Some(Pm::Bun),
            _ => None,
        }
    }

    /// The lockfiles this package manager writes, the usual one first.
    fn lockfiles(self) -> &'static [&'static str] {
        match self {
            Pm::Npm => &["package-lock.json", "npm-shrinkwrap.json"],
            Pm::Yarn => &["yarn.lock"],
            Pm::Pnpm => &["pnpm-lock.yaml"],
            Pm::Bun => &["bun.lock", "bun.lockb"],
        }
    }
}

/// What a Node project folder is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detected {
    /// The folder with `package.json` and the lockfile.
    pub dir: PathBuf,
    pub pm: Pm,
    pub lockfile: PathBuf,
    /// The major version from `package.json`'s `packageManager`, when it names one.
    pub major: Option<u32>,
    /// Yarn 2 or later.
    pub berry: bool,
    /// Yarn 2+'s linker: `node-modules`, `pnp` (its default) or `pnpm`.
    pub linker: Option<String>,
    /// Has a `workspaces` field.
    pub workspaces: bool,
}

impl Detected {
    /// TaskTrail shares this project's `node_modules`: npm, Yarn classic, and Yarn 2+ with
    /// `nodeLinker: node-modules`. pnpm, Bun and Yarn PnP already share through their own
    /// stores (31.3.9).
    pub fn shares(&self) -> bool {
        match self.pm {
            Pm::Npm => true,
            Pm::Yarn => !self.berry || self.linker.as_deref() == Some("node-modules"),
            Pm::Pnpm | Pm::Bun => false,
        }
    }

    /// What the settings and the card call it.
    pub fn label(&self) -> String {
        match (self.pm, self.berry) {
            (Pm::Yarn, true) if !self.shares() => "Yarn PnP".into(),
            (Pm::Yarn, true) => "Yarn 2+".into(),
            (Pm::Yarn, false) => "Yarn classic".into(),
            (pm, _) => pm.name().into(),
        }
    }

    /// The locked install: what TaskTrail runs when the project has no `install` command.
    pub fn locked_install(&self) -> &'static str {
        match (self.pm, self.berry) {
            (Pm::Npm, _) => "npm ci",
            (Pm::Yarn, false) => "yarn install --frozen-lockfile",
            (Pm::Yarn, true) => "yarn install --immutable",
            (Pm::Pnpm, _) => "pnpm install --frozen-lockfile",
            (Pm::Bun, _) => "bun install --frozen-lockfile",
        }
    }

    /// Runs a `package.json` script: `npm run x`, `yarn run x`.
    pub fn run_script(&self, script: &str) -> String {
        format!("{} run {script}", self.pm.name())
    }
}

/// Reads `package.json` in `dir` (None when there is none or it doesn't parse).
pub fn package_json(dir: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(dir.join("package.json")).ok()?).ok()
}

/// `yarn@4.1.0+sha512...` → (yarn, 4).
fn package_manager_field(pkg: &Value) -> Option<(Pm, Option<u32>)> {
    let field = pkg.get("packageManager")?.as_str()?.trim();
    let (name, version) = field.split_once('@').unwrap_or((field, ""));
    let pm = Pm::from_name(name.trim())?;
    let major = version.split(['.', '+', '-']).next().and_then(|m| m.trim().parse().ok());
    Some((pm, major))
}

/// `nodeLinker: node-modules` in `.yarnrc.yml`.
fn yarn_linker(dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(dir.join(".yarnrc.yml")).ok()?;
    text.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        (k.trim() == "nodeLinker").then(|| v.split('#').next().unwrap_or("").trim().trim_matches(['"', '\'']).to_string())
    })
}

/// The project in `dir`, if it has a `package.json` and a lockfile. The `packageManager`
/// field wins over the lockfile guess; with no lockfile there is nothing to share.
pub fn detect(dir: &Path) -> Option<Detected> {
    let pkg = package_json(dir)?;
    let field = package_manager_field(&pkg);
    let found = |pm: Pm| pm.lockfiles().iter().map(|f| dir.join(f)).find(|p| p.is_file());
    let (pm, lockfile, major) = match field {
        Some((pm, major)) => (pm, found(pm)?, major),
        None => [Pm::Npm, Pm::Yarn, Pm::Pnpm, Pm::Bun].into_iter().find_map(|pm| found(pm).map(|l| (pm, l, None)))?,
    };
    let mut berry = false;
    let mut linker = None;
    if pm == Pm::Yarn {
        berry = match major {
            Some(m) => m >= 2,
            None => {
                dir.join(".yarnrc.yml").is_file()
                    || std::fs::read_to_string(&lockfile).is_ok_and(|t| t.lines().take(20).any(|l| l.starts_with("__metadata:")))
            }
        };
        if berry {
            linker = Some(yarn_linker(dir).unwrap_or_else(|| "pnp".into()));
        }
    }
    let workspaces = pkg.get("workspaces").is_some_and(|w| !w.is_null());
    Some(Detected { dir: dir.to_path_buf(), pm, lockfile, major, berry, linker, workspaces })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(name: &str, files: &[(&str, &str)]) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tt-detect-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        for (f, text) in files {
            std::fs::write(d.join(f), text).unwrap();
        }
        d
    }

    #[test]
    fn each_row_of_the_table() {
        let pkg = ("package.json", "{\"name\":\"a\"}");
        let cases: Vec<(&str, Vec<(&str, &str)>, Option<(&str, bool, &str)>)> = vec![
            ("npm", vec![pkg, ("package-lock.json", "{}")], Some(("npm", true, "npm ci"))),
            ("yarn1", vec![pkg, ("yarn.lock", "# yarn lockfile v1\n")], Some(("Yarn classic", true, "yarn install --frozen-lockfile"))),
            ("berry-nm", vec![pkg, ("yarn.lock", "__metadata:\n  version: 8\n"), (".yarnrc.yml", "nodeLinker: \"node-modules\"\n")], Some(("Yarn 2+", true, "yarn install --immutable"))),
            ("berry-pnp", vec![pkg, ("yarn.lock", "__metadata:\n"), (".yarnrc.yml", "yarnPath: .yarn/x.cjs\n")], Some(("Yarn PnP", false, "yarn install --immutable"))),
            ("pnpm", vec![pkg, ("pnpm-lock.yaml", "lockfileVersion: 9")], Some(("pnpm", false, "pnpm install --frozen-lockfile"))),
            ("bun", vec![pkg, ("bun.lock", "{}")], Some(("bun", false, "bun install --frozen-lockfile"))),
            ("none", vec![pkg], None),
            (
                "field",
                vec![("package.json", "{\"packageManager\":\"yarn@1.22.19\"}"), ("yarn.lock", ""), ("package-lock.json", "{}")],
                Some(("Yarn classic", true, "yarn install --frozen-lockfile")),
            ),
            ("field4", vec![("package.json", "{\"packageManager\":\"yarn@4.1.0+sha512.abc\"}"), ("yarn.lock", "")], Some(("Yarn PnP", false, "yarn install --immutable"))),
        ];
        for (name, files, want) in cases {
            let d = project(name, &files);
            let got = detect(&d).map(|x| (x.label(), x.shares(), x.locked_install().to_string()));
            assert_eq!(got, want.map(|(l, s, i)| (l.to_string(), s, i.to_string())), "{name}");
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    #[test]
    fn the_package_manager_field_gives_the_major_version() {
        let d = project("major", &[("package.json", "{\"packageManager\":\"npm@10.8.2\",\"workspaces\":[\"packages/*\"]}"), ("package-lock.json", "{}")]);
        let x = detect(&d).unwrap();
        assert_eq!((x.pm, x.major, x.workspaces), (Pm::Npm, Some(10), true));
        let _ = std::fs::remove_dir_all(&d);
    }
}

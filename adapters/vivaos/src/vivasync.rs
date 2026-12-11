//! Running vivasync (`vivaos-sync.js`). `TASKTRAIL_VIVASYNC` points at another program
//! (tests use a fake `.cmd`); a `.js` runs with `node`, a `.cmd` / `.bat` with `cmd`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{anyhow, bail, Result};

#[derive(Debug, Clone)]
pub struct Vivasync {
    pub program: PathBuf,
}

impl Vivasync {
    /// `TASKTRAIL_VIVASYNC`, else `vivaos-sync.js` next to vivasync's `config.json`.
    pub fn find(config: Option<&Path>) -> Option<Vivasync> {
        if let Some(p) = std::env::var_os("TASKTRAIL_VIVASYNC") {
            return Some(Vivasync { program: p.into() });
        }
        let js = config?.parent()?.join("vivaos-sync.js");
        js.exists().then_some(Vivasync { program: js })
    }

    fn command(&self) -> Command {
        let ext = self.program.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        let mut c = match ext.as_str() {
            "js" => {
                let mut c = Command::new("node");
                c.arg(&self.program);
                c
            }
            "cmd" | "bat" => {
                let mut c = Command::new("cmd");
                c.args(["/d", "/c"]).arg(&self.program);
                c
            }
            _ => Command::new(&self.program),
        };
        c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        c
    }

    /// Runs it in `dir`; the output, or an error with what it printed.
    pub fn run(&self, dir: &Path, args: &[&str]) -> Result<String> {
        let out = self.command().current_dir(dir).args(args).output().map_err(|e| anyhow!("could not run vivasync ({}): {e}", self.program.display()))?;
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let why = if err.is_empty() { stdout } else { err };
            bail!("vivasync {}: {}", args.first().unwrap_or(&""), why.lines().filter(|l| !l.trim().is_empty()).take(8).collect::<Vec<_>>().join("; "));
        }
        Ok(stdout)
    }

    /// A new no-card task in the work log: its `NV-` id.
    pub fn new_task(&self, dir: &Path, title: &str) -> Result<String> {
        let out = self.run(dir, &["task", title])?;
        find_task_id(&out).ok_or_else(|| anyhow!("vivasync gave no task id: {out}"))
    }

    /// Records which VivaOS project a card is in (for the work log and daily updates).
    pub fn classify(&self, dir: &Path, code: &str, project: &str, title: &str) -> Result<()> {
        self.run(dir, &["classify", code, project, title]).map(drop)
    }

    /// The worktree's own card, so commits there get tagged with it.
    pub fn set_worktree_card(&self, worktree: &Path, code: &str) -> Result<()> {
        self.run(worktree, &["active", "--here", code]).map(drop)
    }

    /// `config check`: the problems, if the file is not valid.
    pub fn check(&self, dir: &Path) -> Result<()> {
        self.run(dir, &["config", "check"]).map(drop)
    }

    /// `install`: hooks follow the repos and branch rules.
    pub fn install(&self, dir: &Path) -> Result<String> {
        self.run(dir, &["install"])
    }
}

fn find_task_id(out: &str) -> Option<String> {
    out.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-')).find(|w| crate::is_task_id(w)).map(|w| w.to_uppercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_task_id() {
        assert_eq!(find_task_id("Logged NV-1A2B3C for 2026-12-12 (saas) on main @ abc: x").as_deref(), Some("NV-1A2B3C"));
        assert_eq!(find_task_id("Already logged"), None);
    }

    #[test]
    fn runs_a_cmd_program_and_reports_failures() {
        let dir = std::env::temp_dir().join(format!("tt-vivasync-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join("fake.cmd");
        std::fs::write(&fake, "@echo off\r\nif \"%1\"==\"task\" (echo Logged NV-00AA11 for today: %~2& exit /b 0)\r\necho bad rule: %1 1>&2\r\nexit /b 1\r\n").unwrap();
        let v = Vivasync { program: fake };
        assert_eq!(v.new_task(&dir, "Fix the login").unwrap(), "NV-00AA11");
        let err = v.check(&dir).unwrap_err().to_string();
        assert!(err.contains("bad rule: config"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

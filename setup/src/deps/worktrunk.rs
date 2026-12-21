//! Worktrunk's background hooks and shared dependencies (PLAN-31, 31.3.13).
//!
//! `wt switch` runs `post-start` and `post-switch` hooks in the background after it
//! returns. A hook running `tasktrail deps ensure .` takes the same worktree lock as
//! TaskTrail, so TaskTrail can give the worktree its `node_modules` at once. A hook that
//! runs a plain package-manager install takes no lock: TaskTrail can't share alongside
//! it without two installs in one folder, so it only says to change the hook.

use std::path::Path;
use std::time::Duration;

use serde::Deserialize;
use tasktrail_core::proc;

/// What the worktree's background hooks do about dependencies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hooks {
    /// No background hook installs: TaskTrail installs or shares by itself.
    NoInstall,
    /// A hook runs `tasktrail deps ensure`: safe alongside TaskTrail (same lock).
    Ensure,
    /// A hook installs on its own (`<kind> <name>: <command>`).
    PlainInstall(String),
    /// Worktrunk couldn't say (an old version, a failed call).
    Unknown,
}

#[derive(Debug, Deserialize)]
struct Hook {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    template: String,
}

/// Asks Worktrunk (`program`) for the background hooks that apply in `worktree`.
pub fn background_hooks(program: &str, worktree: &Path) -> Hooks {
    let mut cmd = proc::command(program);
    cmd.arg("-C").arg(worktree).args(["hook", "show", "--format", "json"]);
    match proc::run(cmd, Duration::from_secs(30)) {
        Ok(out) => classify(&out),
        Err(e) => {
            tracing::debug!("{program} hook show: {e:#}");
            Hooks::Unknown
        }
    }
}

/// Reads `wt hook show --format json` output (stderr may be mixed in).
pub fn classify(out: &str) -> Hooks {
    let (Some(a), Some(b)) = (out.find('['), out.rfind(']')) else { return Hooks::Unknown };
    let Ok(hooks) = serde_json::from_str::<Vec<Hook>>(&out[a..=b]) else { return Hooks::Unknown };
    let mut ensure = false;
    for h in hooks.iter().filter(|h| h.kind == "post-start" || h.kind == "post-switch") {
        if h.template.contains("tasktrail deps ensure") {
            ensure = true;
        } else if installs(&h.template) {
            return Hooks::PlainInstall(format!("{} {}: {}", h.kind, h.name, h.template.trim()));
        }
    }
    if ensure { Hooks::Ensure } else { Hooks::NoInstall }
}

/// A command line that runs a package-manager install somewhere in it.
fn installs(line: &str) -> bool {
    line.split(['&', ';', '|', '\n']).any(|part| {
        let words: Vec<&str> = part.split_whitespace().collect();
        match words.as_slice() {
            ["yarn"] => true,
            ["yarn" | "npm" | "pnpm" | "bun", sub, ..] => matches!(*sub, "install" | "i" | "ci" | "add"),
            _ => false,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn json(kind: &str, template: &str) -> String {
        format!(r#"[{{"type":"pre-start","name":"env","template":"bash setup.sh"}},{{"type":"{kind}","source":"user","name":"install","template":"{template}","needs_approval":false}}]"#)
    }

    #[test]
    fn an_ensure_hook_is_safe() {
        assert_eq!(classify(&json("post-start", "tasktrail deps ensure .")), Hooks::Ensure);
    }

    #[test]
    fn a_plain_install_is_named() {
        assert_eq!(classify(&json("post-start", "yarn install")), Hooks::PlainInstall("post-start install: yarn install".into()));
        assert!(matches!(classify(&json("post-switch", "cd web && npm ci")), Hooks::PlainInstall(_)));
        assert!(matches!(classify(&json("post-start", "yarn")), Hooks::PlainInstall(_)));
    }

    #[test]
    fn blocking_hooks_and_other_commands_are_left_alone() {
        assert_eq!(classify(&json("pre-start", "yarn install")), Hooks::NoInstall);
        assert_eq!(classify(&json("post-start", "yarn dev")), Hooks::NoInstall);
        assert_eq!(classify("[]"), Hooks::NoInstall);
    }

    #[test]
    fn output_that_isnt_json_is_unknown() {
        assert_eq!(classify("error: unrecognized subcommand 'hook'"), Hooks::Unknown);
    }
}

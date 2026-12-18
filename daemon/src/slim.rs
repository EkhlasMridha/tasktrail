//! Slimmer Claude side runs (PLAN-30, 30.1a): the VivaOS calls and "Resolve with Claude"
//! run without the repo's `CLAUDE.md`, the project's settings, slash commands, other MCP
//! servers and (for VivaOS) built-in tools. Each flag is used only when the installed
//! Claude Code lists it in `claude --help`; a missing one leaves the call as before.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::Duration;

use serde_json::{json, Value};
use tracing::{info, warn};

/// The flags this uses, as `claude --help` lists them.
const FLAGS: [&str; 6] = ["--strict-mcp-config", "--mcp-config", "--tools", "--system-prompt", "--setting-sources", "--disable-slash-commands"];

const VIVAOS_PROMPT: &str = "You call VivaOS tools and answer in the given JSON.";
const RESOLVER_PROMPT: &str = "You help resolve merge conflicts: read the code and its history, change no files, and answer in the given JSON.";

/// What the installed Claude Code offers, read once per daemon start.
#[derive(Debug, Default)]
pub(crate) struct Slim {
    /// The flags of `FLAGS` that `claude --help` lists.
    flags: Vec<&'static str>,
    /// Claude Code's own config (`~/.claude.json`), for the vivaos server's entry.
    config: Option<Value>,
}

static SLIM: OnceLock<Slim> = OnceLock::new();

fn slim() -> &'static Slim {
    SLIM.get_or_init(|| {
        let mut help = crate::resolve::claude_process();
        help.arg("--help").stdin(Stdio::null()).env_remove("CLAUDECODE");
        let text = match tasktrail_core::proc::run_code(help, Duration::from_secs(20)) {
            Ok((_, text)) => text,
            Err(e) => {
                warn!("reading claude --help: {e:#}");
                String::new()
            }
        };
        let config = crate::providers::claude_config_file().ok().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| serde_json::from_str(&t).ok());
        let s = Slim::new(&text, config);
        info!(flags = ?s.flags, "Claude Code's flags for slim side runs");
        s
    })
}

static VERSION: OnceLock<Option<(u32, u32, u32)>> = OnceLock::new();

/// The installed Claude Code's version (`claude --version`), once per daemon start.
pub(crate) fn claude_version() -> Option<(u32, u32, u32)> {
    *VERSION.get_or_init(|| {
        let mut v = crate::resolve::claude_process();
        v.arg("--version").stdin(Stdio::null()).env_remove("CLAUDECODE");
        let text = tasktrail_core::proc::run_code(v, Duration::from_secs(20)).map(|(_, t)| t).unwrap_or_default();
        let found = parse_version(&text);
        info!(version = ?found, "Claude Code's version");
        found
    })
}

/// "2.1.353 (Claude Code)" → (2, 1, 353).
pub(crate) fn parse_version(text: &str) -> Option<(u32, u32, u32)> {
    let word = text.split_whitespace().find(|w| w.chars().next().is_some_and(|c| c.is_ascii_digit()) && w.contains('.'))?;
    let mut parts = word.split('.').map(|p| p.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse::<u32>().ok());
    Some((parts.next()??, parts.next()??, parts.next().flatten().unwrap_or(0)))
}

/// The first version known here to have the `StopFailure` hook event (PLAN-30.md, 30.17b;
/// 2.1.352 had it). An older one doesn't get it in its settings file, so it doesn't stop
/// on an unknown event; the screen check still finds its limit.
const STOP_FAILURE_SINCE: (u32, u32, u32) = (2, 1, 300);

/// The vivaos server's entry for `dir`, for the direct bridge calls (PLAN-30.md, 30.1b).
pub(crate) fn vivaos_entry(dir: &Path) -> Option<Value> {
    slim().vivaos_entry(dir)
}

pub(crate) fn has_stop_failure(version: Option<(u32, u32, u32)>) -> bool {
    version.is_some_and(|v| v >= STOP_FAILURE_SINCE)
}

/// Whether `help` lists `flag` as an option of its own.
fn lists(help: &str, flag: &str) -> bool {
    help.split(|c: char| c.is_whitespace() || c == ',').any(|t| t == flag)
}

impl Slim {
    pub(crate) fn new(help: &str, config: Option<Value>) -> Self {
        Slim { flags: FLAGS.into_iter().filter(|f| lists(help, f)).collect(), config }
    }

    fn has(&self, flag: &str) -> bool {
        self.flags.contains(&flag)
    }

    /// The vivaos server's entry: the folder's own (local scope), the repo's `.mcp.json`
    /// (project scope), then the user's.
    pub(crate) fn vivaos_entry(&self, dir: &Path) -> Option<Value> {
        let local = self.config.as_ref().and_then(|c| c["projects"][crate::providers::trust_key(dir)]["mcpServers"]["vivaos"].as_object().cloned());
        let project = || {
            let text = std::fs::read_to_string(dir.join(".mcp.json")).ok()?;
            serde_json::from_str::<Value>(&text).ok()?["mcpServers"]["vivaos"].as_object().cloned()
        };
        let user = || self.config.as_ref().and_then(|c| c["mcpServers"]["vivaos"].as_object().cloned());
        local.or_else(project).or_else(user).map(Value::Object)
    }

    /// The arguments for a VivaOS call in `dir`; `mcp_file` is where the vivaos-only MCP
    /// config is written. Without the vivaos entry, the MCP servers and settings stay as
    /// they were (so the vivaos server is still found), and only the rest applies.
    pub(crate) fn vivaos_args(&self, dir: &Path, mcp_file: &Path) -> Vec<String> {
        let mut args = Vec::new();
        if self.has("--strict-mcp-config") && self.has("--mcp-config") && self.has("--setting-sources") {
            if let Some(entry) = self.vivaos_entry(dir) {
                let config = json!({ "mcpServers": { "vivaos": entry } });
                match tasktrail_core::store::write_atomic(mcp_file, &serde_json::to_vec_pretty(&config).unwrap_or_default()) {
                    Ok(()) => args.extend(["--strict-mcp-config".into(), "--mcp-config".into(), mcp_file.display().to_string(), "--setting-sources".into(), "user".into()]),
                    Err(e) => warn!(path = %mcp_file.display(), "writing the vivaos MCP config: {e:#}"),
                }
            }
        }
        if self.has("--tools") {
            args.extend(["--tools".into(), String::new()]);
        }
        self.common(&mut args, VIVAOS_PROMPT);
        args
    }

    /// The arguments for "Resolve with Claude": no MCP servers and no project settings,
    /// but its read-only built-in tools.
    pub(crate) fn resolver_args(&self) -> Vec<String> {
        let mut args = Vec::new();
        if self.has("--strict-mcp-config") {
            args.push("--strict-mcp-config".into());
        }
        if self.has("--setting-sources") {
            args.extend(["--setting-sources".into(), "user".into()]);
        }
        self.common(&mut args, RESOLVER_PROMPT);
        args
    }

    fn common(&self, args: &mut Vec<String>, prompt: &str) {
        if self.has("--system-prompt") {
            args.extend(["--system-prompt".into(), prompt.into()]);
        }
        if self.has("--disable-slash-commands") {
            args.push("--disable-slash-commands".into());
        }
    }
}

/// Where the vivaos-only MCP config goes.
fn mcp_file() -> PathBuf {
    tasktrail_core::paths::daemon_dir().join("vivaos-mcp.json")
}

/// The `claude` program for a VivaOS call in `dir`.
pub(crate) fn vivaos_claude(dir: &Path) -> Command {
    let mut c = crate::resolve::claude_process();
    c.args(slim().vivaos_args(dir, &mcp_file()));
    c
}

/// The `claude` program for "Resolve with Claude".
pub(crate) fn resolver_claude() -> Command {
    let mut c = crate::resolve::claude_process();
    c.args(slim().resolver_args());
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    const HELP: &str = "Options:\n  --strict-mcp-config   Only use MCP servers from --mcp-config,\n  --mcp-config <configs...>  Load MCP servers\n  \
        --tools <tools...>   Built-in tools\n  --system-prompt <prompt>  System prompt\n  --system-prompt[-file] x\n  \
        --setting-sources <sources>  Comma-separated\n  --disable-slash-commands  Disable all skills";

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tt-slim-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn the_new_flags_come_only_when_claude_has_them() {
        let dir = temp("flags");
        let file = dir.join("vivaos-mcp.json");
        let config = json!({"mcpServers": {"vivaos": {"type": "stdio", "command": "node", "args": ["bridge.js"]}, "other": {"command": "x"}}});
        let s = Slim::new(HELP, Some(config.clone()));
        assert_eq!(s.flags.len(), FLAGS.len());
        let a = s.vivaos_args(&dir, &file);
        let at = |f: &str| a.iter().position(|x| x == f).unwrap_or_else(|| panic!("{f} missing: {a:?}"));
        assert_eq!(a[at("--mcp-config") + 1], file.display().to_string());
        assert_eq!(a[at("--setting-sources") + 1], "user");
        assert_eq!(a[at("--tools") + 1], "");
        assert_eq!(a[at("--system-prompt") + 1], VIVAOS_PROMPT);
        at("--strict-mcp-config");
        at("--disable-slash-commands");
        let written: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(written, json!({"mcpServers": {"vivaos": config["mcpServers"]["vivaos"]}}), "only the vivaos server");

        // An older Claude Code: nothing new.
        let old = Slim::new("Options:\n  --model <model>\n  --allowedTools <tools...>\n  --mcp-config-x\n", Some(config));
        assert!(old.vivaos_args(&dir, &file).is_empty() && old.resolver_args().is_empty());

        // Without the vivaos entry the MCP servers and settings stay; the rest applies.
        let none = Slim::new(HELP, None);
        let a = none.vivaos_args(&dir, &dir.join("none.json"));
        assert!(!a.iter().any(|x| x == "--strict-mcp-config" || x == "--setting-sources"), "{a:?}");
        assert!(a.iter().any(|x| x == "--tools"), "{a:?}");

        // The resolver keeps its tools.
        let r = s.resolver_args();
        assert!(r.contains(&"--strict-mcp-config".to_string()) && !r.contains(&"--tools".to_string()), "{r:?}");
        assert!(r.contains(&RESOLVER_PROMPT.to_string()), "{r:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_folders_own_vivaos_server_comes_first() {
        let dir = temp("entry");
        let key = crate::providers::trust_key(&dir);
        let mut config = json!({"mcpServers": {"vivaos": {"command": "user"}}, "projects": {}});
        let s = Slim::new(HELP, Some(config.clone()));
        assert_eq!(s.vivaos_entry(&dir), Some(json!({"command": "user"})));
        std::fs::write(dir.join(".mcp.json"), r#"{"mcpServers":{"vivaos":{"command":"project"}}}"#).unwrap();
        assert_eq!(s.vivaos_entry(&dir), Some(json!({"command": "project"})));
        config["projects"][key] = json!({"mcpServers": {"vivaos": {"command": "local"}}});
        assert_eq!(Slim::new(HELP, Some(config)).vivaos_entry(&dir), Some(json!({"command": "local"})));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "needs Claude Code installed"]
    fn the_installed_claude_code_has_the_flags() {
        let s = slim();
        assert_eq!(s.flags.len(), FLAGS.len(), "{:?}", s.flags);
    }
}

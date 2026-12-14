//! Agent providers (PLAN.md, section 19): the command line that runs a card's agent in
//! Claude Code, opencode or Codex, and how each reports its progress to the daemon. All
//! three end up calling `tasktrail hook` with Claude-shaped events, so the daemon follows
//! them the same way.

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use portable_pty::CommandBuilder;
use serde_json::json;
use tasktrail_core::model::Provider;
use tasktrail_proto::ProviderInfo;

use crate::hooks;

/// How to start a card agent's CLI.
#[derive(Debug, Clone)]
pub(crate) struct AgentLaunch {
    pub provider: Provider,
    /// Chosen by TaskTrail for Claude and opencode; for Codex the id it reported, or empty
    /// for a new session.
    pub session_id: String,
    pub resume: bool,
    /// `None`: the CLI's own default.
    pub model: Option<String>,
    /// A folder the agent may use besides its working folder (the card's folder).
    pub add_dir: Option<PathBuf>,
    /// The first prompt; only for a new session.
    pub prompt: Option<String>,
}

/// A new session id, for the providers that take ours.
pub(crate) fn new_session_id(provider: Provider) -> String {
    match provider {
        Provider::Claude => uuid::Uuid::new_v4().to_string(),
        // opencode wants ids that start with "ses".
        Provider::Opencode => format!("ses_{}", uuid::Uuid::new_v4().simple()),
        // Codex picks its own; its SessionStart hook tells us.
        Provider::Codex => String::new(),
    }
}

/// The environment variable that replaces a provider's command (tests use fakes).
fn override_var(provider: Provider) -> &'static str {
    match provider {
        Provider::Claude => "TASKTRAIL_CLAUDE",
        Provider::Opencode => "TASKTRAIL_OPENCODE",
        Provider::Codex => "TASKTRAIL_CODEX",
    }
}

/// The program and its leading arguments for a provider. On Windows an npm shim
/// (`opencode.cmd`) is read and its real target run instead, so the prompt never goes
/// through cmd.exe (which would treat `&`, `|` and `%` in it as its own).
pub(crate) fn argv(provider: Provider) -> Vec<OsString> {
    let name = std::env::var(override_var(provider)).ok().filter(|p| !p.trim().is_empty()).unwrap_or_else(|| provider.key().to_string());
    let path = if Path::new(&name).components().count() > 1 || Path::new(&name).extension().is_some() {
        Some(PathBuf::from(&name))
    } else {
        find_on_path(&name)
    };
    let Some(path) = path else { return vec![name.into()] };
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    if ext == "cmd" || ext == "bat" {
        if let Some(target) = shim_target(&path) {
            return target;
        }
        return vec!["cmd.exe".into(), "/d".into(), "/c".into(), path.into()];
    }
    vec![path.into()]
}

/// The first PATH entry with the program, as Windows would run it (`.exe`, `.cmd`,
/// `.bat`: not npm's extensionless shell script, which only looks like a program).
fn find_on_path(name: &str) -> Option<PathBuf> {
    let exts: &[&str] = if cfg!(windows) { &["exe", "cmd", "bat"] } else { &[""] };
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        for ext in exts {
            let p = if ext.is_empty() { dir.join(name) } else { dir.join(format!("{name}.{ext}")) };
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// What an npm shim runs: `"%dp0%\node_modules\...\opencode.exe" %*` or
/// `"%_prog%" "%dp0%\node_modules\...\codex.js" %*` (with node).
fn shim_target(shim: &Path) -> Option<Vec<OsString>> {
    let text = std::fs::read_to_string(shim).ok()?;
    let dir = shim.parent()?;
    let quoted = text.split('"').skip(1).step_by(2).find(|s| s.contains("%dp0%") && s.contains("node_modules"))?;
    let rel = quoted.replace("%dp0%", "").trim_start_matches(['\\', '/']).to_string();
    let target = dir.join(rel);
    if !target.is_file() {
        return None;
    }
    let ext = target.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    match ext.as_str() {
        "exe" => Some(vec![target.into()]),
        "js" | "mjs" | "cjs" => {
            let node = Some(dir.join("node.exe")).filter(|p| p.is_file()).or_else(|| find_on_path("node"))?;
            Some(vec![node.into(), target.into()])
        }
        _ => None,
    }
}

/// The command for a card agent's session `session` (TaskTrail's id, for the hooks).
pub(crate) fn command(launch: &AgentLaunch, session: &str) -> Result<CommandBuilder> {
    let argv = argv(launch.provider);
    let mut b = CommandBuilder::new(&argv[0]);
    b.args(&argv[1..]);
    // cmd.exe (a `.cmd` that isn't an npm shim) would cut the prompt at a line break and
    // treat `&`, `|`, `%` in it as its own: the prompt goes in a file, the CLI is told to read it.
    let through_cmd = argv[0].to_string_lossy().eq_ignore_ascii_case("cmd.exe");
    let launch = &match &launch.prompt {
        Some(p) if through_cmd && p.contains(['\r', '\n', '&', '|', '<', '>', '^', '%', '"']) => {
            AgentLaunch { prompt: Some(prompt_file(session, p)?), ..launch.clone() }
        }
        _ => launch.clone(),
    };
    for a in args(launch, session)? {
        b.arg(a);
    }
    if launch.provider == Provider::Opencode {
        b.env("OPENCODE_CONFIG_CONTENT", opencode_config(launch)?.to_string());
        b.env("TASKTRAIL_HOOK_EXE", tasktrail_core::paths::sibling_exe("tasktrail"));
        b.env("TASKTRAIL_AGENT_SESSION", &launch.session_id);
    }
    Ok(b)
}

/// Writes a prompt to the session's folder; returns the one-line prompt that points to it.
fn prompt_file(session: &str, prompt: &str) -> Result<String> {
    let dir = tasktrail_core::paths::daemon_dir().join("sessions").join(session);
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join("prompt.md");
    tasktrail_core::store::write_atomic(&path, prompt.as_bytes())?;
    Ok(format!("Your full instructions are in {}: read that file and follow it.", slashes(&path)))
}

/// The arguments after the program.
fn args(launch: &AgentLaunch, session: &str) -> Result<Vec<OsString>> {
    let mut a: Vec<OsString> = Vec::new();
    let prompt = launch.prompt.as_ref().filter(|_| !launch.resume);
    match launch.provider {
        Provider::Claude => {
            a.push("--settings".into());
            a.push(hooks::write_settings(session)?.into());
            a.push(if launch.resume { "--resume" } else { "--session-id" }.into());
            a.push(launch.session_id.clone().into());
            if let Some(m) = &launch.model {
                a.extend(["--model".into(), m.into()]);
            }
            if let Some(d) = &launch.add_dir {
                a.extend(["--add-dir".into(), d.into()]);
            }
            if let Some(p) = prompt {
                // `--add-dir` takes many values: without `--` it swallows the prompt.
                a.extend(["--".into(), p.into()]);
            }
        }
        Provider::Opencode => {
            // Its own server, so this session's config (model, plugin) applies to it.
            a.extend(["--standalone".into(), "--session".into(), launch.session_id.clone().into()]);
            if let Some(p) = prompt {
                a.extend(["--prompt".into(), p.into()]);
            }
        }
        Provider::Codex => {
            let resume = launch.resume && !launch.session_id.is_empty();
            if resume {
                a.extend(["resume".into(), launch.session_id.clone().into()]);
            }
            for c in codex_hooks(&hooks::hook_command()) {
                a.extend(["-c".into(), c.into()]);
            }
            if let Some(m) = &launch.model {
                a.extend(["-m".into(), m.into()]);
            }
            if let Some(d) = &launch.add_dir {
                a.extend(["--add-dir".into(), d.into()]);
            }
            if !resume {
                if let Some(p) = launch.prompt.as_ref() {
                    a.push(p.into());
                }
            }
        }
    }
    Ok(a)
}

/// Codex's hooks, as `-c` overrides: the events TaskTrail follows, each running
/// `tasktrail hook` (it reads `hook_event_name` from the payload, as for Claude).
fn codex_hooks(command: &str) -> Vec<String> {
    const EVENTS: [&str; 6] = ["SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "PermissionRequest", "Stop"];
    EVENTS
        .iter()
        .map(|e| {
            let matcher = if matches!(*e, "PreToolUse" | "PostToolUse" | "PermissionRequest") { "matcher=\"*\"," } else { "" };
            format!("hooks.{e}=[{{{matcher}hooks=[{{type=\"command\",command={},timeout=5}}]}}]", toml_string(command))
        })
        .collect()
}

fn toml_string(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// opencode's config for this session, merged into the user's own: TaskTrail's plugin,
/// the model, and the card folder allowed.
fn opencode_config(launch: &AgentLaunch) -> Result<serde_json::Value> {
    let plugin = write_opencode_plugin()?;
    let mut c = json!({ "plugins": [slashes(&plugin)] });
    if let Some(m) = &launch.model {
        c["model"] = json!(m);
    }
    if let Some(d) = &launch.add_dir {
        c["permissions"] = json!([{ "action": "external_directory", "resource": format!("{}/**", slashes(d)), "effect": "allow" }]);
    }
    Ok(c)
}

fn slashes(p: &Path) -> String {
    p.display().to_string().replace('\\', "/")
}

/// The plugin that turns opencode's hooks and events into `tasktrail hook` calls.
const OPENCODE_PLUGIN: &str = include_str!("opencode_plugin.mjs");

/// Writes the plugin (a folder with `package.json`, as opencode wants) when it changed.
fn write_opencode_plugin() -> Result<PathBuf> {
    let dir = tasktrail_core::paths::daemon_dir().join("providers").join("opencode-plugin");
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let package = r#"{"name":"tasktrail-hooks","version":"1.0.0","type":"module","main":"./index.mjs","exports":{".":"./index.mjs"}}"#;
    for (name, text) in [("package.json", package), ("index.mjs", OPENCODE_PLUGIN)] {
        let path = dir.join(name);
        if std::fs::read_to_string(&path).ok().as_deref() != Some(text) {
            tasktrail_core::store::write_atomic(&path, text.as_bytes())?;
        }
    }
    Ok(dir)
}

/// Claude's model aliases, offered in the model chooser.
pub(crate) const CLAUDE_MODELS: [&str; 3] = ["opus", "sonnet", "haiku"];

/// Which CLIs run here, and their models. Blocking: run it off the event loop.
pub(crate) fn detect() -> Vec<ProviderInfo> {
    Provider::ALL.iter().map(|p| detect_one(*p)).collect()
}

fn detect_one(provider: Provider) -> ProviderInfo {
    let mut info = ProviderInfo { provider, version: None, problem: None, models: vec![] };
    match run(provider, &["--version"], Duration::from_secs(15)) {
        Ok(out) => info.version = out.lines().map(str::trim).find(|l| !l.is_empty()).map(|l| l.chars().take(60).collect()),
        Err(e) => {
            info.problem = Some(format!("{e:#}"));
            return info;
        }
    }
    info.models = match provider {
        Provider::Claude => CLAUDE_MODELS.iter().map(|m| m.to_string()).collect(),
        Provider::Opencode => run(provider, &["models"], Duration::from_secs(45))
            .map(|out| out.lines().map(str::trim).filter(|l| l.contains('/') && !l.contains(' ')).map(str::to_string).collect())
            .unwrap_or_default(),
        // Codex has no model list: the user types one, or keeps its default.
        Provider::Codex => vec![],
    };
    info
}

/// Runs the provider's CLI to its end (or the timeout) and returns its output.
fn run(provider: Provider, args: &[&str], timeout: Duration) -> Result<String> {
    let argv = argv(provider);
    let mut c = tasktrail_core::proc::command(&argv[0]);
    c.args(&argv[1..]).args(args).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = c.spawn().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => anyhow::anyhow!("not installed: the `{}` command was not found ({})", provider.key(), install_hint(provider)),
        _ => anyhow::anyhow!("could not start {}: {e}", provider.key()),
    })?;
    let mut stdout = child.stdout.take().context("no output")?;
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stdout.read_to_string(&mut s);
        s
    });
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            let out = reader.join().unwrap_or_default();
            if !status.success() {
                anyhow::bail!("`{} {}` failed ({status})", provider.key(), args.join(" "));
            }
            return Ok(out);
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            anyhow::bail!("`{} {}` did not answer in {}s", provider.key(), args.join(" "), timeout.as_secs());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn install_hint(provider: Provider) -> &'static str {
    match provider {
        Provider::Claude => "install Claude Code: npm i -g @anthropic-ai/claude-code",
        Provider::Opencode => "install it from https://opencode.ai",
        Provider::Codex => "install it: npm i -g @openai/codex",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn launch(provider: Provider, resume: bool) -> AgentLaunch {
        AgentLaunch {
            provider,
            session_id: if provider == Provider::Codex && !resume { String::new() } else { "ID".into() },
            resume,
            model: Some("m".into()),
            add_dir: Some(PathBuf::from("C:/cards/TT-1")),
            prompt: Some("do it & more".into()),
        }
    }

    fn strings(a: Vec<OsString>) -> Vec<String> {
        a.into_iter().map(|s| s.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn opencode_args_take_our_session_and_the_prompt() {
        let a = strings(args(&launch(Provider::Opencode, false), "s1").unwrap());
        assert_eq!(a, ["--standalone", "--session", "ID", "--prompt", "do it & more"]);
        let a = strings(args(&launch(Provider::Opencode, true), "s1").unwrap());
        assert_eq!(a, ["--standalone", "--session", "ID"], "resuming continues the same session, no new prompt");
        assert!(new_session_id(Provider::Opencode).starts_with("ses_"));
    }

    #[test]
    fn claude_prompt_is_not_read_as_an_add_dir() {
        let a = strings(args(&launch(Provider::Claude, false), "s1").unwrap());
        assert_eq!(&a[a.len() - 4..], ["--add-dir", "C:/cards/TT-1", "--", "do it & more"]);
        let a = strings(args(&launch(Provider::Claude, true), "s1").unwrap());
        assert!(!a.contains(&"--".to_string()), "resuming sends no prompt");
    }

    #[test]
    fn codex_args_resume_by_its_own_id() {
        let a = strings(args(&launch(Provider::Codex, false), "s1").unwrap());
        assert!(!a.contains(&"resume".to_string()));
        assert_eq!(a.iter().filter(|x| *x == "-c").count(), 6, "{a:?}");
        assert_eq!(&a[a.len() - 5..], ["-m", "m", "--add-dir", "C:/cards/TT-1", "do it & more"]);
        let a = strings(args(&launch(Provider::Codex, true), "s1").unwrap());
        assert_eq!(&a[..2], ["resume", "ID"]);
        assert_ne!(a.last().map(String::as_str), Some("do it & more"));
    }

    #[test]
    fn codex_hooks_are_toml() {
        let h = codex_hooks("\"C:/x/tasktrail.exe\" hook");
        assert_eq!(h[0], r#"hooks.SessionStart=[{hooks=[{type="command",command="\"C:/x/tasktrail.exe\" hook",timeout=5}]}]"#);
        assert!(h[2].starts_with(r#"hooks.PreToolUse=[{matcher="*",hooks="#), "{}", h[2]);
    }

    #[test]
    fn npm_shims_run_their_target() {
        let dir = std::env::temp_dir().join(format!("tt-shim-{}", uuid::Uuid::new_v4().simple()));
        let bin = dir.join("node_modules").join("@x").join("cli").join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("tool.exe"), "").unwrap();
        let shim = dir.join("tool.cmd");
        std::fs::write(&shim, "@ECHO off\r\nSETLOCAL\r\nCALL :find_dp0\r\n\"%dp0%\\node_modules\\@x\\cli\\bin\\tool.exe\"   %*\r\n").unwrap();
        assert_eq!(shim_target(&shim), Some(vec![bin.join("tool.exe").into()]));
        // A plain .cmd (a test fake) has no target: cmd.exe runs it.
        std::fs::write(&shim, "@echo hi\r\n").unwrap();
        assert_eq!(shim_target(&shim), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

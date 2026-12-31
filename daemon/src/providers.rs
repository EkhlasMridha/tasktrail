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
use tracing::warn;

mod models;

use crate::hooks;
pub(crate) use tasktrail_core::agent_cli::{argv, codex_hooks};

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
    /// The first prompt; only for a new session, unless `prompt_on_resume`.
    pub prompt: Option<String>,
    /// A resumed conversation gets the prompt too (the Worker carrying on the Planner's, or
    /// an agent's next step: the Reviewer's findings, a new review round).
    pub prompt_on_resume: bool,
    /// The browser, MCP servers, effort and skills it starts with.
    pub capabilities: tasktrail_core::capabilities::Capabilities,
    /// Codex's own sandbox besides the guard (`agents.codex_sandbox`).
    pub sandbox: bool,
    /// The user's rules this agent works under (PLAN.md, 23.3): every tool call is checked.
    pub guard: Option<tasktrail_core::rules::GuardSession>,
    /// The folder the agent runs in (the card's worktree): trusted for the CLI up front, so
    /// an agent started by TaskTrail never stops at "do you trust this folder?".
    pub workdir: Option<PathBuf>,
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

/// Whether the CLI has a conversation to resume under `session_id`. Claude Code saves one
/// only once it gets a prompt: an agent that stopped before (at a trust question, say) left
/// nothing, and `--resume` then fails with "No conversation found". The other CLIs are
/// taken at their word.
pub(crate) fn can_resume(provider: Provider, session_id: &str) -> bool {
    if session_id.is_empty() {
        return false;
    }
    match provider {
        Provider::Claude => claude_transcript_exists(&claude_home(), session_id),
        Provider::Codex => codex_rollout(session_id).is_some(),
        // To be checked with `opencode session list` on the user's machine (PLAN-30.md,
        // 30.15b): taken at its word until then.
        Provider::Opencode => true,
    }
}

/// A Codex session's rollout, `rollout-…-<id>.jsonl` under `CODEX_HOME`'s (else
/// `~/.codex`'s) `sessions` folder, kept by year, month and day.
pub(crate) fn codex_rollout(session_id: &str) -> Option<PathBuf> {
    codex_rollout_in(&codex_home(), session_id)
}

/// The rollout file of a Codex session under a Codex folder.
pub(crate) fn codex_rollout_in(home: &Path, session_id: &str) -> Option<PathBuf> {
    if session_id.is_empty() {
        return None;
    }
    find_rollout(&home.join("sessions"), session_id, 4)
}

/// Codex's folder: `CODEX_HOME`, else `~/.codex`.
pub(crate) fn codex_home() -> PathBuf {
    match std::env::var_os("CODEX_HOME") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => {
            let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).unwrap_or_default();
            PathBuf::from(home).join(".codex")
        }
    }
}

fn find_rollout(dir: &Path, id: &str, depth: u32) -> Option<PathBuf> {
    let suffix = format!("{id}.jsonl");
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if depth > 0 {
                if let Some(found) = find_rollout(&path, id, depth - 1) {
                    return Some(found);
                }
            }
        } else if path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("rollout-") && n.ends_with(&suffix)) {
            return Some(path);
        }
    }
    None
}

/// Claude Code's folder: `CLAUDE_CONFIG_DIR`, else `~/.claude`.
pub(crate) fn claude_home() -> PathBuf {
    match std::env::var_os("CLAUDE_CONFIG_DIR") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => {
            let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).unwrap_or_default();
            PathBuf::from(home).join(".claude")
        }
    }
}

/// Whether the CLI can resume the conversation from the folder `cwd`: Claude Code looks for
/// it among that folder's own (its path, every other character than a letter or digit a `-`).
pub(crate) fn can_resume_in(provider: Provider, session_id: &str, cwd: &str) -> bool {
    if provider != Provider::Claude {
        return can_resume(provider, session_id);
    }
    !session_id.is_empty() && claude_home().join("projects").join(claude_folder(cwd)).join(format!("{session_id}.jsonl")).is_file()
}

/// The name of Claude Code's folder for a working folder.
fn claude_folder(cwd: &str) -> String {
    cwd.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

/// `<id>.jsonl` in any of Claude Code's project folders (one per working folder).
fn claude_transcript_exists(claude: &Path, session_id: &str) -> bool {
    let file = format!("{session_id}.jsonl");
    std::fs::read_dir(claude.join("projects"))
        .map(|dirs| dirs.flatten().any(|d| d.path().join(&file).is_file()))
        .unwrap_or(false)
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
        // The user's text, a story and a plan can add up to more than a command line holds.
        Some(p) if p.encode_utf16().count() > PROMPT_ON_LINE => AgentLaunch { prompt: Some(prompt_file(session, p)?), ..launch.clone() },
        _ => launch.clone(),
    };
    write_guard(launch, session)?;
    if let (Provider::Claude, Some(_)) = (launch.provider, &launch.workdir) {
        // Its working folder and the card folder it is given (`--add-dir`): Claude Code asks
        // "do you trust this folder?" for each one it hasn't seen. A failure here only means
        // the CLI asks the user once; it must not stop the agent.
        let dirs: Vec<&Path> = launch.workdir.iter().chain(launch.add_dir.iter()).map(PathBuf::as_path).collect();
        if let Err(e) = trust_claude_folders(&dirs) {
            tracing::warn!("could not pre-trust {dirs:?}: {e:#}");
        }
    }
    if launch.guard.is_some() {
        b.env("TASKTRAIL_GUARD", "1");
    }
    if launch.workdir.is_some() {
        // `tasktrail hook` answers this agent's permission requests.
        b.env("TASKTRAIL_ANSWERS", "1");
    }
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

/// The folder as the CLIs key it: forward slashes, no trailing slash.
pub(crate) fn trust_key(dir: &Path) -> String {
    slashes(dir).trim_end_matches('/').to_string()
}

/// Codex's `-c` setting that trusts the folder for this run (its config's `[projects]`).
fn codex_trust(dir: &Path) -> String {
    let key = trust_key(dir).replace('"', "\\\"");
    format!("projects.\"{key}\".trust_level=\"trusted\"")
}

/// Claude Code's own config file: `.claude.json` in `CLAUDE_CONFIG_DIR` when that is set,
/// else in the home folder.
pub(crate) fn claude_config_file() -> Result<PathBuf> {
    match std::env::var_os("CLAUDE_CONFIG_DIR") {
        Some(dir) if !dir.is_empty() => Ok(PathBuf::from(dir).join(".claude.json")),
        _ => {
            let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).context("no home folder")?;
            Ok(PathBuf::from(home).join(".claude.json"))
        }
    }
}

/// Marks the folders trusted in Claude Code's config (`claude_config_file`), once, so an
/// agent doesn't stop at the trust question for a new worktree or card folder. Changes
/// nothing but those folders' entries, and writes only when one wasn't trusted yet.
fn trust_claude_folders(dirs: &[&Path]) -> Result<()> {
    let path = claude_config_file()?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("making {}", parent.display()))?;
    }
    let mut root: serde_json::Value = match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text).with_context(|| format!("reading {}", path.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    if trust_in(&mut root, dirs)? {
        tasktrail_core::store::write_atomic(&path, &serde_json::to_vec_pretty(&root)?)?;
    }
    Ok(())
}

/// Sets `hasTrustDialogAccepted` on each folder's entry in Claude Code's config; true when
/// something changed.
fn trust_in(root: &mut serde_json::Value, dirs: &[&Path]) -> Result<bool> {
    let projects = root.as_object_mut().context("not an object")?.entry("projects").or_insert_with(|| json!({}));
    let projects = projects.as_object_mut().context("projects is not an object")?;
    let mut changed = false;
    for dir in dirs {
        let entry = projects.entry(trust_key(dir)).or_insert_with(|| json!({}));
        let entry = entry.as_object_mut().context("project entry is not an object")?;
        if entry.get("hasTrustDialogAccepted") != Some(&json!(true)) {
            entry.insert("hasTrustDialogAccepted".into(), json!(true));
            changed = true;
        }
    }
    Ok(changed)
}

/// Writes what `tasktrail hook` needs to check this agent's calls, or takes away what an
/// earlier session with the same id left.
fn write_guard(launch: &AgentLaunch, session: &str) -> Result<()> {
    let daemon = tasktrail_core::paths::daemon_dir();
    let path = tasktrail_core::rules::GuardSession::path(&daemon, session);
    match &launch.guard {
        Some(guard) => {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
            }
            tasktrail_core::store::write_atomic(&path, &serde_json::to_vec_pretty(guard)?)
        }
        None => match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e).with_context(|| format!("removing {}", path.display())),
            _ => Ok(()),
        },
    }
}

/// The longest prompt given on the command line, which Windows caps at 32K characters with
/// everything else on it.
const PROMPT_ON_LINE: usize = 26_000;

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
    let prompt = launch.prompt.as_ref().filter(|_| !launch.resume || launch.prompt_on_resume);
    match launch.provider {
        Provider::Claude => {
            a.push("--settings".into());
            a.push(hooks::write_settings(session, launch.guard.is_some(), launch.workdir.is_some(), launch.guard.as_ref().is_some_and(|g| g.back_on))?.into());
            if launch.workdir.is_some() {
                // TaskTrail's agents never wait for the user to approve a step: the rules' guard decides.
                a.extend(["--permission-mode".into(), "bypassPermissions".into()]);
            }
            a.push(if launch.resume { "--resume" } else { "--session-id" }.into());
            a.push(launch.session_id.clone().into());
            if let Some(m) = &launch.model {
                a.extend(["--model".into(), m.into()]);
            }
            let dir = launch.workdir.as_deref().unwrap_or(Path::new("."));
            a.extend(crate::capabilities::claude_args(&launch.capabilities, dir, session)?.into_iter().map(OsString::from));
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
            if let Some(d) = &launch.workdir {
                a.extend(["-c".into(), codex_trust(d).into()]);
                // What Codex asks comes to `tasktrail hook` (`PermissionRequest`), which answers
                // by the rules. In the sandbox the user turned on, nothing may ask to leave it.
                let policy = if launch.sandbox { "never" } else { "on-request" };
                a.extend(["-c".into(), format!("approval_policy=\"{policy}\"").into()]);
            }
            if launch.sandbox {
                a.extend(["-c".into(), "sandbox_mode=\"workspace-write\"".into()]);
            }
            for c in crate::capabilities::codex_settings(&launch.capabilities) {
                a.extend(["-c".into(), c.into()]);
            }
            if let Some(m) = &launch.model {
                a.extend(["-m".into(), m.into()]);
            }
            if let Some(d) = &launch.add_dir {
                a.extend(["--add-dir".into(), d.into()]);
            }
            if !resume || launch.prompt_on_resume {
                if let Some(p) = launch.prompt.as_ref() {
                    a.push(p.into());
                }
            }
        }
    }
    Ok(a)
}

/// opencode's config for this session, merged into the user's own: TaskTrail's plugin,
/// the model, and the card folder allowed.
fn opencode_config(launch: &AgentLaunch) -> Result<serde_json::Value> {
    let plugin = write_opencode_plugin()?;
    let mut c = json!({ "plugins": [slashes(&plugin)] });
    if let Some(m) = &launch.model {
        c["model"] = json!(m);
    }
    let mut permissions = vec![];
    if let Some(d) = &launch.add_dir {
        permissions.push(json!({ "action": "external_directory", "resource": format!("{}/**", slashes(d)), "effect": "allow" }));
    }
    // opencode refuses the rules' tools and commands itself too; the plugin checks the rest.
    if let Some(guard) = &launch.guard {
        let rules = guard.rules()?;
        permissions.extend(tasktrail_core::rules::opencode_permissions(&rules.rules, &guard.places));
    }
    permissions.extend(crate::capabilities::opencode_denied(&launch.capabilities, launch.workdir.as_deref()));
    if let Some(mcp) = crate::capabilities::opencode_mcp(&launch.capabilities, launch.workdir.as_deref()) {
        c["mcp"] = mcp;
    }
    if !permissions.is_empty() {
        c["permissions"] = json!(permissions);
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
/// Which CLIs run here, and their models. Blocking: run it off the event loop.
pub(crate) fn detect() -> Vec<ProviderInfo> {
    Provider::ALL.iter().map(|p| detect_one(*p)).collect()
}

/// Each provider's models as the provider itself lists them, never a list kept here:
/// Claude Code's own model picker (its `initialize` answer), `opencode models`, and Codex's
/// `model/list`. A list that can't be read stays empty: the user types a name then.
fn detect_one(provider: Provider) -> ProviderInfo {
    let mut info = ProviderInfo { provider, version: None, problem: None, models: vec![], labels: Default::default(), efforts: Default::default() };
    match run(provider, &["--version"], Duration::from_secs(15)) {
        Ok(out) => info.version = out.lines().map(str::trim).find(|l| !l.is_empty()).map(|l| l.chars().take(60).collect()),
        Err(e) => {
            info.problem = Some(format!("{e:#}"));
            return info;
        }
    }
    let listed = match provider {
        Provider::Claude => models::claude(),
        Provider::Opencode => run(provider, &["models"], Duration::from_secs(45)).map(|out| models::opencode(&out)),
        Provider::Codex => models::codex(),
    };
    match listed {
        Ok(list) => {
            for m in list {
                if info.models.contains(&m.name) {
                    continue;
                }
                if !m.label.is_empty() {
                    info.labels.insert(m.name.clone(), m.label);
                }
                if !m.efforts.is_empty() {
                    info.efforts.insert(m.name.clone(), m.efforts);
                }
                info.models.push(m.name);
            }
        }
        Err(e) => warn!(provider = provider.key(), "no model list: {e:#}"),
    }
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
            prompt_on_resume: false,
            capabilities: Default::default(),
            sandbox: false,
            guard: None,
            workdir: Some(PathBuf::from("C:/work/TT-1")),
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
    fn a_carried_on_conversation_gets_the_prompt() {
        let on = |provider| AgentLaunch { prompt_on_resume: true, ..launch(provider, true) };
        let a = strings(args(&on(Provider::Claude), "s1").unwrap());
        assert!(a.contains(&"--resume".to_string()) && a.ends_with(&["--".into(), "do it & more".into()]), "{a:?}");
        let a = strings(args(&on(Provider::Opencode), "s1").unwrap());
        assert_eq!(a, ["--standalone", "--session", "ID", "--prompt", "do it & more"]);
        let a = strings(args(&on(Provider::Codex), "s1").unwrap());
        assert_eq!((&a[..2], a.last().map(String::as_str)), (&["resume".to_string(), "ID".to_string()][..], Some("do it & more")));
    }

    #[test]
    fn claude_resumes_only_a_saved_conversation() {
        let claude = std::env::temp_dir().join(format!("tasktrail-claude-home-{}", std::process::id()));
        let project = claude.join("projects").join("D--work-TT-1");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("saved.jsonl"), "{}").unwrap();
        assert!(claude_transcript_exists(&claude, "saved"));
        assert!(!claude_transcript_exists(&claude, "never-prompted"), "no transcript: nothing to resume");
        assert!(!claude_transcript_exists(&claude.join("nowhere"), "saved"));
        assert!(!can_resume(Provider::Claude, ""));
        assert!(can_resume(Provider::Opencode, "id"), "opencode is taken at its word");
        let _ = std::fs::remove_dir_all(&claude);
    }

    #[test]
    fn codex_resumes_only_a_rollout_it_still_has() {
        let sessions = std::env::temp_dir().join(format!("tasktrail-codex-home-{}", std::process::id())).join("sessions");
        let day = sessions.join("2026").join("12").join("18");
        std::fs::create_dir_all(&day).unwrap();
        std::fs::write(day.join("rollout-2026-12-18T10-02-03-0199abcd-1234.jsonl"), "{}").unwrap();
        assert!(find_rollout(&sessions, "0199abcd-1234", 4).is_some());
        assert!(find_rollout(&sessions, "gone-5678", 4).is_none(), "its rollout is gone: a new conversation instead of a failing resume");
        assert!(!can_resume(Provider::Codex, ""));
        let _ = std::fs::remove_dir_all(sessions.parent().unwrap());
    }

    #[test]
    fn codex_args_resume_by_its_own_id() {
        let a = strings(args(&launch(Provider::Codex, false), "s1").unwrap());
        assert!(!a.contains(&"resume".to_string()));
        assert_eq!(a.iter().filter(|x| *x == "-c").count(), 8, "{a:?}");
        assert!(a.contains(&"approval_policy=\"on-request\"".to_string()), "what it asks goes to the hook");
        let boxed = AgentLaunch { sandbox: true, ..launch(Provider::Codex, false) };
        assert!(strings(args(&boxed, "s1").unwrap()).contains(&"approval_policy=\"never\"".to_string()), "nothing leaves the sandbox");
        assert!(a.contains(&r#"projects."C:/work/TT-1".trust_level="trusted""#.to_string()), "{a:?}");
        assert_eq!(&a[a.len() - 5..], ["-m", "m", "--add-dir", "C:/cards/TT-1", "do it & more"]);
        let a = strings(args(&launch(Provider::Codex, true), "s1").unwrap());
        assert_eq!(&a[..2], ["resume", "ID"]);
        assert_ne!(a.last().map(String::as_str), Some("do it & more"));
    }

    #[test]
    fn claude_trust_covers_the_worktree_and_the_card_folder() {
        let mut root = json!({ "projects": { "C:/work/TT-1": { "hasTrustDialogAccepted": true, "keep": 1 } }, "other": 2 });
        let dirs = [Path::new("C:/work/TT-1"), Path::new(r"C:\cards\TT-1\")];
        assert!(trust_in(&mut root, &dirs).unwrap(), "the card folder was new");
        assert_eq!(root["projects"]["C:/cards/TT-1"]["hasTrustDialogAccepted"], json!(true));
        assert_eq!((root["projects"]["C:/work/TT-1"]["keep"].clone(), root["other"].clone()), (json!(1), json!(2)), "nothing else changes");
        assert!(!trust_in(&mut root, &dirs).unwrap(), "trusted already: nothing to write");
    }
}

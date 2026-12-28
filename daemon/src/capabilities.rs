//! An agent's capabilities as its CLI takes them: Claude Code's flags, Codex's `-c`
//! settings and opencode's config. Claude's flags are used only when `claude --help` lists
//! them; what can't be followed goes on the card's timeline.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::{json, Map, Value};
use tasktrail_core::capabilities::{TestBrowser, Capabilities, Toggle, PLAYWRIGHT};
use tasktrail_core::model::{AgentRole, CardMeta, Provider};
use tasktrail_core::settings::{GlobalSettings, ProjectSettings};

use crate::providers::{claude_config_file, codex_home, trust_key};
use crate::slim::Slim;

/// What the agent starts with. A conversation it goes on with keeps what it began with,
/// but for the effort, which is always the one chosen now: the card's, else the project's,
/// else all projects', else the CLI's own.
pub(crate) fn for_start(card: &CardMeta, role: AgentRole, provider: Provider, resumes: Option<&str>, global: &GlobalSettings, project: &ProjectSettings) -> Capabilities {
    let settings = project.capabilities.of(role).over(&global.capabilities.of(role));
    let effort = card.effort(role, provider).map(str::to_string).or_else(|| settings.effort.clone());
    let mut caps = match resumes {
        Some(id) => of_conversation(card, id),
        None => {
            // Only a Reviewer's is chosen, and only Claude Code has Chrome.
            let test_browser = match settings.test_browser {
                _ if role != AgentRole::Reviewer => TestBrowser::Default,
                TestBrowser::Chrome if provider != Provider::Claude => TestBrowser::Default,
                chosen => chosen,
            };
            let caps = Capabilities { test_browser, ..settings };
            Capabilities { playwright: role == AgentRole::Reviewer && caps.takes_playwright(crate::browser::has_app(project)), ..caps }
        }
    };
    caps.effort = effort;
    caps
}

/// The Playwright MCP server a Reviewer gets. A fixed version: the first start downloads it,
/// the later ones don't, and a new release doesn't change what agents run.
const PLAYWRIGHT_PACKAGE: &str = "@playwright/mcp@0.0.88";

/// How a CLI starts it: a profile of its own that is gone afterwards, and its screenshots in
/// the temp folder, not in the worktree. With a window when the user chose it, to sign in in.
fn playwright_command(caps: &Capabilities) -> Vec<String> {
    let files = std::env::temp_dir().join("tasktrail-browser").display().to_string().replace('\\', "/");
    let npx = if cfg!(windows) { &["cmd", "/c", "npx"][..] } else { &["npx"][..] };
    npx.iter().copied().chain(["-y", PLAYWRIGHT_PACKAGE, "--isolated", "--output-dir", &files]).chain((!has_window(caps)).then_some("--headless")).map(str::to_string).collect()
}

fn has_window(caps: &Capabilities) -> bool {
    caps.test_browser == TestBrowser::Playwright
}

/// Why its Playwright can't start here.
pub(crate) fn playwright_missing(caps: &Capabilities) -> Option<String> {
    let names = if cfg!(windows) { &["npx.cmd", "npx.exe"][..] } else { &["npx"][..] };
    let found = || std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).any(|d| names.iter().any(|n| d.join(n).is_file()));
    (caps.playwright && !found()).then(|| "Playwright needs Node.js, and npx isn't on the PATH".to_string())
}

/// What the Reviewer is told about the browsers it has.
pub(crate) fn browser_line(caps: &Capabilities, provider: Provider) -> &'static str {
    match (caps.playwright, provider) {
        (false, _) if caps.test_browser == TestBrowser::Chrome && caps.browser != Toggle::Off => {
            "\nIn the browser, test with Claude in Chrome: the user chose it. If its tools aren't there or it isn't connected, record your testing as blocked and say so."
        }
        (false, _) => "",
        (true, _) if has_window(caps) => {
            "\nIn the browser, test with the Playwright tools: the user chose them. It opens a window of its own, with none of the user's logins. If the app needs a login, open its \
             login page, ask the user to sign in in that window and wait for them; never type a password yourself. Give its screenshots no file name: they are saved in the temp folder."
        }
        (true, Provider::Claude) => {
            "\nIn the browser, test with Claude in Chrome. If its tools aren't there or it isn't connected, use the Playwright tools instead of reporting the browser as missing: \
             that browser has none of the user's logins. Give its screenshots no file name: they are saved in the temp folder. Say in your review which browser you used."
        }
        (true, _) => {
            "\nIn the browser, test with the Playwright tools: that browser has none of the user's logins. Give its screenshots no file name: they are saved in the temp folder."
        }
    }
}

/// What a conversation was last started with.
pub(crate) fn of_conversation(card: &CardMeta, session_id: &str) -> Capabilities {
    card.sessions.iter().rev().find(|s| !session_id.is_empty() && s.session_id == session_id).and_then(|s| s.capabilities.clone()).unwrap_or_default()
}

/// Its MCP servers, copied from Claude Code's own config. They can hold credentials: only
/// in the session's daemon folder, and only while it runs.
fn mcp_file(session: &str) -> PathBuf {
    tasktrail_core::paths::daemon_dir().join("sessions").join(session).join("mcp.json")
}

pub(crate) fn session_ended(session: &str) {
    let _ = std::fs::remove_file(mcp_file(session));
}

/// Files left by a daemon that was killed.
pub(crate) fn sweep() {
    for dir in std::fs::read_dir(tasktrail_core::paths::daemon_dir().join("sessions")).into_iter().flatten().flatten() {
        let _ = std::fs::remove_file(dir.path().join("mcp.json"));
    }
}

/// Claude Code's MCP servers for a folder: the user's, the repo's `.mcp.json`, then the
/// folder's own, the later ones over the earlier.
fn claude_servers(config: &Value, dir: &Path) -> Map<String, Value> {
    let repo = std::fs::read_to_string(dir.join(".mcp.json")).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).unwrap_or_default();
    let own = &config["projects"][trust_key(dir)];
    [config, &repo, own].into_iter().filter_map(|v| v["mcpServers"].as_object()).flatten().map(|(k, v)| (k.clone(), v.clone())).collect()
}

/// Claude Code's arguments, and what couldn't be followed.
fn claude(caps: &Capabilities, slim: &Slim, config: &Value, dir: &Path, file: Option<&Path>) -> Result<(Vec<String>, Vec<String>)> {
    let (mut args, mut notes) = (vec![], vec![]);
    let flag = |on: bool, flag: &str, notes: &mut Vec<String>| {
        if on && !slim.has(flag) {
            notes.push(format!("this Claude Code has no {flag}"));
        }
        on && slim.has(flag)
    };
    // The one chosen for testing is there, the other isn't.
    let chrome = match caps.test_browser {
        TestBrowser::Playwright => Toggle::Off,
        TestBrowser::Chrome if caps.browser == Toggle::Default => Toggle::On,
        _ => caps.browser,
    };
    match chrome {
        Toggle::On if flag(true, "--chrome", &mut notes) => args.push("--chrome".into()),
        Toggle::Off if flag(true, "--no-chrome", &mut notes) => args.push("--no-chrome".into()),
        _ => {}
    }
    if let Some(e) = caps.effort().filter(|_| flag(true, "--effort", &mut notes)) {
        args.extend(["--effort".into(), e.to_string()]);
    }
    if flag(caps.skills == Toggle::Off, "--disable-slash-commands", &mut notes) {
        args.push("--disable-slash-commands".into());
    }
    let mut servers = claude_servers(config, dir);
    // One the user set up themselves goes first.
    let gives = caps.playwright && !servers.contains_key(PLAYWRIGHT);
    if gives {
        let command = playwright_command(caps);
        servers.insert(PLAYWRIGHT.into(), json!({ "command": command[0], "args": command[1..] }));
    }
    let mut add = |chosen: Map<String, Value>| -> Result<()> {
        if let Some(file) = file.filter(|_| !chosen.is_empty()) {
            if let Some(parent) = file.parent() {
                std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
            }
            tasktrail_core::store::write_atomic(file, &serde_json::to_vec(&json!({ "mcpServers": chosen }))?)?;
            args.extend(["--mcp-config".into(), file.display().to_string()]);
        }
        Ok(())
    };
    if let Some(names) = caps.servers() {
        if flag(true, "--strict-mcp-config", &mut notes) && flag(true, "--mcp-config", &mut notes) {
            let missing: Vec<&str> = names.iter().copied().filter(|n| !servers.contains_key(*n)).collect();
            if !missing.is_empty() {
                notes.push(format!("no MCP server called {} in Claude Code's config", missing.join(", ")));
            }
            let chosen: Map<String, Value> = servers.into_iter().filter(|(k, _)| names.contains(&k.as_str()) || (has_window(caps) && k == PLAYWRIGHT)).collect();
            add(chosen)?;
            args.push("--strict-mcp-config".into());
        }
    } else if gives && flag(true, "--mcp-config", &mut notes) {
        add(servers.into_iter().filter(|(k, _)| k == PLAYWRIGHT).collect())?;
    }
    Ok((args, notes))
}

/// The arguments for a Claude session in `dir`.
pub(crate) fn claude_args(caps: &Capabilities, dir: &Path, session: &str) -> Result<Vec<String>> {
    claude_look(caps, dir, Some(&mcp_file(session))).map(|(args, _)| args)
}

fn claude_look(caps: &Capabilities, dir: &Path, file: Option<&Path>) -> Result<(Vec<String>, Vec<String>)> {
    if caps.is_default() {
        return Ok(Default::default());
    }
    // Read now, not once per daemon: the user may have added a server since.
    let config = match caps.servers() {
        names if caps.playwright || names.as_ref().is_some_and(|n| !n.is_empty()) => claude_config_file().ok().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default(),
        _ => Value::Null,
    };
    claude(caps, crate::slim::slim(), &config, dir, file)
}

/// What a Claude session in `dir` starts without, although it was chosen.
pub(crate) fn claude_notes(caps: &Capabilities, dir: &Path) -> Vec<String> {
    // The same as `claude_args`, without the file.
    claude_look(caps, dir, None).map(|(_, notes)| notes).unwrap_or_default()
}

/// The servers a CLI is set up with that aren't chosen.
fn left_out(caps: &Capabilities, known: Vec<String>) -> Vec<String> {
    let Some(names) = caps.servers() else { return vec![] };
    known.into_iter().filter(|k| !names.contains(&k.as_str())).collect()
}

/// Codex's `-c` settings.
pub(crate) fn codex_settings(caps: &Capabilities) -> Vec<String> {
    let mut out: Vec<String> = caps.effort().map(|e| format!("model_reasoning_effort=\"{e}\"")).into_iter().collect();
    if caps.servers().is_some() || caps.playwright {
        let text = std::fs::read_to_string(codex_home().join("config.toml")).unwrap_or_default();
        let known = codex_servers(&text);
        if caps.playwright && !known.iter().any(|n| n == PLAYWRIGHT) {
            out.extend(codex_playwright(caps));
        }
        out.extend(left_out(caps, known).into_iter().map(|n| format!("mcp_servers.{n}.enabled=false")));
    }
    out
}

/// Longer than Codex's own limit: the first start downloads the package.
fn codex_playwright(caps: &Capabilities) -> [String; 3] {
    let command = playwright_command(caps);
    [
        format!("mcp_servers.{PLAYWRIGHT}.command={}", json!(command[0])),
        format!("mcp_servers.{PLAYWRIGHT}.args={}", json!(command[1..])),
        format!("mcp_servers.{PLAYWRIGHT}.startup_timeout_sec=120"),
    ]
}

/// Names that need quotes in a `-c` key are left alone: Codex would read them wrong.
fn codex_servers(config: &str) -> Vec<String> {
    let plain = |k: &String| k.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'));
    let table = config.parse::<toml::Table>().unwrap_or_default();
    table.get("mcp_servers").and_then(|v| v.as_table()).map(|t| t.keys().filter(|k| plain(k)).cloned().collect()).unwrap_or_default()
}

/// The servers in opencode's own config, and the folder's.
fn opencode_known(dir: Option<&Path>) -> Vec<String> {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from).unwrap_or_default();
    let user = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".config")).join("opencode");
    [Some(user.as_path()), dir].into_iter().flatten().flat_map(|d| [d.join("opencode.json"), d.join("opencode.jsonc")]).filter_map(|f| std::fs::read_to_string(f).ok()).flat_map(|t| opencode_servers(&t)).collect()
}

/// opencode's `mcp` setting with Playwright, for a session that gets it.
pub(crate) fn opencode_mcp(caps: &Capabilities, dir: Option<&Path>) -> Option<Value> {
    let gives = caps.playwright && !opencode_known(dir).iter().any(|n| n == PLAYWRIGHT);
    gives.then(|| json!({ "servers": { PLAYWRIGHT: { "type": "local", "command": playwright_command(caps) } } }))
}

/// opencode's permissions that hide the tools of the servers left out, and its skills.
pub(crate) fn opencode_denied(caps: &Capabilities, dir: Option<&Path>) -> Vec<Value> {
    let deny = |action: String| json!({ "action": action, "resource": "*", "effect": "deny" });
    let mut out: Vec<Value> = vec![];
    if caps.skills == Toggle::Off {
        out.push(deny("skill".into()));
    }
    if caps.servers().is_some() {
        let known = opencode_known(dir);
        out.extend(left_out(caps, known).into_iter().map(|n| {
            let name: String = n.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') { c } else { '_' }).collect();
            deny(format!("{name}_*"))
        }));
    }
    out
}

/// The servers in an opencode config: `mcp.servers.<name>`, or the older `mcp.<name>`.
fn opencode_servers(text: &str) -> Vec<String> {
    let config: Value = serde_json::from_str(&plain_json(text)).unwrap_or_default();
    let of = |v: &Value| v.as_object().map(|o| o.iter().filter(|(_, v)| v.is_object()).map(|(k, _)| k.clone()).collect::<Vec<_>>()).unwrap_or_default();
    let mut names = of(&config["mcp"]["servers"]);
    names.extend(of(&config["mcp"]).into_iter().filter(|n| n != "servers"));
    names
}

/// JSON without the comments and trailing commas opencode allows.
fn plain_json(text: &str) -> String {
    let c: Vec<char> = text.chars().collect();
    let (mut out, mut i, mut quoted) = (String::new(), 0, false);
    while i < c.len() {
        match c[i] {
            '\\' if quoted => {
                out.push(c[i]);
                i += 1;
                out.extend(c.get(i));
            }
            '"' => {
                quoted = !quoted;
                out.push('"');
            }
            '/' if !quoted && c.get(i + 1) == Some(&'/') => {
                while i + 1 < c.len() && c[i + 1] != '\n' {
                    i += 1;
                }
            }
            '/' if !quoted && c.get(i + 1) == Some(&'*') => {
                i += 2;
                while i < c.len() && !(c[i] == '*' && c.get(i + 1) == Some(&'/')) {
                    i += 1;
                }
                i += 1;
            }
            '}' | ']' if !quoted => {
                let kept = out.trim_end();
                if let Some(cut) = kept.strip_suffix(',') {
                    out.truncate(cut.len());
                }
                out.push(c[i]);
            }
            other => out.push(other),
        }
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tasktrail_core::model::CardEffort;

    const HELP: &str = "--chrome\n--no-chrome\n--effort <level>\n--strict-mcp-config\n--mcp-config <configs...>\n--disable-slash-commands";

    #[test]
    fn claude_gets_only_what_was_chosen() {
        let dir = std::env::temp_dir().join(format!("tt-caps-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".mcp.json"), r#"{"mcpServers":{"db":{"command":"repo"},"docs":{"command":"docs"}}}"#).unwrap();
        let config = json!({"mcpServers": {"db": {"command": "user"}, "mail": {"command": "mail", "env": {"KEY": "secret"}}}});
        let (file, slim) = (dir.join("s1").join("mcp.json"), Slim::new(HELP, None));
        let run = |c: &Capabilities| claude(c, &slim, &config, &dir, Some(&file)).unwrap();
        assert_eq!(run(&Capabilities::default()), (vec![], vec![]));

        let caps = Capabilities { browser: Toggle::Off, mcp: vec!["db".into(), "gone".into()], effort: Some("high".into()), skills: Toggle::Off, ..Default::default() };
        let (args, notes) = run(&caps);
        assert_eq!(args[..4], ["--no-chrome", "--effort", "high", "--disable-slash-commands"]);
        assert_eq!(args[4..], ["--mcp-config".to_string(), file.display().to_string(), "--strict-mcp-config".to_string()]);
        assert!(notes[0].contains("gone"), "{notes:?}");
        let written: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(written, json!({"mcpServers": {"db": {"command": "repo"}}}), "the repo's own over the user's, and no other");

        let none = Capabilities { browser: Toggle::On, mcp: vec!["none".into()], ..Default::default() };
        assert_eq!(run(&none).0, ["--chrome", "--strict-mcp-config"]);
        // With Playwright, next to the servers of its own config or to the chosen ones.
        let servers = || serde_json::from_str::<Value>(&std::fs::read_to_string(&file).unwrap()).unwrap()["mcpServers"].as_object().unwrap().keys().cloned().collect::<Vec<_>>();
        let play = Capabilities { playwright: true, ..Default::default() };
        assert_eq!(run(&play), (vec!["--mcp-config".to_string(), file.display().to_string()], vec![]));
        assert_eq!(servers(), ["playwright"]);
        let (args, notes) = run(&Capabilities { mcp: vec!["db".into(), "playwright".into()], ..play.clone() });
        assert!(args.contains(&"--strict-mcp-config".to_string()) && notes.is_empty(), "{args:?} {notes:?}");
        assert_eq!(servers(), ["db", "playwright"]);
        let own = json!({"mcpServers": {"playwright": {"command": "mine"}}});
        assert_eq!(claude(&play, &slim, &own, &dir, Some(&file)).unwrap().0, Vec::<String>::new(), "the user's own is there already");
        // An older Claude Code: nothing it doesn't know, and it is said.
        let (args, notes) = claude(&caps, &Slim::new("--model", None), &config, &dir, Some(&file)).unwrap();
        assert!(args.is_empty() && notes.len() == 4, "{args:?} {notes:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn codex_and_opencode_leave_out_the_other_servers() {
        assert_eq!(codex_servers("[mcp_servers.pencil]\ncommand='x'\n[mcp_servers.\"a b\"]\ncommand='y'\n"), ["pencil"]);
        let caps = Capabilities { mcp: vec!["keep".into()], effort: Some("low".into()), ..Default::default() };
        assert_eq!(left_out(&caps, vec!["keep".into(), "other".into()]), ["other"]);
        assert_eq!(codex_settings(&Capabilities { mcp: vec![], ..caps }), ["model_reasoning_effort=\"low\""]);
        let text = "{ // servers\n \"mcp\": { \"servers\": { \"a//b\": {\"type\": \"local\",}, }, \"old\": {\"type\": \"local\"} }, /* , */ }";
        assert_eq!(opencode_servers(text), ["a//b", "old"]);
        assert_eq!(opencode_denied(&Capabilities { skills: Toggle::Off, ..Default::default() }, None), [json!({"action": "skill", "resource": "*", "effect": "deny"})]);
    }

    #[test]
    fn playwright_is_the_reviewers_when_there_is_an_app() {
        let (global, mut project, card) = (GlobalSettings::default(), ProjectSettings::default(), CardMeta::default());
        let gets = |role, project: &ProjectSettings| for_start(&card, role, Provider::Claude, None, &global, project).playwright;
        assert!(!gets(AgentRole::Reviewer, &project));
        project.dev.command = Some("yarn dev".into());
        assert!(gets(AgentRole::Reviewer, &project) && !gets(AgentRole::Worker, &project) && !gets(AgentRole::Planner, &project));

        let command = playwright_command(&Capabilities::default()).join(" ");
        assert!(command.contains("--headless"), "{command}");
        assert!(command.contains("--isolated") && command.contains("--output-dir") && !command.contains('\\'), "{command}");
        for setting in codex_playwright(&Capabilities::default()) {
            let (_, value) = setting.split_once('=').unwrap();
            assert!(format!("x = {value}").parse::<toml::Table>().is_ok(), "{setting}");
        }
        let play = Capabilities { playwright: true, ..Default::default() };
        assert!(browser_line(&play, Provider::Claude).contains("Claude in Chrome") && !browser_line(&play, Provider::Codex).contains("Chrome"));
        assert_eq!(browser_line(&Capabilities::default(), Provider::Claude), "");
    }

    #[test]
    fn the_reviewer_tests_in_the_browser_the_user_chose() {
        let (mut global, mut project, card) = (GlobalSettings::default(), ProjectSettings::default(), CardMeta::default());
        project.dev.command = Some("yarn dev".into());
        global.capabilities.reviewer.test_browser = TestBrowser::Playwright;
        let of = |provider, global: &GlobalSettings, project: &ProjectSettings| for_start(&card, AgentRole::Reviewer, provider, None, global, project);
        let dir = std::env::temp_dir().join("tt-no-such-folder");
        let slim = Slim::new(HELP, None);
        let args = |caps: &Capabilities| claude(caps, &slim, &Value::Null, &dir, None).unwrap().0.join(" ");

        let play = of(Provider::Claude, &global, &project);
        assert!(play.playwright && !playwright_command(&play).contains(&"--headless".to_string()), "a window to sign in in");
        assert!(args(&play).contains("--no-chrome") && browser_line(&play, Provider::Claude).contains("ask the user to sign in"));
        // The project's choice goes over it.
        project.capabilities.reviewer.test_browser = TestBrowser::Chrome;
        let chrome = of(Provider::Claude, &global, &project);
        assert!(!chrome.playwright && args(&chrome) == "--chrome" && browser_line(&chrome, Provider::Claude).contains("Claude in Chrome: the user chose it"));
        // Codex has no Chrome: Playwright, as before.
        let codex = of(Provider::Codex, &global, &project);
        assert!(codex.playwright && codex.test_browser == TestBrowser::Default);
    }

    #[test]
    fn a_conversation_keeps_what_it_began_with() {
        let mut global = GlobalSettings::default();
        global.capabilities.worker.browser = Toggle::Off;
        let project = ProjectSettings::default();
        let run = |n: u32, id: &str, caps: Value| json!({"n": n, "role": "worker", "session_id": id, "started_at": n, "capabilities": caps});
        let card = CardMeta { sessions: serde_json::from_value(json!([run(1, "a", json!({"browser": "on"})), run(2, "b", Value::Null)])).unwrap(), ..Default::default() };
        let of = |resumes| for_start(&card, AgentRole::Worker, Provider::Claude, resumes, &global, &project).browser;
        assert_eq!((of(None), of(Some("a")), of(Some("b"))), (Toggle::Off, Toggle::On, Toggle::Default));
    }

    #[test]
    fn the_effort_is_the_cards_then_the_settings_then_the_clis_own() {
        let mut global = GlobalSettings::default();
        global.capabilities.worker.effort = Some("low".into());
        let project = ProjectSettings::default();
        let run = json!([{"n": 1, "role": "worker", "session_id": "a", "started_at": 1, "capabilities": {"browser": "on", "effort": "medium"}}]);
        let mut card = CardMeta { sessions: serde_json::from_value(run).unwrap(), ..Default::default() };
        let of = |card: &CardMeta, provider, resumes| for_start(card, AgentRole::Worker, provider, resumes, &global, &project).effort.unwrap_or_default();
        let claude = |card: &CardMeta| [of(card, Provider::Claude, None), of(card, Provider::Claude, Some("a"))];
        assert_eq!(claude(&card), ["low", "low"], "the settings' now, not what the conversation began with");
        let own = |level: &str| CardEffort { provider: Provider::Claude, level: level.into() };
        card.efforts.insert(AgentRole::Worker, own("max"));
        assert_eq!(claude(&card), ["max", "max"]);
        assert_eq!(of(&card, Provider::Codex, None), "low", "Codex has its own levels");
        assert_eq!(for_start(&card, AgentRole::Worker, Provider::Claude, Some("a"), &global, &project).browser, Toggle::On, "the rest stays");
        // Taken back: the settings' again. Chosen nowhere: the CLI's own.
        card.efforts.clear();
        assert_eq!(claude(&card), ["low", "low"]);
        let none = GlobalSettings::default();
        assert_eq!(for_start(&card, AgentRole::Worker, Provider::Claude, Some("a"), &none, &project).effort, None);
        // The project's goes over all projects'.
        let mut own = ProjectSettings::default();
        own.capabilities.worker.effort = Some("high".into());
        assert_eq!(for_start(&card, AgentRole::Worker, Provider::Claude, None, &global, &own).effort.as_deref(), Some("high"));
    }
}

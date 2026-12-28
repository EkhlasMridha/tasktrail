//! The settings screen's logic: which fields there are, how they show and how typed text
//! turns back into settings. Fields are edited on the settings as JSON, then checked by
//! turning them back into the typed settings, so one editor serves every field.

use serde_json::Value;
use tasktrail_core::groups::{remote_name, GroupRepo, Groups};
use tasktrail_core::settings::{Adapter, DepsLayout, ReviewGate, SetupProvider, ShareMethod};
use tasktrail_proto::{GlobalSettings, ProjectMeta, Provider};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Text,
    /// Text that may be empty (saved as nothing).
    OptText,
    /// Comma-separated.
    List,
    /// `key = value; key = value`.
    Map,
    Bool,
    Choice(&'static [&'static str]),
    Number,
    /// A model, picked from the ones the provider lists (Enter opens the list). `optional`:
    /// it may be empty, for the provider's own default.
    Model { provider: Provider, optional: bool },
    /// An agent's effort, picked from the levels its model offers; empty: the default.
    Effort,
}

const fn claude_model() -> Kind {
    Kind::Model { provider: Provider::Claude, optional: false }
}

const fn opencode_model() -> Kind {
    Kind::Model { provider: Provider::Opencode, optional: true }
}

const fn codex_model() -> Kind {
    Kind::Model { provider: Provider::Codex, optional: true }
}

#[derive(Debug, Clone, Copy)]
pub struct FieldDef {
    pub label: &'static str,
    /// JSON pointer into the settings.
    pub path: &'static str,
    pub kind: Kind,
    pub help: &'static str,
    /// Rarely needed: shown only after `a` ("show all settings").
    pub advanced: bool,
}

const fn f(label: &'static str, path: &'static str, kind: Kind, help: &'static str) -> FieldDef {
    FieldDef { label, path, kind, help, advanced: false }
}

/// A field most people never change.
const fn adv(label: &'static str, path: &'static str, kind: Kind, help: &'static str) -> FieldDef {
    FieldDef { label, path, kind, help, advanced: true }
}

const TOGGLES: [&str; 3] = tasktrail_core::capabilities::Toggle::KEYS;
const TEST_BROWSERS: [&str; 3] = tasktrail_core::capabilities::TestBrowser::KEYS;

pub const PROJECT_FIELDS: &[FieldDef] = &[
    adv("Branch pattern", "/branch_pattern", Kind::Text, "{prefix} ends in /, {env} picks the env file, {feature} is the name"),
    f("Default source branch", "/default_source", Kind::OptText, "the branch new tasks start from. W uses it to approve a plan and start the work; empty: it uses last time's choice or asks"),
    f("Environments", "/env/names", Kind::List, "more environments to pick for a task, besides the ones found from env files (.env.local.stylent → stylent), e.g. staging, qa. One without an env file uses the fallback file"),
    adv("Env file per environment", "/env/file", Kind::Text, "{env} is replaced"),
    adv("Env file fallback", "/env/fallback", Kind::Text, "used for branches without an environment"),
    adv("Env files copied", "/env/copy", Kind::List, "copied from the primary checkout; * matches any text"),
    adv("Setup provider", "/setup/provider", Kind::Choice(&SetupProvider::ALL), "how a task's workspace gets its env files, ports and installs"),
    adv("Setup script", "/setup/script", Kind::OptText, "for the script provider: {branch} {worktree} {primary} {env}"),
    adv("Ports per task branch", "/ports/enabled", Kind::Bool, "every task gets its own ports, so dev servers don't clash"),
    adv("Local hosts", "/local_hosts", Kind::List, "hosts in env values that point at this machine"),
    f("Subdomain", "/domain/subdomain", Kind::OptText, "invoice → invoice.<environment's domain>; a pasted address works too. Empty: read from the env files"),
    adv("Local domain pattern", "/domain/pattern", Kind::OptText, "a domain per environment, for example app-{env}.test"),
    adv("Domain overrides", "/domain/overrides", Kind::Map, "environments whose domain doesn't follow the pattern: env = domain"),
    adv("Hosts-file check", "/domain/hosts_check", Kind::Bool, "check the hosts file has the domain"),
    adv("Plans waiting before a warning", "/planning_limit", Kind::Number, "Planning warns in its title when more plans than this wait for your approval (0: never)"),
    adv("Approve plans automatically", "/auto_approve_plan", Kind::Bool, "skip the look at the plan: when the Planner is done, the branch is made from the default source and the Worker starts by itself"),
    f("Dev command", "/dev/command", Kind::OptText, "{port} {env} {envfile} are replaced"),
    adv("Dev command when a file exists", "/dev/when_file", Kind::Map, "file = command, used instead of the dev command"),
    adv("Test hosts", "/dev/test_hosts", Kind::List, "sites the Reviewer's browser may open besides the task's own app, such as a login page: login.example.com, localhost:8080, *.example.com; *: any"),
    f("Install command", "/install", Kind::OptText, "run once in a new worktree"),
    f("Deleting a card: folder ticked", "/delete/worktree", Kind::Bool, "When a card is deleted: start with these ticked. The worktree folder box (a folder with uncommitted changes still starts unticked)"),
    f("Deleting a card: branch ticked", "/delete/branch", Kind::Bool, "the branch box (a branch with work only here still starts unticked)"),
    f("Deleting a card: session history ticked", "/delete/sessions", Kind::Bool, "the session history box: TaskTrail's logs of the card's agent runs and the agent CLIs' own files for them"),
    f("Share dependencies", "/deps/shared", Kind::Bool, "worktrees get node_modules from one stored copy per lockfile in the dependencies store: a link to it (layout link), so a worktree holds no node_modules of its own, and deleting a worktree removes only the link. The store must be on the worktrees' drive"),
    f("Dependencies store", "/deps/store", Kind::OptText, "this project's store folder ({primary}, {repo}); empty: the folder for its drive, else the shared dependencies folder for all projects. Must be on the drive of its worktrees"),
    adv("Dependencies layout", "/deps/layout", Kind::Choice(&DepsLayout::ALL), "link: node_modules is a link to the stored copy; files: a real folder whose files are hard links or clones of it. Projects with workspaces always get files"),
    adv("Sharing method", "/deps/method", Kind::Choice(&ShareMethod::ALL), "for the files layout and for storing copies: auto clones where the disk can, else hard links, else copies"),
    adv("Dependency key files", "/deps/key_files", Kind::List, "files whose content changes what ends up in node_modules, e.g. prisma/schema.prisma"),
    adv("Copied per worktree", "/deps/copy_paths", Kind::List, "folders in node_modules copied instead of shared (generated clients)"),
    adv("After sharing a copy", "/deps/after_link", Kind::Text, "lifecycle (the prepare and postinstall scripts), none, or a command"),
    adv("Node project folders", "/deps/paths", Kind::List, "folders with a package.json and lockfile; empty: found by themselves"),
    adv("Keep unused copies (days)", "/deps/keep_days", Kind::Number, "unused stored copies are deleted after this many days"),
    adv("Unused copies always kept", "/deps/keep_unused", Kind::Number, "the most recently used unused copies are always kept"),
    adv("Files removed before a merge", "/merge/remove_files", Kind::List, "deleted from the task worktree first"),
    adv("Link node_modules into merges", "/merge/link_node_modules", Kind::Bool, "temporary merge worktrees use the primary checkout's"),
    adv("Git hooks during merges", "/merge/run_hooks", Kind::Bool, ""),
    adv("Commit tag", "/commit/tag", Kind::Text, "put in front of commit messages; {id} is the task id"),
    f("Commit & log action", "/commit/log_action", Kind::OptText, "what saves the Worker's changes as a commit: a command or a Claude skill (/name). Runs by itself when the Worker is done; L runs it by hand"),
    adv("Commit & log after the Worker", "/commit/auto", Kind::Bool, "when the Worker is done and the checks pass, run the action on its changes; the Worker then doesn't commit itself"),
    adv("Commit & log model", "/commit/model", claude_model(), "the Claude model a skill action runs on, in its own session; Enter picks one of the models Claude Code offers"),
    f("Check command", "/checks/command", Kind::OptText, "what must pass before review, e.g. npm run lint && npx tsc --noEmit. Runs when the Worker says it is done"),
    adv("Check retries", "/checks/retries", Kind::Number, "a failure goes back to the Worker this many times in a row (0: never)"),
    adv("Check inputs", "/checks/inputs", Kind::List, "files git ignores that the checks depend on, e.g. your env file: a pass counts only while they are the same"),
    adv("Reuse passed checks", "/checks/reuse", Kind::Bool, "don't run the checks again on exactly the code they passed on. Turn it off if they depend on outside services; V always runs them"),
    f("Agents at once in one worktree", "/worktree_agents", Kind::Number, "when several cards work in one worktree (a shared card's worktree, or your main checkout): how many of their Workers, Reviewers and own agents work there together; the rest wait their turn. 1: one by one; 0: all at once"),
    f("Review rounds", "/review_rounds", Kind::Number, "how many times the Reviewer may send a task back for fixes before it waits for you (0: never)"),
    adv("Review gate", "/review_gate", Kind::Choice(&ReviewGate::ALL), "enforce: a card is approved only when its tests passed on exactly this code, everything is committed and nothing blocking is open. warn: it moves on anyway and the timeline says what was missing"),
    adv("Planner: browser", "/capabilities/planner/browser", Kind::Choice(&TOGGLES), "default: as All projects says. off: no browser tools (Claude in Chrome, Playwright and the like). Counts for new sessions"),
    adv("Planner: MCP servers", "/capabilities/planner/mcp", Kind::List, "only these servers, by name; none; all; empty: as All projects says. Counts for new sessions"),
    adv("Planner: effort", "/capabilities/planner/effort", Kind::Effort, "how hard the model thinks, on Claude and Codex. Enter picks one of the levels the agent's model offers; default: as All projects says"),
    adv("Planner: skills", "/capabilities/planner/skills", Kind::Choice(&TOGGLES), "default: as All projects says. off: starts without skills and slash commands (Claude and opencode)"),
    adv("Worker: browser", "/capabilities/worker/browser", Kind::Choice(&TOGGLES), "default: as All projects says. off: no browser tools (Claude in Chrome, Playwright and the like). Counts for new sessions"),
    adv("Worker: MCP servers", "/capabilities/worker/mcp", Kind::List, "only these servers, by name; none; all; empty: as All projects says. Counts for new sessions"),
    adv("Worker: effort", "/capabilities/worker/effort", Kind::Effort, "how hard the model thinks, on Claude and Codex. Enter picks one of the levels the agent's model offers; default: as All projects says"),
    adv("Worker: skills", "/capabilities/worker/skills", Kind::Choice(&TOGGLES), "default: as All projects says. off: starts without skills and slash commands (Claude and opencode)"),
    adv("Reviewer: test browser", "/capabilities/reviewer/test_browser", Kind::Choice(&TEST_BROWSERS), "default: as All projects says. chrome: only Claude in Chrome, with your logins. playwright: only Playwright, in a window of its own where you sign in. Counts for new sessions"),
    adv("Reviewer: browser", "/capabilities/reviewer/browser", Kind::Choice(&TOGGLES), "default: as All projects says. off: no browser tools (Claude in Chrome, Playwright and the like). Counts for new sessions"),
    adv("Reviewer: MCP servers", "/capabilities/reviewer/mcp", Kind::List, "only these servers, by name; none; all; empty: as All projects says. Counts for new sessions"),
    adv("Reviewer: effort", "/capabilities/reviewer/effort", Kind::Effort, "how hard the model thinks, on Claude and Codex. Enter picks one of the levels the agent's model offers; default: as All projects says"),
    adv("Reviewer: skills", "/capabilities/reviewer/skills", Kind::Choice(&TOGGLES), "default: as All projects says. off: starts without skills and slash commands (Claude and opencode)"),
    f("Tracker adapter", "/adapter", Kind::Choice(&Adapter::ALL), "none: tasks live only in TaskTrail. vivaos: also load and update VivaOS cards"),
];

pub const GLOBAL_FIELDS: &[FieldDef] = &[
    f("Agent provider", "/provider", Kind::Choice(&Provider::KEYS), "which AI tool runs the agents: claude, opencode or codex. A task can pick its own (c)"),
    f("Planner model · Claude", "/models/planner", claude_model(), "writes the plan. Enter picks one of the models your Claude Code offers"),
    f("Worker model · Claude", "/models/worker", claude_model(), "does the work"),
    f("Reviewer model · Claude", "/models/reviewer", claude_model(), "reviews the work and runs the tests"),
    f("Planner: effort", "/capabilities/planner/effort", Kind::Effort, "how hard the model thinks, on Claude and Codex. Enter picks one of the levels the agent's model offers; default: as the CLI is set up"),
    f("Worker: effort", "/capabilities/worker/effort", Kind::Effort, "how hard the model thinks, on Claude and Codex. Enter picks one of the levels the agent's model offers; default: as the CLI is set up"),
    f("Reviewer: effort", "/capabilities/reviewer/effort", Kind::Effort, "how hard the model thinks, on Claude and Codex. Enter picks one of the levels the agent's model offers; default: as the CLI is set up"),
    adv("Planner model · opencode", "/opencode/planner", opencode_model(), "Enter picks one of the models `opencode models` lists; empty: opencode's own default"),
    adv("Worker model · opencode", "/opencode/worker", opencode_model(), "empty: opencode's own default"),
    adv("Reviewer model · opencode", "/opencode/reviewer", opencode_model(), "empty: opencode's own default"),
    adv("Planner model · Codex", "/codex/planner", codex_model(), "Enter picks one of the models Codex lists; empty: Codex's own default"),
    adv("Worker model · Codex", "/codex/worker", codex_model(), "empty: Codex's own default"),
    adv("Reviewer model · Codex", "/codex/reviewer", codex_model(), "empty: Codex's own default"),
    f("Agents at once", "/agents/max_workers", Kind::Number, "how many Planners, Workers, Reviewers and agents of your own run together, across all projects; the rest wait their turn (0: no limit)"),
    f("Reviewers testing in Chrome", "/agents/browser_turns", Kind::Choice(&tasktrail_core::settings::BrowserTurns::KEYS), "they share your Chrome logins. together: all test at the same time. same_domain: one waits while another tests an app on the same domain. one_by_one: one at a time. Playwright never waits: each has its own login"),
    f("Reviewer: test browser", "/capabilities/reviewer/test_browser", Kind::Choice(&TEST_BROWSERS), "default: Claude in Chrome, and Playwright when it isn't there. chrome: only Claude in Chrome, with your logins. playwright: only Playwright, in a window of its own where you sign in (Codex and opencode always use Playwright)"),
    adv("Codex's own sandbox", "/agents/codex_sandbox", Kind::Bool, "Codex agents also run in Codex's workspace-write sandbox, which stops writes outside the worktree by scripts too. git's folder is read-only there: they can't commit, so keep Commit & log on. Not tried by TaskTrail yet"),
    f("Resume agents after a restart", "/agents/resume_after_restart", Kind::Bool, "agents that were running when TaskTrail stopped (a crash, a restart, the PC going down) start again in their own conversation when it starts, and carry on from the progress they recorded"),
    f("Worker's first start", "/agents/worker_start", Kind::Choice(&tasktrail_core::settings::WorkerStart::KEYS), "always: it carries on the Planner's conversation (same provider), so it knows how the plan was worked out. never: a conversation of its own, with the brief. adaptive: carries on only on the same model, with the plan unchanged and the Planner's context within the limit below"),
    adv("Largest Planner context to carry on", "/agents/continue_below", Kind::Number, "for adaptive: in tokens. A Planner whose last call read more than this isn't carried on"),
    f("At a usage limit", "/agents/at_limit", Kind::Choice(&tasktrail_core::settings::AtLimit::KEYS), "when an agent's CLI hits its usage limit: ask (a banner, and O switches it), switch to another CLI by itself, or wait for the reset"),
    f("Open an agent when you start it", "/agents/open_on_start", Kind::Bool, "c or W opens the agent's terminal in this window (off: the board stays in front; Enter or a opens it)"),
    f("Back after the reset", "/agents/back_after_reset", Kind::Bool, "agents switched away at a usage limit go back to their CLI by themselves after the reset, between turns (off: TaskTrail offers it)"),
    adv("Planner: browser", "/capabilities/planner/browser", Kind::Choice(&TOGGLES), "default: as the CLI is set up. off: no browser tools (Claude in Chrome, Playwright and the like). Counts for new sessions"),
    adv("Planner: MCP servers", "/capabilities/planner/mcp", Kind::List, "only these servers, by name; none; all; empty: as the CLI is set up. Counts for new sessions"),
    adv("Planner: skills", "/capabilities/planner/skills", Kind::Choice(&TOGGLES), "default: as the CLI is set up. off: starts without skills and slash commands (Claude and opencode)"),
    adv("Worker: browser", "/capabilities/worker/browser", Kind::Choice(&TOGGLES), "default: as the CLI is set up. off: no browser tools (Claude in Chrome, Playwright and the like). Counts for new sessions"),
    adv("Worker: MCP servers", "/capabilities/worker/mcp", Kind::List, "only these servers, by name; none; all; empty: as the CLI is set up. Counts for new sessions"),
    adv("Worker: skills", "/capabilities/worker/skills", Kind::Choice(&TOGGLES), "default: as the CLI is set up. off: starts without skills and slash commands (Claude and opencode)"),
    adv("Reviewer: browser", "/capabilities/reviewer/browser", Kind::Choice(&TOGGLES), "default: as the CLI is set up. off: no browser tools (Claude in Chrome, Playwright and the like). Counts for new sessions"),
    adv("Reviewer: MCP servers", "/capabilities/reviewer/mcp", Kind::List, "only these servers, by name; none; all; empty: as the CLI is set up. Counts for new sessions"),
    adv("Reviewer: skills", "/capabilities/reviewer/skills", Kind::Choice(&TOGGLES), "default: as the CLI is set up. off: starts without skills and slash commands (Claude and opencode)"),
    adv("Fetcher model · Claude", "/models/fetcher", claude_model(), "reads a tracker card (always Claude)"),
    adv("Resolver model · Claude", "/models/resolver", claude_model(), "helps with merge conflicts (always Claude)"),
    f("Editor", "/editor", Kind::Text, "Open in editor; {path} is replaced. `tasktrail editor install` adds TaskTrail for VS Code"),
    f("Data folder", "/data_folder", Kind::OptText, "where TaskTrail keeps projects, tasks, plans and agent sessions: any full path, on any drive, e.g. D:\\tasktrail-data. The data is copied there when TaskTrail restarts (close every window, or run `tasktrail daemon stop`); the old folder is left as it was"),
    f("Shared dependencies folder", "/deps/store_dir", Kind::OptText, "where shared dependencies are stored for projects without their own folder; empty: TaskTrail's data folder. Refused while a project that uses it is on another drive. After a change, old copies stay and drain; M moves them here when it's the same drive"),
    adv("Dependencies folder per drive", "/deps/drive_dirs", Kind::Map, "a store folder for every project on a drive: D: = D:\\.tasktrail-deps"),
    f("Copy on select", "/copy_on_select", Kind::Bool, "in the task view, a mouse selection is copied when you let go (off: right-click, y, Enter or Ctrl+C copies it)"),
    f("Notify: needs you", "/notifications/needs_you", Kind::Bool, "a Windows notification when an agent asks you something"),
    f("Notify: finished", "/notifications/finished", Kind::Bool, "when the Worker is done (with the checks' result)"),
    f("Notify: problems", "/notifications/problems", Kind::Bool, "when an agent fails or goes quiet, the checks fail, or a background job fails"),
    adv("Keep backups of deleted work (days)", "/delete/backup_days", Kind::Number, "a branch with work only here, or uncommitted changes, deleted with a card is kept this long in a hidden ref; u in the Background jobs window brings it back. 0 keeps none"),
    adv("Port base", "/ports/base", Kind::Number, "first port for groups that don't set their own"),
    adv("Ports per group", "/ports/span", Kind::Number, "how many ports a group spans"),
    adv("vivasync integration", "/integrations/vivasync", Kind::Bool, "VivaOS adapter: NV- ids in the work log, status rules and repos in vivasync's config"),
    adv("vivasync config", "/integrations/vivasync_config", Kind::OptText, "empty: %USERPROFILE%\\.claude\\vivaos\\config.json"),
    adv("VivaOS through its bridge", "/integrations/vivaos_bridge", Kind::Bool, "VivaOS reads and writes talk to the vivaos bridge directly, without a Claude run; off: always through Claude"),
];

/// The headings the settings list is grouped under, in the order they show.
pub const CATEGORIES: [&str; 8] = [
    "Agents and workflow",
    "Worktrees and branches",
    "Dev and checks",
    "Dependencies",
    "Merging and commits",
    "Models and tools",
    "App and data",
    "Integrations",
];

/// A field's heading, from where it is in the settings.
pub fn category(def: &FieldDef) -> &'static str {
    let path = def.path;
    let first = path.split('/').nth(1).unwrap_or("");
    let i = match first {
        "worktree_agents" | "review_rounds" | "review_gate" | "planning_limit" | "auto_approve_plan" | "agents" | "provider" => 0,
        "branch_pattern" | "default_source" | "env" | "setup" | "ports" | "local_hosts" | "domain" => 1,
        "delete" if path != "/delete/backup_days" => 1,
        "dev" | "install" | "checks" => 2,
        "deps" => 3,
        "merge" | "commit" => 4,
        "models" | "opencode" | "codex" | "capabilities" => 5,
        "adapter" | "integrations" => 7,
        _ => 6,
    };
    CATEGORIES[i]
}

/// The key `tasktrail config set` takes for a field.
pub fn dotted_key(def: &FieldDef) -> String {
    def.path.trim_start_matches('/').replace('/', ".")
}

/// Everyday words for a field that its label and key don't have.
fn aliases(path: &str) -> &'static str {
    match path {
        "/worktree_agents" => "worker limit parallel concurrent same folder shared together",
        "/agents/max_workers" => "worker limit parallel concurrent queue how many agents",
        "/agents/browser_turns" => "browser limit reviewer parallel login domain playwright",
        "/capabilities/reviewer/test_browser" => "playwright chrome testing login",
        "/deps/shared" => "node_modules node modules packages disk space",
        "/deps/store" | "/deps/store_dir" | "/deps/drive_dirs" => "node_modules packages drive location",
        "/dev/command" => "dev server start run app",
        "/dev/when_file" => "dev server different run",
        "/checks/command" => "lint test typecheck ci",
        "/install" => "npm yarn pnpm setup packages",
        "/review_rounds" => "send back fixes limit",
        "/review_gate" => "approval tests pass enforce",
        "/auto_approve_plan" => "skip planning",
        "/default_source" => "base branch",
        "/branch_pattern" => "branch name naming",
        "/env/copy" => ".env copy",
        "/ports/enabled" => "port clash",
        "/provider" => "cli claude opencode codex ai tool",
        "/capabilities/planner/browser" | "/capabilities/worker/browser" | "/capabilities/reviewer/browser" => "playwright chrome",
        "/capabilities/planner/effort" | "/capabilities/worker/effort" | "/capabilities/reviewer/effort" => "thinking reasoning",
        "/capabilities/planner/mcp" | "/capabilities/worker/mcp" | "/capabilities/reviewer/mcp" => "tools servers",
        "/capabilities/planner/skills" | "/capabilities/worker/skills" | "/capabilities/reviewer/skills" => "slash commands",
        "/data_folder" => "storage location move drive",
        "/notifications/needs_you" | "/notifications/finished" | "/notifications/problems" => "alerts toast windows",
        "/editor" => "vscode ide open",
        "/delete/backup_days" => "undo restore recover",
        "/commit/tag" => "commit message prefix",
        "/copy_on_select" => "clipboard",
        "/agents/at_limit" => "rate quota",
        "/agents/resume_after_restart" => "crash reboot",
        "/adapter" => "vivaos tracker integration",
        _ => "",
    }
}

/// The tabs search can open as a whole, with the words that find them.
pub const SECTIONS: [(Tab, &str); 4] = [
    (Tab::Groups, "apps local dev ports mother project"),
    (Tab::Links, "which agent may ask talk to another"),
    (Tab::Rules, "permissions jobs allow deny git write instructions worker planner reviewer move card"),
    (Tab::Events, "cleanup card moves enters ready to merge delete branch automation"),
];

/// Lower is better; `None`: `query` doesn't find it. Every word must be somewhere in the
/// label, the other words for it, or its key.
pub fn match_rank(query: &str, label: &str, more: &str, key: &str) -> Option<u8> {
    let query = query.trim().to_lowercase();
    let (label, more, key) = (label.to_lowercase(), more.to_lowercase(), key.to_lowercase());
    if query.is_empty() {
        return Some(0);
    }
    if query == key {
        return Some(0);
    }
    // One of the other words, typed whole, is as good as the label.
    if label.contains(&query) || more.split_whitespace().any(|w| w == query) {
        return Some(1);
    }
    let words = || query.split_whitespace();
    if words().all(|w| label.contains(w)) {
        return Some(2);
    }
    if words().all(|w| label.contains(w) || more.contains(w)) {
        return Some(3);
    }
    words().all(|w| label.contains(w) || more.contains(w) || key.contains(w)).then_some(4)
}

pub fn field_rank(query: &str, def: &FieldDef) -> Option<u8> {
    let more = format!("{} {}", aliases(def.path), category(def));
    match_rank(query, def.label, &more, &dotted_key(def))
}

/// What `0` or an empty value stands for, where the field's help says so.
fn special(def: &FieldDef, v: &Value) -> Option<&'static str> {
    if v.as_u64() == Some(0) {
        return match def.path {
            "/worktree_agents" => Some("0 · all at once"),
            "/agents/max_workers" => Some("0 · no limit"),
            "/planning_limit" => Some("0 · never warns"),
            "/review_rounds" | "/checks/retries" => Some("0 · never"),
            _ => None,
        };
    }
    if !is_unset(v) {
        return None;
    }
    Some(match def.path {
        _ if matches!(def.kind, Kind::Model { optional: true, .. }) => "its own default",
        "/default_source" => "not set · last used, or asks",
        "/domain/subdomain" => "automatic · from the env files",
        "/deps/store" => "automatic · by drive",
        "/deps/store_dir" => "automatic · data folder",
        "/deps/paths" => "automatic · found",
        "/integrations/vivasync_config" => "automatic",
        "/dev/command" | "/install" | "/checks/command" | "/commit/log_action" | "/setup/script" | "/domain/pattern" => "not set",
        p if p.starts_with("/capabilities/") => "default",
        _ if matches!(def.kind, Kind::List | Kind::Map) => "none",
        _ => return None,
    })
}

/// Nothing is chosen: no value, or an empty one.
pub fn is_unset(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
        _ => false,
    }
}

/// When a saved change counts, for the fields where that is known.
pub fn takes_effect(path: &str) -> Option<&'static str> {
    match path {
        p if p.starts_with("/capabilities/") && p.ends_with("/effort") => Some("Counts from each agent's next start. A card's own effort goes over it."),
        p if p.starts_with("/capabilities/") => Some("Counts for new sessions."),
        "/worktree_agents" | "/agents/max_workers" => Some("Applies at once: a higher limit starts waiting agents."),
        "/agents/browser_turns" => Some("Applies at once."),
        "/data_folder" => Some("Counts after TaskTrail restarts."),
        _ => None,
    }
}

/// How a field shows in the list.
pub fn show(value: &Value, def: &FieldDef) -> String {
    let v = value.pointer(def.path).unwrap_or(&Value::Null);
    if let Some(text) = special(def, v) {
        return text.into();
    }
    match (def.kind, v) {
        (_, Value::Null) => "—".into(),
        (Kind::Bool, Value::Bool(b)) => if *b { "on" } else { "off" }.into(),
        (_, Value::String(s)) if s.is_empty() => "—".into(),
        _ => edit_text(value, def),
    }
}

/// The text a field's editor starts with.
pub fn edit_text(value: &Value, def: &FieldDef) -> String {
    let v = value.pointer(def.path).unwrap_or(&Value::Null);
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "),
        Value::Object(o) => o
            .iter()
            .map(|(k, v)| format!("{k} = {}", v.as_str().unwrap_or_default()))
            .collect::<Vec<_>>()
            .join("; "),
        other => other.to_string(),
    }
}

/// Puts typed text into a field.
pub fn set_text(value: &mut Value, def: &FieldDef, text: &str) -> Result<(), String> {
    let text = text.trim();
    let new = match def.kind {
        Kind::Text | Kind::Model { optional: false, .. } => Value::String(text.into()),
        Kind::OptText | Kind::Effort | Kind::Model { optional: true, .. } => {
            if text.is_empty() {
                Value::Null
            } else {
                Value::String(text.into())
            }
        }
        Kind::List => Value::Array(
            text.split(',').map(str::trim).filter(|s| !s.is_empty()).map(|s| Value::String(s.into())).collect(),
        ),
        Kind::Map => {
            let mut map = serde_json::Map::new();
            for part in text.split(';').map(str::trim).filter(|s| !s.is_empty()) {
                let Some((k, v)) = part.split_once('=') else {
                    return Err(format!("'{part}' needs the form key = value"));
                };
                map.insert(k.trim().into(), Value::String(v.trim().into()));
            }
            Value::Object(map)
        }
        Kind::Number => Value::from(text.parse::<u32>().map_err(|_| format!("'{text}' is not a number"))?),
        Kind::Bool | Kind::Choice(_) => return Err("this field is changed with Enter".into()),
    };
    put(value, def.path, new);
    Ok(())
}

/// Bool fields flip; choices move to the next option.
pub fn step(value: &mut Value, def: &FieldDef) -> bool {
    let new = match def.kind {
        Kind::Bool => Value::Bool(!value.pointer(def.path).and_then(Value::as_bool).unwrap_or(false)),
        Kind::Choice(options) => {
            let now = value.pointer(def.path).and_then(Value::as_str).unwrap_or("");
            let i = options.iter().position(|o| *o == now).map_or(0, |i| (i + 1) % options.len());
            Value::String(options[i].into())
        }
        _ => return false,
    };
    put(value, def.path, new);
    true
}

fn put(value: &mut Value, path: &str, new: Value) {
    let (parent, key) = path.rsplit_once('/').unwrap_or(("", path));
    let target = if parent.is_empty() { Some(&mut *value) } else { value.pointer_mut(parent) };
    if let Some(Value::Object(o)) = target {
        o.insert(key.into(), new);
    }
}

/// Global settings and groups, as the daemon sent them.
#[derive(Debug, Clone, Default)]
pub struct ConfigView {
    pub settings: GlobalSettings,
    pub groups: Groups,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    #[default]
    Project,
    Global,
    Groups,
    /// Which agent may ask which (PLAN.md, 41.1).
    Links,
    /// The agents' jobs and permissions (PLAN.md, section 23).
    Rules,
    /// What TaskTrail does when a card moves between boards (PLAN.md 26).
    Events,
}

impl Tab {
    pub const ALL: [Tab; 6] = [Tab::Project, Tab::Global, Tab::Groups, Tab::Links, Tab::Rules, Tab::Events];

    pub fn label(self) -> &'static str {
        match self {
            Tab::Project => "This project",
            Tab::Global => "All projects",
            Tab::Groups => "Linked groups",
            Tab::Links => "Agent links",
            Tab::Rules => "Agent rules",
            Tab::Events => "Board events",
        }
    }
}

/// One line of the groups list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GroupRow {
    Group { name: String, summary: String },
    Project { group: String, name: String, summary: String, mother: bool, this_repo: bool },
}

pub fn group_rows(config: &ConfigView, project: Option<&ProjectMeta>) -> Vec<GroupRow> {
    let here = project.and_then(|m| config.groups.find(m.origin.as_deref(), &m.repo_path));
    let mut rows = Vec::new();
    for (gname, g) in config.groups.iter() {
        let l = g.layout(config.settings.ports);
        rows.push(GroupRow::Group {
            name: gname.clone(),
            summary: format!(
                "{} project(s) · ports {}–{} in {} blocks of {}",
                g.repos.len(),
                l.base,
                l.end().saturating_sub(1),
                l.blocks,
                l.size
            ),
        });
        let slots = g.slots();
        for (name, r) in g.repos.iter() {
            let slot = slots.iter().find(|(n, _)| n == name).map_or(0, |(_, s)| *s);
            let links: Vec<String> = r.links.iter().map(|(to, keys)| format!("{to} ({})", keys.join(", "))).collect();
            let mut summary = format!("slot {slot} · {}", r.paths.first().map(String::as_str).unwrap_or("no path"));
            if !links.is_empty() {
                summary.push_str(&format!(" · links {}", links.join(", ")));
            }
            rows.push(GroupRow::Project {
                group: gname.clone(),
                name: name.clone(),
                summary,
                mother: g.parent == *name,
                this_repo: here.as_ref().is_some_and(|(hg, hn)| hg == gname && hn == name),
            });
        }
    }
    rows
}

/// What this repo is added to a group as.
pub fn repo_entry(meta: &ProjectMeta) -> (String, GroupRepo) {
    let remote = meta.origin.as_deref().map(remote_name).unwrap_or_default();
    let folder = meta.repo_path.replace('\\', "/").rsplit('/').next().unwrap_or("").to_string();
    let name: String = meta
        .name
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || "-_.".contains(c) { c } else { '-' })
        .collect();
    let name = if name.trim_matches('-').is_empty() { folder } else { name };
    (name, GroupRepo { remote, paths: vec![meta.repo_path.replace('\\', "/")], ..GroupRepo::default() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tasktrail_proto::ProjectSettings;

    fn field(path: &str) -> &'static FieldDef {
        PROJECT_FIELDS.iter().find(|f| f.path == path).unwrap()
    }

    #[test]
    fn fields_edit_and_round_trip() {
        let mut v = serde_json::to_value(ProjectSettings::default()).unwrap();
        // Every field points at something that exists.
        for f in PROJECT_FIELDS {
            assert!(v.pointer(f.path).is_some(), "{}", f.path);
        }
        let g = serde_json::to_value(GlobalSettings::default()).unwrap();
        for f in GLOBAL_FIELDS {
            assert!(g.pointer(f.path).is_some(), "{}", f.path);
        }

        set_text(&mut v, field("/env/copy"), ".env, .env.local ,").unwrap();
        set_text(&mut v, field("/env/names"), "staging, qa").unwrap();
        set_text(&mut v, field("/dev/when_file"), "scripts/dev.js = yarn dev {env} -p {port}").unwrap();
        set_text(&mut v, field("/install"), "  ").unwrap();
        assert!(set_text(&mut v, field("/domain/overrides"), "dev").is_err());
        step(&mut v, field("/setup/provider"));
        step(&mut v, field("/ports/enabled"));
        let s: ProjectSettings = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(s.env.copy, [".env", ".env.local"]);
        assert_eq!(s.env.names, ["staging", "qa"]);
        assert_eq!(s.dev.when_file["scripts/dev.js"], "yarn dev {env} -p {port}");
        assert_eq!(s.setup.provider, SetupProvider::Worktrunk);
        assert!(!s.ports.enabled && s.install.is_none());
        assert_eq!(show(&v, field("/install")), "not set");
        assert_eq!(show(&v, field("/deps/store")), "automatic · by drive");
        assert_eq!(show(&v, field("/deps/key_files")), "none");
        assert_eq!(edit_text(&v, field("/env/copy")), ".env, .env.local");
    }

    #[test]
    fn this_repo_becomes_a_group_entry() {
        let meta = ProjectMeta {
            id: "x".into(),
            name: "My App".into(),
            repo_path: "D:\\code\\my-app".into(),
            origin: Some("git@github.com:me/my-app.git".into()),
            created_at: 0,
            settings: Default::default(),
            last_prefix: None,
            last_source: None,
            last_env: None, worktree_tags: Default::default(),
        };
        let (name, repo) = repo_entry(&meta);
        assert_eq!((name.as_str(), repo.remote.as_str(), repo.paths[0].as_str()), ("my-app", "my-app", "D:/code/my-app"));
    }
}

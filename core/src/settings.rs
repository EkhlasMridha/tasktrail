//! Settings (PLAN.md, Step 11): nothing project-specific is built in, it all comes from here.
//!
//! - [`ProjectSettings`] live in each project's `project.json`; a new project starts from
//!   these defaults.
//! - [`GlobalSettings`] live in `data\config.json`.
//!
//! Every field has a default, so older or hand-written files with missing keys still load.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::model::{AgentRole, Provider, TaskKind};

// --- per project -----------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectSettings {
    /// Task branch names: `{prefix}` ends in `/`, `{env}` picks the env file. Branches
    /// without `{env}` are allowed.
    pub branch_pattern: String,
    pub env: EnvSettings,
    pub setup: SetupSettings,
    pub ports: PortSettings,
    /// Hosts in env values that point at this machine and get the task's port.
    pub local_hosts: Vec<String>,
    pub domain: DomainSettings,
    pub dev: DevSettings,
    /// Run once in a new worktree, before the dev server.
    pub install: Option<String>,
    pub merge: MergeSettings,
    pub commit: CommitSettings,
    /// The tracker adapter: none (local tasks only) or VivaOS.
    pub adapter: Adapter,
    /// Run in the worktree when the Worker finishes its turn.
    pub checks: CheckSettings,
    /// The branch a task branch is made from when the Planner finishes and the card moves
    /// to Work in Progress by itself (PLAN.md, 23.1). None: the card waits for the user to
    /// make its branch.
    pub default_source: Option<String>,
    /// Approve plans without waiting: when the Planner is done and the project has a
    /// default source branch, the branch is made and the Worker starts by itself. Off: the
    /// card waits on Planning as "plan ready" until the user approves it (W).
    pub auto_approve_plan: bool,
    /// How many plans may wait for approval on Planning before its title warns (0: never).
    /// Plans nobody reads are where the flow stops.
    pub planning_limit: u32,
    /// How many times the Reviewer may send a card back to the Worker before the card
    /// waits in Review for the user (PLAN.md, 23.1). 0: the Reviewer never sends it back.
    pub review_rounds: u32,
    /// What an approval that misses something does: `enforce` refuses it and says what is
    /// missing, `warn` lets it through and says so on the timeline.
    pub review_gate: ReviewGate,
    /// How many agents (Workers, Reviewers, your own agents) of the cards that work in one
    /// worktree run there at once (PLAN-36): 1 runs them one by one, 0 lets them all run
    /// together. Cards share a worktree by sharing a card's worktree, or by working in the
    /// main checkout.
    pub worktree_agents: u32,
    /// The user's agents that work on boards with no agent of their own, by the board's id
    /// (PLAN.md, 45).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub board_agents: BTreeMap<String, BoardAgent>,
    /// What TaskTrail does when a card moves from one board to another (PLAN.md 26).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub move_events: Vec<MoveEvent>,
    /// How the task's time is logged (PLAN-29, 29.8).
    pub worklog: WorklogSettings,
    /// One stored copy of each set of dependencies, shared by the worktrees (PLAN-31).
    pub deps: DepsSettings,
    /// Which boxes of the delete dialog start ticked (PLAN-32 32.3.10).
    pub delete: DeleteDefaults,
    /// What each agent starts with, over the global settings.
    pub capabilities: crate::capabilities::RoleCapabilities,
}

/// The agent of a board that has none of its own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardAgent {
    pub agent: String,
    /// It starts when a card arrives; else the user starts it.
    #[serde(default)]
    pub on_arrival: bool,
}

/// "When a card is deleted: start with these ticked" (PLAN-32 32.3.10). A part with a
/// warning still starts unticked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeleteDefaults {
    pub worktree: bool,
    pub branch: bool,
    pub sessions: bool,
}

impl Default for DeleteDefaults {
    fn default() -> Self {
        DeleteDefaults { worktree: true, branch: true, sessions: true }
    }
}

/// Backups of unsaved work a delete removed (PLAN-32 32.3.3, 32.3.10).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GlobalDelete {
    /// Days a backup is kept; 0 keeps none.
    pub backup_days: u32,
}

impl Default for GlobalDelete {
    fn default() -> Self {
        GlobalDelete { backup_days: 30 }
    }
}

/// Shared dependencies for one project (PLAN-31, 31.3.15).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DepsSettings {
    /// Worktrees get their `node_modules` from stored copies. Off: one install per worktree.
    pub shared: bool,
    /// This project's store folder (`{primary}`, `{repo}` replaced); empty: the folder for
    /// its drive, else the global one.
    pub store: Option<String>,
    /// What a worktree gets: `link` (its `node_modules` is a link to the stored copy, so the
    /// worktree holds no dependency files of its own) or `files` (a real `node_modules`
    /// whose files are clones of, or hard links to, the stored copy).
    pub layout: DepsLayout,
    /// How files are shared: auto (clone, then hard link, then copy) or one of them.
    pub method: ShareMethod,
    /// Folders (relative to the repo) that hold Node projects; empty: found by scanning.
    pub paths: Vec<String>,
    /// How deep the scan for Node projects goes.
    pub scan_depth: u32,
    /// Files (relative to the repo) whose content changes what ends up in `node_modules`,
    /// for example `prisma/schema.prisma`.
    pub key_files: Vec<String>,
    /// Folders inside `node_modules` copied per worktree, never shared (generated clients).
    pub copy_paths: Vec<String>,
    /// After a stored copy is put in a worktree: `lifecycle` (the root `prepare` and
    /// `postinstall` scripts), `none`, or a command.
    pub after_link: String,
    /// Unused copies are deleted after this many days.
    pub keep_days: u32,
    /// The most recently used unused copies always kept.
    pub keep_unused: u32,
    /// Delete the oldest unused copies first when the store is bigger (GB).
    pub max_gb: Option<u32>,
}

impl Default for DepsSettings {
    fn default() -> Self {
        DepsSettings {
            shared: false,
            store: None,
            layout: DepsLayout::Link,
            method: ShareMethod::Auto,
            paths: vec![],
            scan_depth: 3,
            key_files: vec![],
            copy_paths: vec![".prisma".into()],
            after_link: "lifecycle".into(),
            keep_days: 7,
            keep_unused: 2,
            max_gb: None,
        }
    }
}

impl DepsSettings {
    /// The project's own store folder, when one is set.
    pub fn own_store(&self) -> Option<&str> {
        self.store.as_deref().map(str::trim).filter(|s| !s.is_empty())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ShareMethod {
    #[default]
    Auto,
    Clone,
    Hardlink,
    Copy,
}

impl ShareMethod {
    pub const ALL: [&'static str; 4] = ["auto", "clone", "hardlink", "copy"];
}

/// What a worktree's `node_modules` is when dependencies are shared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum DepsLayout {
    /// A link (a junction on Windows, a symlink elsewhere) to the stored copy's
    /// `node_modules` in the shared dependencies folder.
    #[default]
    Link,
    /// A real folder whose files are clones of, or hard links to, the stored copy.
    Files,
}

impl DepsLayout {
    pub const ALL: [&'static str; 2] = ["link", "files"];
}

/// The task's time for the worklog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct WorklogSettings {
    /// The buffer added to the span, by size: a share (%), at least `min`, at most `max`
    /// minutes.
    pub buffer: crate::tasktime::BufferTable,
}

/// What a board event does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MoveAction {
    /// Removes the task's worktree; the branch stays.
    #[default]
    RemoveWorktree,
    /// Removes the worktree (if it is still there), then the local branch.
    RemoveBranch,
}

impl MoveAction {
    pub const ALL: [MoveAction; 2] = [MoveAction::RemoveWorktree, MoveAction::RemoveBranch];

    pub fn label(self) -> &'static str {
        match self {
            MoveAction::RemoveWorktree => "remove the worktree",
            MoveAction::RemoveBranch => "remove the branch and its worktree",
        }
    }
}

/// Something TaskTrail does when a card moves from one board to another (PLAN.md 26).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct MoveEvent {
    /// The board the card leaves; empty: any board.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub from: String,
    /// The board it arrives on.
    pub to: String,
    pub action: MoveAction,
    /// Removes the branch even when its work is in no destination and not on origin.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub force: bool,
    /// Turned off: kept, but does nothing.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub off: bool,
}

impl MoveEvent {
    /// Whether a card moving `from` → `to` sets it off.
    pub fn fires(&self, from: &str, to: &str) -> bool {
        !self.off && self.to == to && from != to && (self.from.is_empty() || self.from == from)
    }
}

/// Checks run when the Worker finishes its turn: lint, type check, tests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CheckSettings {
    /// Runs in the task's worktree; `{base}` is the branch the task started from. None:
    /// no checks, only the size of the change is shown.
    pub command: Option<String>,
    /// A failure goes back to the Worker as its next prompt, at most this many times in a
    /// row (0: never; the card then waits in Review with the failure on it).
    pub retries: u32,
    /// Files git ignores that the result depends on (an env file), from the worktree: a
    /// pass counts only while they are the same. Only a hash of them is kept.
    pub inputs: Vec<String>,
    /// A pass on exactly the same code, command and inputs isn't run again. Off: for tests
    /// that depend on outside services.
    pub reuse: bool,
}

impl Default for CheckSettings {
    fn default() -> Self {
        CheckSettings { command: None, retries: 2, inputs: Vec::new(), reuse: true }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EnvSettings {
    /// The env file for an environment, `{env}` replaced.
    pub file: String,
    /// Used when the branch has no environment, or its file is missing.
    pub fallback: String,
    /// Files copied from the primary checkout into a task worktree (`*` matches any text).
    pub copy: Vec<String>,
    /// Environments offered besides the ones with an env file in the primary checkout.
    pub names: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum SetupProvider {
    /// TaskTrail's own engine: env files, ports, URL rewriting, links.
    #[default]
    Builtin,
    /// `git-wt`; Worktrunk's hooks do the setup.
    Worktrunk,
    /// A custom command.
    Script,
    /// A plain `git worktree`.
    None,
}

impl SetupProvider {
    pub const ALL: [&'static str; 4] = ["builtin", "worktrunk", "script", "none"];
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SetupSettings {
    pub provider: SetupProvider,
    /// For `script`: `{branch} {worktree} {primary} {env}` are replaced.
    pub script: Option<String>,
    /// Where new worktrees go (builtin, script, none): `{primary}`, `{repo}`, `{branch}`.
    pub worktree_path: String,
    /// The Worktrunk command, for the worktrunk provider.
    pub worktrunk: String,
}

impl Default for SetupSettings {
    fn default() -> Self {
        SetupSettings {
            provider: SetupProvider::Builtin,
            script: None,
            worktree_path: "{primary}/../{repo}.{branch}".into(),
            worktrunk: "git-wt".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PortSettings {
    /// Give each task branch its own ports (the group's layout, or a group of one).
    pub enabled: bool,
}

impl Default for PortSettings {
    fn default() -> Self {
        PortSettings { enabled: true }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct DomainSettings {
    /// A local domain per environment, `{env}` replaced, for example `app-{env}.test`.
    pub pattern: Option<String>,
    /// Environments whose domain doesn't follow the pattern.
    pub overrides: BTreeMap<String, String>,
    /// Check the Windows hosts file has the domain.
    pub hosts_check: bool,
    /// This project's name on the environment's domain: `invoice` gives
    /// `invoice.finstylentdev.com` on a stylent branch. Empty: the subdomain the project's
    /// own URL has in its env files, if any.
    pub subdomain: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct DevSettings {
    /// Starts the dev server: `{port}`, `{env}`, `{envfile}` are replaced.
    pub command: Option<String>,
    /// Used instead of `command` when the file exists in the worktree.
    pub when_file: BTreeMap<String, String>,
    /// Hosts the Reviewer's browser may open besides the task's own app, such as a login
    /// page's: `login.example.com`, `localhost:8080`, `*.example.com`; `*`: any.
    pub test_hosts: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MergeSettings {
    /// Deleted from the task worktree before a merge.
    pub remove_files: Vec<String>,
    /// Link the primary checkout's `node_modules` into temporary merge worktrees.
    pub link_node_modules: bool,
    /// Run git hooks during merges.
    pub run_hooks: bool,
}

impl Default for MergeSettings {
    fn default() -> Self {
        MergeSettings { remove_files: vec![], link_node_modules: false, run_hooks: true }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CommitSettings {
    /// Put in front of commit messages; `{id}` is the task id.
    pub tag: String,
    /// "Commit & log": a command or a Claude skill (`/name`).
    pub log_action: Option<String>,
    /// Run the log action by itself when the Worker finishes and the checks pass (or
    /// there are none), if the worktree has changes. The Worker then leaves committing to it.
    pub auto: bool,
    /// The Claude model a skill action runs on, in its own session (empty: Claude's default).
    pub model: String,
}

impl Default for CommitSettings {
    fn default() -> Self {
        CommitSettings { tag: "#{id}: ".into(), log_action: None, auto: true, model: "sonnet".into() }
    }
}

impl CommitSettings {
    /// The log action, when one is set.
    pub fn action(&self) -> Option<&str> {
        self.log_action.as_deref().map(str::trim).filter(|a| !a.is_empty())
    }

    /// The Worker leaves committing to the log action, which runs when it finishes.
    pub fn commits_for_worker(&self) -> bool {
        self.auto && self.action().is_some()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Adapter {
    #[default]
    None,
    Vivaos,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ReviewGate {
    #[default]
    Enforce,
    Warn,
}

impl ReviewGate {
    pub const ALL: [&'static str; 2] = ["enforce", "warn"];

    pub fn label(self) -> &'static str {
        match self {
            ReviewGate::Enforce => "enforce",
            ReviewGate::Warn => "warn",
        }
    }
}

impl Adapter {
    pub const ALL: [&'static str; 2] = ["none", "vivaos"];
}

impl Default for ProjectSettings {
    fn default() -> Self {
        ProjectSettings {
            capabilities: Default::default(),
            branch_pattern: "{prefix}/{env}@{feature}".into(),
            env: EnvSettings::default(),
            setup: SetupSettings::default(),
            ports: PortSettings::default(),
            local_hosts: vec!["localhost".into(), "127.0.0.1".into()],
            domain: DomainSettings::default(),
            dev: DevSettings::default(),
            install: None,
            merge: MergeSettings::default(),
            commit: CommitSettings::default(),
            adapter: Adapter::None,
            checks: CheckSettings::default(),
            default_source: None,
            auto_approve_plan: false,
            planning_limit: 3,
            review_rounds: 3,
            review_gate: ReviewGate::default(),
            worktree_agents: 1,
            board_agents: BTreeMap::new(),
            move_events: vec![],
            worklog: WorklogSettings::default(),
            deps: DepsSettings::default(),
            delete: DeleteDefaults::default(),
        }
    }
}

impl Default for EnvSettings {
    fn default() -> Self {
        EnvSettings { file: ".env.local.{env}".into(), fallback: ".env.local".into(), copy: vec![".env*".into()], names: vec![] }
    }
}

impl ProjectSettings {
    /// Problems that make the settings unusable; empty when they are fine.
    /// The subdomain as set, from whatever was typed or pasted: `http://invoice.finstylentdev.com:3000/x`,
    /// `invoice.financfydev.com` and `invoice` all give `invoice`. `None`: not set;
    /// `Some("")`: only a domain was given.
    pub fn subdomain(&self) -> Option<String> {
        let raw = self.domain.subdomain.as_deref().map(str::trim).filter(|s| !s.is_empty())?;
        let raw = raw.split_once("://").map(|(_, rest)| rest).unwrap_or(raw);
        let host = raw.split([':', '/', '?', '#']).next().unwrap_or("").trim_matches('.').to_ascii_lowercase();
        // The domains a host may end in: the pattern's (any environment), the overrides and
        // the local wildcard hosts (`*.fin*dev.com`).
        let mut domains: Vec<String> = self.domain.pattern.iter().filter(|p| !p.trim().is_empty()).map(|p| p.replace("{env}", "*")).collect();
        domains.extend(self.domain.overrides.values().cloned());
        domains.extend(self.local_hosts.iter().filter_map(|h| h.strip_prefix("*.")).map(String::from));
        let is_domain = |s: &str| domains.iter().any(|d| crate::rules::text_matches(d, s));
        if is_domain(&host) {
            return Some(String::new());
        }
        let cut = host.char_indices().filter(|(_, c)| *c == '.').map(|(i, _)| i).find(|i| is_domain(&host[i + 1..]));
        Some(cut.map(|i| host[..i].to_string()).unwrap_or(host))
    }

    /// Tidies what was typed before saving: the subdomain keeps only its name.
    pub fn tidy(&mut self) {
        if let Some(sub) = self.subdomain().filter(|s| !s.is_empty()) {
            self.domain.subdomain = Some(sub);
        }
    }

    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        if !self.branch_pattern.contains("{feature}") {
            out.push("the branch pattern needs {feature}".into());
        }
        if self.env.file.trim().is_empty() {
            out.push("the env file can't be empty".into());
        }
        for e in self.env.names.iter().filter(|e| !crate::naming::is_env_name(e)) {
            out.push(format!("the environment '{e}' takes letters, digits, - _ and . only, like staging"));
        }
        for f in &self.checks.inputs {
            let p = std::path::Path::new(f.trim());
            if p.is_absolute() || p.components().any(|c| !matches!(c, std::path::Component::Normal(_) | std::path::Component::CurDir)) {
                out.push(format!("the check input {f} must be a path inside the worktree"));
            }
        }
        if self.setup.provider != SetupProvider::Worktrunk && !self.setup.worktree_path.contains("{branch}") {
            out.push("the worktree path needs {branch}".into());
        }
        if self.setup.provider == SetupProvider::Script && blank(&self.setup.script) {
            out.push("the script setup provider needs a script".into());
        }
        if let Some(p) = &self.domain.pattern {
            if !p.trim().is_empty() && !p.contains("{env}") {
                out.push("the domain pattern needs {env}".into());
            }
        }
        match self.subdomain().as_deref() {
            Some("") => out.push("that is the domain itself: give only the part before it, like invoice".into()),
            Some(sub) if !sub.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.') || sub.starts_with(['.', '-']) || sub.ends_with(['.', '-']) => {
                out.push("the subdomain takes letters, digits, - and . only, like invoice".into())
            }
            _ => {}
        }
        out.extend(self.capabilities.problems());
        for h in self.dev.test_hosts.iter().filter(|h| !crate::browser::is_host(h)) {
            out.push(format!("the test host {h} must be only a host, like login.example.com or localhost:8080"));
        }
        if let Some(c) = &self.dev.command {
            if !c.trim().is_empty() && !c.contains("{port}") {
                out.push("the dev command needs {port}".into());
            }
        }
        for (file, c) in &self.dev.when_file {
            if !c.contains("{port}") {
                out.push(format!("the dev command for {file} needs {{port}}"));
            }
        }
        for e in &self.move_events {
            if e.to.trim().is_empty() {
                out.push("a board event needs the board a card moves to".into());
            } else if e.from == e.to {
                out.push("a board event needs two different boards".into());
            }
        }
        if !self.commit.tag.contains("{id}") {
            out.push("the commit tag needs {id}".into());
        }
        if self.worktree_agents > 50 {
            out.push("agents at once in one worktree: at most 50 (0 means all at once)".into());
        }
        out
    }

    /// How many agents of the cards working in one worktree may run there at once; `None`:
    /// no limit (PLAN-36).
    pub fn worktree_limit(&self) -> Option<usize> {
        (self.worktree_agents > 0).then_some(self.worktree_agents as usize)
    }
}

fn blank(s: &Option<String>) -> bool {
    s.as_deref().is_none_or(|s| s.trim().is_empty())
}

// --- global ----------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GlobalSettings {
    /// The CLI that runs card agents when a card doesn't choose one (PLAN.md, section 19).
    pub provider: Provider,
    /// Claude's models (the Fetcher and the resolver always use Claude).
    pub models: Models,
    /// opencode's models per role, `provider/model`; empty: opencode's own default.
    pub opencode: ProviderModels,
    /// Codex's models per role; empty: Codex's own default.
    pub codex: ProviderModels,
    /// "Open in editor": `{path}` is replaced.
    pub editor: String,
    pub ports: PortDefaults,
    /// The port block registry shared with Worktrunk's script; empty means
    /// `%APPDATA%\worktrunk\port-blocks.txt`.
    pub port_registry: Option<String>,
    pub integrations: Integrations,
    /// Prompt templates: the middle of a card agent's prompt, between the user's
    /// instruction and the story (PLAN.md, section 20). Were "saved briefs".
    #[serde(alias = "briefs", skip_serializing_if = "Vec::is_empty")]
    pub templates: Vec<PromptTemplate>,
    /// The template a story card starts with (by name). Was the default brief.
    #[serde(alias = "default_brief", skip_serializing_if = "Option::is_none")]
    pub default_story: Option<String>,
    /// The template an issue card starts with (by name).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_issue: Option<String>,
    /// Which Windows notifications to show.
    pub notifications: NotificationSettings,
    /// How many agents run at once (PLAN.md, 6.2 and section 22).
    pub agents: AgentLimits,
    /// Which agents may ask each other.
    pub ask: AskSettings,
    /// Background git updates (PLAN.md, Step 7).
    pub git: GitSettings,
    /// Where TaskTrail keeps its data; `None`: `data\` next to the binaries. Not saved with
    /// the settings (they live in that folder): the daemon fills it in from, and saves it
    /// to, `data-folder.json` next to the binaries (`paths::choose_data_dir`).
    pub data_folder: Option<String>,
    /// The task view copies a mouse selection as soon as the drag ends, as most Linux
    /// terminals do (PLAN-29, 29.4). Off: right-click, `y`, Enter or Ctrl+C copies.
    pub copy_on_select: bool,
    /// Where shared dependencies are stored (PLAN-31, 31.3.2).
    pub deps: GlobalDeps,
    /// How long backups of deleted work are kept (PLAN-32).
    pub delete: GlobalDelete,
    /// What each agent starts with: the browser, MCP servers, effort, skills.
    pub capabilities: crate::capabilities::RoleCapabilities,
}

/// The store folders for shared dependencies (PLAN-31, 31.3.2, 31.3.15).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct GlobalDeps {
    /// The "Shared dependencies folder"; empty: `<data folder>/deps`.
    pub store_dir: Option<String>,
    /// A folder per drive (`D:` on Windows, a mount point elsewhere), for the projects on
    /// that drive that have no folder of their own.
    pub drive_dirs: BTreeMap<String, String>,
    /// Folders used before a change, still handed out until emptied by cleanup.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub old_dirs: Vec<String>,
}

impl GlobalDeps {
    /// The global folder, when one is set.
    pub fn own_dir(&self) -> Option<&str> {
        self.store_dir.as_deref().map(str::trim).filter(|s| !s.is_empty())
    }
}

/// Background git updates: how often TaskTrail fetches while a window is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GitSettings {
    /// Minutes between background fetches of each open project; 0: never (the refresh key
    /// still fetches).
    pub fetch_minutes: u32,
}

impl Default for GitSettings {
    fn default() -> Self {
        GitSettings { fetch_minutes: 15 }
    }
}

/// The "agents at once" limit (PLAN.md, 6.2 and section 22 and 51). Each agent
/// is an AI CLI that stays open, often a few hundred MB, until it is closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentLimits {
    /// Agents open at once, across all projects; 0: no limit. More wait in a queue on
    /// their cards, by the card's priority, then first come, first served.
    pub max_workers: u32,
    /// When Reviewers may test in Claude in Chrome together: they share its logins.
    /// (`max_browser` until 1.4, with 1 as the default.)
    pub browser_turns: BrowserTurns,
    /// Codex agents also run in Codex's own `workspace-write` sandbox. It keeps git's
    /// folder read-only, so they can't commit in it. They can't ask to leave it either.
    pub codex_sandbox: bool,
    /// Agents that were running when the daemon stopped (a crash, a restart, the machine
    /// going down) start again when it starts, in their own conversation.
    pub resume_after_restart: bool,
    /// Whether the Worker's first start carries on the Planner's conversation (same
    /// provider), on the Worker's model, instead of a new one. `None`: a file from before
    /// this setting, which `worker_continues_planner` speaks for.
    #[serde(default)]
    pub worker_start: Option<WorkerStart>,
    /// The same as older versions read it: always, or never. Saved with `worker_start`.
    pub worker_continues_planner: bool,
    /// `adaptive`: the largest Planner context, in tokens, that the Worker carries on.
    pub continue_below: u32,
    /// What happens when an agent's CLI hits its usage limit (PLAN-30.md, 30.17b,
    /// decision 17): ask (a banner and `O`), switch to another CLI by itself, or wait.
    pub at_limit: AtLimit,
    /// After the reset, agents switched away at the limit go back by themselves, between
    /// turns (decision 19; off: TaskTrail offers it).
    pub back_after_reset: bool,
    /// Starting an agent from a window (`c`, `W`) opens its terminal there. Off: the board
    /// stays in front, and Enter or `a` opens the agent when you want it.
    pub open_on_start: bool,
}

/// One agent may ask another; written `worker > reviewer`, by their keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct AskLink {
    pub from: AgentRole,
    pub to: AgentRole,
}

impl TryFrom<String> for AskLink {
    type Error = String;

    fn try_from(text: String) -> Result<AskLink, String> {
        match text.split_once('>').map(|(from, to)| (from.trim(), to.trim())) {
            Some((from, to)) if !from.is_empty() && !to.is_empty() => Ok(AskLink { from: AgentRole::custom(from), to: AgentRole::custom(to) }),
            _ => Err(format!("\"{text}\" isn't a link: write it like worker > reviewer")),
        }
    }
}

impl From<AskLink> for String {
    fn from(l: AskLink) -> String {
        format!("{} > {}", l.from.key(), l.to.key())
    }
}

/// Which of a card's agents may ask which other one about its work (`tasktrail agent
/// ask`), the user's own agents too. None until the user links two.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "AskFile")]
pub struct AskSettings {
    pub links: Vec<AskLink>,
    /// From before links: the user's own agents may ask all three. The daemon writes it out
    /// as links ([`AskSettings::settle`]).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub own_agents: bool,
    /// Questions an agent may ask in one session; 0: no limit.
    pub per_run: u32,
}

/// The settings as files have them, with the on/off switches from before links.
#[derive(Deserialize)]
#[serde(default)]
struct AskFile {
    links: Vec<AskLink>,
    planner_worker: bool,
    planner_reviewer: bool,
    worker_planner: bool,
    worker_reviewer: bool,
    reviewer_planner: bool,
    reviewer_worker: bool,
    own_agents: bool,
    per_run: u32,
}

impl Default for AskFile {
    fn default() -> Self {
        AskFile {
            links: vec![],
            planner_worker: false,
            planner_reviewer: false,
            worker_planner: false,
            worker_reviewer: false,
            reviewer_planner: false,
            reviewer_worker: false,
            own_agents: false,
            per_run: 3,
        }
    }
}

impl From<AskFile> for AskSettings {
    fn from(f: AskFile) -> AskSettings {
        use AgentRole::{Planner, Reviewer, Worker};
        let mut out = AskSettings { links: vec![], own_agents: f.own_agents, per_run: f.per_run };
        for l in f.links {
            out.set(l.from, l.to, true);
        }
        for (on, from, to) in [
            (f.planner_worker, Planner, Worker),
            (f.planner_reviewer, Planner, Reviewer),
            (f.worker_planner, Worker, Planner),
            (f.worker_reviewer, Worker, Reviewer),
            (f.reviewer_planner, Reviewer, Planner),
            (f.reviewer_worker, Reviewer, Worker),
        ] {
            if on {
                out.set(from, to, true);
            }
        }
        out
    }
}

impl Default for AskSettings {
    fn default() -> Self {
        AskFile::default().into()
    }
}

impl AskSettings {
    pub fn allows(&self, from: AgentRole, to: AgentRole) -> bool {
        from != to && (self.links.contains(&AskLink { from, to }) || self.own_agents && from.is_custom() && !to.is_custom())
    }

    /// Links two agents, or takes the link away. An agent never asks itself.
    pub fn set(&mut self, from: AgentRole, to: AgentRole, on: bool) {
        let link = AskLink { from, to };
        self.links.retain(|l| *l != link);
        if on && from != to {
            self.links.push(link);
        }
    }

    /// Whom of `agents` an agent may ask.
    pub fn targets(&self, from: AgentRole, agents: &[AgentRole]) -> Vec<AgentRole> {
        agents.iter().copied().filter(|to| self.allows(from, *to)).collect()
    }

    /// Fits the links to `own`, all of the user's agents there are: the old switch for them
    /// becomes links, and links of agents that are gone go. Returns whether that changed it.
    pub fn settle(&mut self, own: &[AgentRole]) -> bool {
        let before = self.clone();
        if std::mem::take(&mut self.own_agents) {
            for from in own {
                for to in AgentRole::BUILT_IN {
                    self.set(*from, to, true);
                }
            }
        }
        let there = |r: AgentRole| !r.is_custom() || own.contains(&r);
        self.links.retain(|l| there(l.from) && there(l.to));
        *self != before
    }
}

/// What TaskTrail does when an agent's CLI hits its usage limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AtLimit {
    #[default]
    Ask,
    Switch,
    Wait,
}

impl AtLimit {
    pub const KEYS: [&'static str; 3] = ["ask", "switch", "wait"];
}

/// Whether Reviewers testing in Claude in Chrome wait for each other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserTurns {
    #[default]
    Together,
    /// Those whose apps are on one domain do: they would share its login.
    SameDomain,
    OneByOne,
}

impl BrowserTurns {
    pub const KEYS: [&'static str; 3] = ["together", "same_domain", "one_by_one"];
}

/// How the Worker's first start on a card begins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerStart {
    /// On the Planner's conversation, when it can.
    Always,
    /// In a conversation of its own, with the brief.
    Never,
    /// On the Planner's when that is worth it: same model, the plan as it was written, and
    /// a context within `continue_below`.
    Adaptive,
}

impl WorkerStart {
    pub const KEYS: [&'static str; 3] = ["always", "never", "adaptive"];
}

impl Default for AgentLimits {
    fn default() -> Self {
        AgentLimits { max_workers: 3, browser_turns: BrowserTurns::Together, codex_sandbox: false, resume_after_restart: true, worker_start: Some(WorkerStart::Always), worker_continues_planner: true, continue_below: 100_000, at_limit: AtLimit::Ask, back_after_reset: false, open_on_start: false }
    }
}

impl AgentLimits {
    pub fn worker_start(&self) -> WorkerStart {
        self.worker_start.unwrap_or(if self.worker_continues_planner { WorkerStart::Always } else { WorkerStart::Never })
    }

    /// Both forms of the Worker's start say the same, for this version and older ones.
    pub fn settle(&mut self) {
        let start = self.worker_start();
        self.worker_start = Some(start);
        self.worker_continues_planner = start != WorkerStart::Never;
    }

    /// The limit, if there is one.
    pub fn limit(&self) -> Option<usize> {
        (self.max_workers > 0).then_some(self.max_workers as usize)
    }
}

/// Windows notifications, by what they are about. None is shown for a session the user
/// is looking at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotificationSettings {
    /// An agent asks a question or wants permission.
    pub needs_you: bool,
    /// The Worker said it is done; the checks passed.
    pub finished: bool,
    /// An agent didn't start, went quiet, or failed; the checks failed.
    pub problems: bool,
}

impl Default for NotificationSettings {
    fn default() -> Self {
        NotificationSettings { needs_you: true, finished: true, problems: true }
    }
}

/// A named prompt template, for stories, issues or both.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptTemplate {
    pub name: String,
    pub text: String,
    /// Older saved briefs are for any card.
    #[serde(default)]
    pub kind: TemplateKind,
}

/// Which cards a template is for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TemplateKind {
    #[default]
    Any,
    Story,
    Issue,
}

impl TemplateKind {
    pub const ALL: [TemplateKind; 3] = [TemplateKind::Story, TemplateKind::Issue, TemplateKind::Any];

    pub fn label(self) -> &'static str {
        match self {
            TemplateKind::Any => "stories and issues",
            TemplateKind::Story => "stories",
            TemplateKind::Issue => "issues",
        }
    }

    /// The kind for a card: stories are tasks.
    pub fn of(kind: TaskKind) -> TemplateKind {
        match kind {
            TaskKind::Task => TemplateKind::Story,
            TaskKind::Issue => TemplateKind::Issue,
        }
    }

    pub fn fits(self, card: TaskKind) -> bool {
        self == TemplateKind::Any || self == TemplateKind::of(card)
    }
}

/// Default model per agent role (PLAN.md, Step 9). Any name `claude --model` accepts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Models {
    pub fetcher: String,
    pub planner: String,
    pub worker: String,
    pub reviewer: String,
    pub resolver: String,
}

impl Default for Models {
    fn default() -> Self {
        Models { fetcher: "haiku".into(), planner: "opus".into(), worker: "sonnet".into(), reviewer: "sonnet".into(), resolver: "opus".into() }
    }
}

/// A provider's default model per card agent role; empty means the CLI's own default
/// (its own config), so nothing has to be known to start.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderModels {
    pub planner: String,
    pub worker: String,
    pub reviewer: String,
}

/// Port layout for groups that don't set their own (PLAN.md, Step 10).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PortDefaults {
    pub base: u32,
    /// Ports a group spans; the number of blocks follows from it.
    pub span: u32,
}

impl Default for PortDefaults {
    fn default() -> Self {
        PortDefaults { base: 20000, span: 10000 }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Integrations {
    /// vivasync, part of the VivaOS adapter (mirroring comes with the adapter).
    pub vivasync: bool,
    /// vivasync's `config.json`; empty means `%USERPROFILE%\.claude\vivaos\config.json`.
    pub vivasync_config: Option<String>,
    /// VivaOS calls go to the vivaos bridge directly, without a Claude run (PLAN-30.md,
    /// 30.1b); a call the bridge can't do still goes through Claude. Off: always Claude.
    pub vivaos_bridge: bool,
}

impl Default for Integrations {
    fn default() -> Self {
        Integrations { vivasync: false, vivasync_config: None, vivaos_bridge: true }
    }
}

impl Default for GlobalSettings {
    fn default() -> Self {
        GlobalSettings {
            capabilities: Default::default(),
            provider: Provider::default(),
            models: Models::default(),
            opencode: ProviderModels::default(),
            codex: ProviderModels::default(),
            editor: "code -n {path}".into(),
            ports: PortDefaults::default(),
            port_registry: None,
            integrations: Integrations::default(),
            templates: Vec::new(),
            default_story: None,
            default_issue: None,
            notifications: NotificationSettings::default(),
            ask: AskSettings::default(),
            agents: AgentLimits::default(),
            git: GitSettings::default(),
            data_folder: None,
            copy_on_select: false,
            deps: GlobalDeps::default(),
            delete: GlobalDelete::default(),
        }
    }
}

/// Why a model name can't be passed to a CLI (`--model`, `-m`, opencode's config), if it
/// can't: names like `opus`, `claude-opus-4-1` or `openai/gpt-5` have no spaces.
pub fn model_problem(model: &str) -> Option<String> {
    let m = model.trim();
    if m.chars().any(char::is_whitespace) {
        return Some(format!("\"{}\" isn't a model name (a name has no spaces, like opus or openai/gpt-5)", m.chars().take(40).collect::<String>()));
    }
    if m.len() > 100 {
        return Some("that model name is too long".into());
    }
    None
}

impl GlobalSettings {
    /// The default model of a provider's role; `None`: the CLI's own default.
    pub fn default_model(&self, provider: Provider, role: AgentRole) -> Option<String> {
        let m = match (provider, role) {
            (Provider::Claude, AgentRole::Planner) => &self.models.planner,
            (Provider::Claude, AgentRole::Worker) => &self.models.worker,
            (Provider::Claude, AgentRole::Reviewer | AgentRole::Custom(_)) => &self.models.reviewer,
            (Provider::Opencode, AgentRole::Planner) => &self.opencode.planner,
            (Provider::Opencode, AgentRole::Worker) => &self.opencode.worker,
            (Provider::Opencode, AgentRole::Reviewer | AgentRole::Custom(_)) => &self.opencode.reviewer,
            (Provider::Codex, AgentRole::Planner) => &self.codex.planner,
            (Provider::Codex, AgentRole::Worker) => &self.codex.worker,
            (Provider::Codex, AgentRole::Reviewer | AgentRole::Custom(_)) => &self.codex.reviewer,
        };
        Some(m.trim().to_string()).filter(|m| !m.is_empty())
    }

    /// Where a provider's default model for a role is kept.
    pub fn default_model_mut(&mut self, provider: Provider, role: AgentRole) -> &mut String {
        match (provider, role) {
            (Provider::Claude, AgentRole::Planner) => &mut self.models.planner,
            (Provider::Claude, AgentRole::Worker) => &mut self.models.worker,
            (Provider::Claude, AgentRole::Reviewer | AgentRole::Custom(_)) => &mut self.models.reviewer,
            (Provider::Opencode, AgentRole::Planner) => &mut self.opencode.planner,
            (Provider::Opencode, AgentRole::Worker) => &mut self.opencode.worker,
            (Provider::Opencode, AgentRole::Reviewer | AgentRole::Custom(_)) => &mut self.opencode.reviewer,
            (Provider::Codex, AgentRole::Planner) => &mut self.codex.planner,
            (Provider::Codex, AgentRole::Worker) => &mut self.codex.worker,
            (Provider::Codex, AgentRole::Reviewer | AgentRole::Custom(_)) => &mut self.codex.reviewer,
        }
    }

    /// A template by name.
    pub fn template(&self, name: &str) -> Option<&PromptTemplate> {
        self.templates.iter().find(|t| t.name == name)
    }

    /// The default template's name for a kind of card. Issues without their own default
    /// take the story default when it is for any card (as the one default brief was).
    pub fn default_template(&self, kind: TaskKind) -> Option<&str> {
        let name = match kind {
            TaskKind::Task => self.default_story.as_deref(),
            TaskKind::Issue => self.default_issue.as_deref().or_else(|| {
                self.default_story.as_deref().filter(|n| self.template(n).is_some_and(|t| t.kind == TemplateKind::Any))
            }),
        }?;
        self.template(name).map(|t| t.name.as_str())
    }

    /// The templates offered for a kind of card.
    pub fn templates_for(&self, kind: TaskKind) -> Vec<&PromptTemplate> {
        self.templates.iter().filter(|t| t.kind.fits(kind)).collect()
    }

    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        for (role, m) in [
            ("fetcher", &self.models.fetcher),
            ("planner", &self.models.planner),
            ("worker", &self.models.worker),
            ("resolver", &self.models.resolver),
        ] {
            if m.trim().is_empty() {
                out.push(format!("the {role} model can't be empty"));
            } else if let Some(why) = model_problem(m) {
                out.push(format!("the {role} model: {why}"));
            }
        }
        for (name, m) in [("opencode", &self.opencode), ("Codex", &self.codex)] {
            for (role, model) in [("planner", &m.planner), ("worker", &m.worker)] {
                if let Some(why) = model_problem(model) {
                    out.push(format!("the {name} {role} model: {why}"));
                }
            }
        }
        let mut names = std::collections::HashSet::new();
        for b in &self.templates {
            if b.name.trim().is_empty() {
                out.push("a prompt template needs a name".into());
            } else if !names.insert(b.name.trim().to_lowercase()) {
                out.push(format!("two prompt templates are named \"{}\"", b.name));
            }
        }
        if !self.editor.contains("{path}") {
            out.push("the editor command needs {path}".into());
        }
        if self.ports.base < 1024 || self.ports.base as u64 + self.ports.span as u64 > 65_536 || self.ports.span < 10 {
            out.push("default ports must stay between 1024 and 65535, spanning at least 10".into());
        }
        out.extend(self.capabilities.problems());
        if self.agents.max_workers > 50 {
            out.push("at most 50 agents at once (0 means no limit)".into());
        }
        if self.git.fetch_minutes > 1440 {
            out.push("fetch at most once a day (1440 minutes; 0 means never)".into());
        }
        out
    }

    /// Where the port block registry is (`TASKTRAIL_PORT_REGISTRY` wins, for tests).
    pub fn port_registry_path(&self) -> Option<std::path::PathBuf> {
        if let Ok(p) = std::env::var("TASKTRAIL_PORT_REGISTRY") {
            return Some(p.into());
        }
        match &self.port_registry {
            Some(p) if !p.trim().is_empty() => Some(p.into()),
            _ => std::env::var_os("APPDATA").map(|a| std::path::PathBuf::from(a).join("worktrunk").join("port-blocks.txt")),
        }
    }

    /// Where vivasync's config is.
    pub fn vivasync_config_path(&self) -> Option<std::path::PathBuf> {
        if let Ok(p) = std::env::var("TASKTRAIL_VIVASYNC_CONFIG") {
            return Some(p.into());
        }
        match &self.integrations.vivasync_config {
            Some(p) if !p.trim().is_empty() => Some(p.into()),
            _ => std::env::var_os("USERPROFILE")
                .or_else(|| std::env::var_os("HOME"))
                .map(|h| std::path::PathBuf::from(h).join(".claude").join("vivaos").join("config.json")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pasted_address_gives_its_subdomain() {
        let mut s = ProjectSettings::default();
        s.local_hosts.push("*.fin*dev.com".into());
        s.domain.pattern = Some("fin{env}dev.com".into());
        s.domain.overrides.insert("dev".into(), "financfydev.com".into());
        let sub = |v: &str| {
            let mut s = s.clone();
            s.domain.subdomain = Some(v.into());
            (s.subdomain(), s.problems())
        };
        for v in ["invoice", " Invoice ", "http://invoice.finstylentdev.com:3000/login", "invoice.financfydev.com", "https://invoice.finpathaodev.com"] {
            assert_eq!(sub(v), (Some("invoice".into()), vec![]), "{v}");
        }
        assert_eq!(sub("a.b").0.as_deref(), Some("a.b"), "a dotted name of its own stays");
        let (got, problems) = sub("http://finstylentdev.com:3000");
        assert_eq!(got.as_deref(), Some(""));
        assert!(problems[0].contains("the domain itself"), "{problems:?}");
        assert!(!sub("in voice").1.is_empty());
        let mut t = s.clone();
        t.domain.subdomain = Some("http://invoice.finstylentdev.com:3000".into());
        t.tidy();
        assert_eq!(t.domain.subdomain.as_deref(), Some("invoice"));
    }

    #[test]
    fn missing_keys_take_defaults() {
        let s: ProjectSettings = serde_json::from_str(r#"{"setup":{"provider":"worktrunk"},"merge":{}}"#).unwrap();
        assert_eq!(s.setup.provider, SetupProvider::Worktrunk);
        assert_eq!(s.env.file, ".env.local.{env}");
        assert!(s.merge.run_hooks && s.ports.enabled);
        assert!(s.problems().is_empty());
        let g: GlobalSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(g, GlobalSettings::default());
        assert!(g.problems().is_empty());
    }

    #[test]
    fn provider_defaults() {
        // Older config.json files have no provider: Claude, as before.
        let g: GlobalSettings = serde_json::from_str(r#"{"models":{"worker":"opus"}}"#).unwrap();
        assert_eq!(g.provider, Provider::Claude);
        assert_eq!(g.default_model(Provider::Claude, AgentRole::Worker).as_deref(), Some("opus"));
        // Empty: the CLI's own default, so no model flag.
        assert_eq!(g.default_model(Provider::Opencode, AgentRole::Worker), None);
        let g: GlobalSettings = serde_json::from_str(r#"{"provider":"codex","codex":{"planner":" gpt-x "}}"#).unwrap();
        assert_eq!((g.provider, g.default_model(Provider::Codex, AgentRole::Planner).as_deref()), (Provider::Codex, Some("gpt-x")));
    }

    #[test]
    fn old_briefs_become_templates_with_defaults_per_kind() {
        // The saved briefs and the one default brief of older config.json files.
        let g: GlobalSettings = serde_json::from_str(r#"{"briefs":[{"name":"Careful","text":"Read the tests."}],"default_brief":"Careful"}"#).unwrap();
        assert_eq!(g.templates[0].kind, TemplateKind::Any);
        assert_eq!(g.default_template(TaskKind::Task), Some("Careful"));
        assert_eq!(g.default_template(TaskKind::Issue), Some("Careful"), "a template for any card is the issues' default too");
        let mut g = g;
        g.templates.push(PromptTemplate { name: "Bug".into(), text: "Reproduce first.".into(), kind: TemplateKind::Issue });
        g.default_issue = Some("Bug".into());
        assert_eq!(g.default_template(TaskKind::Issue), Some("Bug"));
        assert_eq!(g.templates_for(TaskKind::Task).len(), 1, "an issue template isn't offered for stories");
        g.default_story = Some("Gone".into());
        assert_eq!(g.default_template(TaskKind::Task), None, "a removed template is no default");
    }

    #[test]
    fn three_workers_at_once_unless_set() {
        let g: GlobalSettings = serde_json::from_str("{}").unwrap();
        assert_eq!((g.agents.max_workers, g.agents.limit()), (3, Some(3)), "older config.json files get the default");
        let g: GlobalSettings = serde_json::from_str(r#"{"agents":{"max_workers":0}}"#).unwrap();
        assert_eq!(g.agents.limit(), None, "0: no limit");
        let g: GlobalSettings = serde_json::from_str(r#"{"agents":{"max_browser":1}}"#).unwrap();
        assert_eq!(g.agents.browser_turns, BrowserTurns::Together, "the old default of 1, saved in every config.json, doesn't count any more");
        let g: GlobalSettings = serde_json::from_str(r#"{"agents":{"max_workers":80}}"#).unwrap();
        assert_eq!(g.problems().len(), 1);
    }

    #[test]
    fn one_agent_at_a_time_per_worktree_unless_set() {
        let s: ProjectSettings = serde_json::from_str("{}").unwrap();
        assert_eq!((s.worktree_agents, s.worktree_limit()), (1, Some(1)), "older project.json files run them one by one");
        let s: ProjectSettings = serde_json::from_str(r#"{"worktree_agents":0}"#).unwrap();
        assert_eq!(s.worktree_limit(), None, "0: all at once");
        let s: ProjectSettings = serde_json::from_str(r#"{"worktree_agents":2}"#).unwrap();
        assert_eq!(s.worktree_limit(), Some(2));
        let s: ProjectSettings = serde_json::from_str(r#"{"worktree_agents":80}"#).unwrap();
        assert_eq!(s.problems().len(), 1);
    }

    #[test]
    fn agents_ask_only_whom_the_user_linked() {
        use AgentRole::{Planner, Reviewer, Worker};
        let (own, docs) = (AgentRole::custom("security"), AgentRole::custom("docs"));
        let all = [Planner, Worker, Reviewer, own, docs];
        let mut s = AskSettings::default();
        assert!(all.iter().all(|r| s.targets(*r, &all).is_empty()), "off until turned on");
        s.set(Worker, Reviewer, true);
        s.set(Worker, own, true);
        s.set(own, docs, true);
        s.set(own, own, true);
        assert_eq!(s.targets(Worker, &all), [Reviewer, own]);
        assert_eq!(s.targets(own, &all), [docs], "two of the user's own, and never itself");
        assert!(!s.allows(Reviewer, Worker) && !s.allows(own, Worker), "one direction only");
        let text = serde_json::to_string(&s).unwrap();
        assert!(text.contains("\"worker > reviewer\""), "{text}");
        assert_eq!(serde_json::from_str::<AskSettings>(&text).unwrap(), s);
        assert!(serde_json::from_str::<AskSettings>(r#"{"links":["worker"]}"#).is_err());
        // An agent that is gone takes its links with it.
        assert!(s.settle(&[docs]));
        assert_eq!(s.links, [AskLink { from: Worker, to: Reviewer }]);
        s.set(Worker, Reviewer, false);
        assert!(s.links.is_empty());
    }

    #[test]
    fn the_switches_from_before_links_become_links() {
        use AgentRole::{Planner, Reviewer, Worker};
        let mut s: AskSettings = serde_json::from_str(r#"{"worker_reviewer":true,"reviewer_worker":false,"own_agents":true,"per_run":1}"#).unwrap();
        let own = AgentRole::custom("security");
        assert!(s.allows(Worker, Reviewer) && !s.allows(Reviewer, Worker) && s.per_run == 1);
        assert!(s.allows(own, Planner), "also before the daemon wrote it out");
        assert!(s.settle(&[own]) && !s.own_agents);
        assert_eq!(s.targets(own, &AgentRole::BUILT_IN), [Planner, Worker, Reviewer]);
        assert!(!s.allows(AgentRole::custom("later"), Planner), "a new agent starts with nobody");
        assert!(!s.settle(&[own]));
    }

    #[test]
    fn environment_names_must_fit_a_branch_name() {
        let with = |names: &[&str]| {
            let mut s = ProjectSettings::default();
            s.env.names = names.iter().map(|n| n.to_string()).collect();
            s.problems()
        };
        assert!(with(&["staging", "pathao-2", "v1.2", "my_env"]).is_empty());
        assert_eq!(with(&["a b", "a/b", "a@b", "", ".x", "a..b"]).len(), 6);
    }

    #[test]
    fn problems_are_reported() {
        let mut s = ProjectSettings::default();
        s.setup.provider = SetupProvider::Script;
        s.dev.command = Some("yarn dev".into());
        s.commit.tag = "x".into();
        assert_eq!(s.problems().len(), 3);
    }
}

//! Agent rules (PLAN.md, section 23): each card agent's job, and the permissions TaskTrail
//! enforces on it. Permissions never go into a prompt: the agent CLI asks TaskTrail before
//! every tool call (`tasktrail hook` on `PreToolUse`), and a call that breaks a rule is
//! refused with the rule's message, so the agent only hears a rule when it breaks it.
//!
//! The rules live in `rules.toml`: one for all projects in the data folder, and an optional
//! one per project. A project's rules add to the global ones; a project rule with the same
//! name replaces the global rule (or turns it off with `off = true`), and a project's job
//! replaces the global job.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::model::{AgentRole, Board};
pub use crate::permissions::{GitLevel, Permissions, ReadLevel, Resolved, ShellLevel, WriteLevel};

/// What a rule looks at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleKind {
    /// Whole tools, by name (`Bash`, `WebFetch`, `mcp__github__*`).
    Tool,
    /// Files the agent reads.
    Read,
    /// Files the agent writes, with its edit tools or a shell redirection (`> file`).
    Write,
    /// Shell commands, each part of a command line on its own.
    Shell,
    /// git commands, from the subcommand on (`push origin main`).
    Git,
}

impl RuleKind {
    pub const ALL: [RuleKind; 5] = [RuleKind::Write, RuleKind::Shell, RuleKind::Git, RuleKind::Read, RuleKind::Tool];
    pub const KEYS: [&'static str; 5] = ["write", "shell", "git", "read", "tool"];

    pub fn key(self) -> &'static str {
        match self {
            RuleKind::Tool => "tool",
            RuleKind::Read => "read",
            RuleKind::Write => "write",
            RuleKind::Shell => "shell",
            RuleKind::Git => "git",
        }
    }

    pub fn from_key(key: &str) -> Option<RuleKind> {
        RuleKind::ALL.into_iter().find(|k| k.key() == key)
    }

    /// Patterns of this kind are paths.
    pub fn is_path(self) -> bool {
        matches!(self, RuleKind::Read | RuleKind::Write)
    }

    /// What its patterns are, for the board.
    pub fn about(self) -> &'static str {
        match self {
            RuleKind::Tool => "tool names, e.g. WebFetch or mcp__*",
            RuleKind::Read => "files it may not read, e.g. **/.env",
            RuleKind::Write => "files it writes, e.g. {worktree}/**",
            RuleKind::Shell => "commands, e.g. npm test * or rm -rf *",
            RuleKind::Git => "git subcommands, e.g. push * or reset --hard *",
        }
    }
}

/// One permission.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    /// Shown when it blocks; a project rule with the same name replaces this one.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    pub kind: RuleKind,
    /// Always blocked.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny: Vec<String>,
    /// When set, anything that matches none of these is blocked.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub only: Vec<String>,
    /// What the agent is told when the rule blocks it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub message: String,
    /// In a project's file: turns off the global rule with the same name.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub off: bool,
}

impl Rule {
    pub fn new(kind: RuleKind) -> Rule {
        Rule { name: String::new(), kind, deny: vec![], only: vec![], message: String::new(), off: false }
    }

    /// The name to show: its own, else its kind.
    pub fn label(&self) -> String {
        if self.name.trim().is_empty() {
            format!("{} rule", self.kind.key())
        } else {
            self.name.trim().to_string()
        }
    }
}

/// One agent's job and permissions.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RoleRules {
    /// What the agent should do, in the user's words; it goes into the first prompt.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub job: String,
    /// The basic permissions, as choices (PLAN.md, section 25); TaskTrail makes them into
    /// rules. `rules` are the ones written by hand (the board's "advanced rules").
    #[serde(skip_serializing_if = "Permissions::is_empty")]
    pub permissions: Permissions,
    #[serde(rename = "rule", skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<Rule>,
    /// Where the agent may move its card (PLAN.md, 23.4); `None`: the defaults (or, in a
    /// project's file, the global setting).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub moves: Option<Moves>,
}

impl RoleRules {
    /// The agent's moves: its own setting, else the defaults for its role.
    pub fn moves(&self, role: RulesRole) -> Moves {
        self.moves.clone().unwrap_or_else(|| Moves::default_for(role))
    }
}

/// What a board's agent does with cards (PLAN.md, 23.1 and 23.4): whether it may move the
/// card on to the next board, the earlier boards it may send it back to, and whether a card
/// arriving on the board starts the agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Moves {
    /// `tasktrail agent done` moves the card on (Planning → Work in Progress, Work in
    /// Progress → Review). Off: the card stays and waits for the user.
    #[serde(default)]
    pub next: bool,
    /// Earlier boards (`planning`, `wip`, `review`) `tasktrail agent send-back` may use.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub back: Vec<String>,
    #[serde(default)]
    pub on_arrival: Arrival,
    /// When an agent sends a card back here (the Reviewer to Work in Progress): "start"
    /// (the default) starts this board's agent with the findings, whatever `on_arrival`
    /// says; "wait" waits for `c` (PLAN-29, 29.9).
    #[serde(default = "Arrival::start", skip_serializing_if = "Arrival::is_start")]
    pub on_send_back: Arrival,
}

/// What a board does when a card arrives on it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Arrival {
    /// Starts its agent by itself.
    Start,
    /// Waits for the user to start it (`c`).
    #[default]
    Wait,
}

impl Arrival {
    fn start() -> Arrival {
        Arrival::Start
    }

    fn is_start(&self) -> bool {
        *self == Arrival::Start
    }

    pub fn key(self) -> &'static str {
        match self {
            Arrival::Start => "start",
            Arrival::Wait => "wait",
        }
    }
}

impl Moves {
    /// The defaults: every agent moves its card on; the Reviewer may send it back to Work
    /// in Progress; Planning waits for the user, the other boards start their agent.
    pub fn default_for(role: RulesRole) -> Moves {
        match role {
            RulesRole::Planner => Moves { next: true, back: vec![], on_arrival: Arrival::Wait, on_send_back: Arrival::Start },
            RulesRole::Worker => Moves { next: true, back: vec![], on_arrival: Arrival::Start, on_send_back: Arrival::Start },
            RulesRole::Reviewer | RulesRole::Custom(_) => Moves { next: true, back: vec!["wip".into()], on_arrival: Arrival::Start, on_send_back: Arrival::Start },
        }
    }

    /// One line for the board and `tasktrail team`: `on: yes · back: wip · on arrival: start`.
    pub fn line(&self) -> String {
        let back = if self.back.is_empty() { "none".to_string() } else { self.back.join(", ") };
        format!(
            "moves on: {} · sends back to: {back} · on arrival: {}",
            if self.next { "yes" } else { "no" },
            match self.on_arrival {
                Arrival::Start => "starts by itself",
                Arrival::Wait => "waits for the user",
            }
        )
    }
}

/// Which agent a section of `rules.toml` is for: TaskTrail's own three, or one of the
/// user's (`[[agent]]`).
pub type RulesRole = AgentRole;

/// An agent the user added, with a board of its own (PLAN.md, 23.7 phase 6).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "AgentEntry", into = "AgentEntry")]
pub struct CustomAgent {
    /// What it is called; also its board's id (`agent:<name>`), so keep it once cards use it.
    pub name: String,
    /// The board's name; empty: the agent's name.
    pub column: String,
    /// `wip`: its board comes after Work in Progress (it checks the Worker's turn before
    /// the Reviewer); `review` (the default): after Review, before Ready to merge.
    pub after: String,
    /// In a project's file: this project goes without the agent from the file for all projects.
    pub off: bool,
    pub rules: RoleRules,
}

/// `[[agent]]` as written in the file (unknown keys are refused, as elsewhere).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentEntry {
    name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    column: String,
    #[serde(default = "after_review", skip_serializing_if = "is_after_review")]
    after: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    off: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    job: String,
    #[serde(default, skip_serializing_if = "Permissions::is_empty")]
    permissions: Permissions,
    #[serde(default, rename = "rule", skip_serializing_if = "Vec::is_empty")]
    rules: Vec<Rule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    moves: Option<Moves>,
}

impl From<AgentEntry> for CustomAgent {
    fn from(e: AgentEntry) -> CustomAgent {
        CustomAgent { name: e.name, column: e.column, after: e.after, off: e.off, rules: RoleRules { job: e.job, permissions: e.permissions, rules: e.rules, moves: e.moves } }
    }
}

impl From<CustomAgent> for AgentEntry {
    fn from(a: CustomAgent) -> AgentEntry {
        AgentEntry { name: a.name, column: a.column, after: a.after, off: a.off, job: a.rules.job, permissions: a.rules.permissions, rules: a.rules.rules, moves: a.rules.moves }
    }
}

fn after_review() -> String {
    "review".into()
}

fn is_after_review(after: &String) -> bool {
    after == "review"
}

impl CustomAgent {
    /// A new agent with permissions to start from: it reads, runs read and test commands,
    /// uses git to read, and writes only to the temp folder (its findings go back with
    /// send-back).
    pub fn new(name: &str, after: &str) -> CustomAgent {
        CustomAgent {
            name: name.trim().to_string(),
            column: String::new(),
            after: if after.trim() == "wip" { "wip".into() } else { "review".into() },
            off: false,
            rules: RoleRules { permissions: Permissions::for_new_agent(), ..Default::default() },
        }
    }

    pub fn role(&self) -> AgentRole {
        AgentRole::custom(&self.name)
    }

    /// The board's name.
    pub fn column(&self) -> &str {
        if self.column.trim().is_empty() {
            self.name.trim()
        } else {
            self.column.trim()
        }
    }
}

/// A `rules.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RulesFile {
    pub planner: RoleRules,
    pub worker: RoleRules,
    pub reviewer: RoleRules,
    /// The user's own agents, each with its board (PLAN.md, 23.7 phase 6).
    #[serde(rename = "agent", skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<CustomAgent>,
}

static NO_RULES: RoleRules = RoleRules {
    job: String::new(),
    permissions: Permissions { write: None, read: None, secrets: None, shell: None, git: None, web: None },
    rules: Vec::new(),
    moves: None,
};

impl RulesFile {
    pub fn role(&self, role: RulesRole) -> &RoleRules {
        match role {
            RulesRole::Planner => &self.planner,
            RulesRole::Worker => &self.worker,
            RulesRole::Reviewer => &self.reviewer,
            RulesRole::Custom(_) => self.agent(role).map(|a| &a.rules).unwrap_or(&NO_RULES),
        }
    }

    /// The part for an agent; one of the user's agents is added to the file if it isn't there.
    pub fn role_mut(&mut self, role: RulesRole) -> &mut RoleRules {
        match role {
            RulesRole::Planner => &mut self.planner,
            RulesRole::Worker => &mut self.worker,
            RulesRole::Reviewer => &mut self.reviewer,
            RulesRole::Custom(name) => {
                let at = match self.agents.iter().position(|a| a.role() == role) {
                    Some(at) => at,
                    None => {
                        self.agents.push(CustomAgent { name: name.to_string(), after: after_review(), ..Default::default() });
                        self.agents.len() - 1
                    }
                };
                &mut self.agents[at].rules
            }
        }
    }

    /// One of the user's agents in this file.
    pub fn agent(&self, role: RulesRole) -> Option<&CustomAgent> {
        self.agents.iter().find(|a| a.role() == role)
    }

    /// The agents this file has rules for: TaskTrail's three, then the user's.
    pub fn roles(&self) -> Vec<RulesRole> {
        let mut out = AgentRole::BUILT_IN.to_vec();
        for a in &self.agents {
            if !out.contains(&a.role()) {
                out.push(a.role());
            }
        }
        out
    }

    /// The rules TaskTrail starts with.
    pub fn defaults() -> RulesFile {
        parse(DEFAULT_RULES).expect("the default rules parse")
    }

    /// What is wrong with the rules, one line each.
    pub fn problems(&self) -> Vec<String> {
        let mut out = vec![];
        let mut names: Vec<String> = vec![];
        for a in &self.agents {
            let name = a.name.trim();
            if name.is_empty() {
                out.push("an agent without a name: give it name = \"...\"".into());
                continue;
            }
            if AgentRole::from_key(name).is_some() {
                out.push(format!("agent \"{name}\": that name is TaskTrail's own agent; pick another"));
            }
            if Board::agent_id(name) == "agent:" {
                out.push(format!("agent \"{name}\": its name needs a letter or a digit"));
            }
            if names.iter().any(|n| Board::agent_id(n) == Board::agent_id(name)) {
                out.push(format!("agent \"{name}\" is there twice"));
            }
            names.push(name.to_string());
            if !["wip", "review"].contains(&a.after.trim()) {
                out.push(format!("agent \"{name}\": after is \"wip\" or \"review\", not \"{}\"", a.after));
            }
        }
        for role in self.roles() {
            for rule in &self.role(role).rules {
                let at = format!("{} rule \"{}\"", role.key(), rule.label());
                if rule.off {
                    if rule.name.trim().is_empty() {
                        out.push(format!("{at}: off needs the name of the rule it turns off"));
                    }
                    continue;
                }
                if rule.deny.is_empty() && rule.only.is_empty() {
                    out.push(format!("{at}: give deny or only patterns"));
                }
                for p in rule.deny.iter().chain(&rule.only) {
                    if p.trim().is_empty() {
                        out.push(format!("{at}: an empty pattern"));
                    }
                    if let Some(bad) = unknown_placeholder(p) {
                        out.push(format!("{at}: unknown placeholder {{{bad}}} in \"{p}\""));
                    }
                }
                if let Some(bad) = unknown_placeholder(&rule.message) {
                    out.push(format!("{at}: unknown placeholder {{{bad}}} in its message"));
                }
            }
            if let Some(m) = &self.role(role).moves {
                if m.back.iter().any(|b| b.trim().is_empty()) {
                    out.push(format!("{} moves: an empty board in back", role.key()));
                }
            }
        }
        out
    }

    /// Rules written out by hand that are exactly what a permission makes become that
    /// permission (files from before section 25, or edited by hand).
    pub fn recognize(&mut self) {
        for role in self.roles() {
            let r = self.role_mut(role);
            crate::permissions::recognize(role, &mut r.permissions, &mut r.rules);
        }
    }

    /// The file's text: the header, then the rules.
    pub fn to_toml(&self) -> Result<String> {
        let body = toml::to_string_pretty(self).context("writing the rules")?;
        Ok(format!("{HEADER}\n{body}"))
    }
}

/// Reads a `rules.toml`'s text.
pub fn parse(text: &str) -> Result<RulesFile> {
    let mut rules: RulesFile = toml::from_str(text).map_err(|e| anyhow::anyhow!("{}", e.to_string().trim()))?;
    rules.recognize();
    Ok(rules)
}

/// The global rules file (`data\rules.toml`).
pub fn global_path(data_dir: &Path) -> PathBuf {
    data_dir.join("rules.toml")
}

/// A project's rules file (`data\projects\<id>\rules.toml`).
pub fn project_path(data_dir: &Path, project: &str) -> PathBuf {
    data_dir.join("projects").join(project).join("rules.toml")
}

/// Reads a rules file; `None` when there is none.
pub fn read(path: &Path) -> Result<Option<RulesFile>> {
    match std::fs::read_to_string(path) {
        Ok(text) => parse(&text).with_context(|| format!("{}", path.display())).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// Reads the global rules, writing the defaults first when there is no file yet.
pub fn read_global(data_dir: &Path) -> Result<RulesFile> {
    let path = global_path(data_dir);
    if let Some(rules) = read(&path)? {
        return Ok(rules);
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    crate::store::write_atomic(&path, DEFAULT_RULES.as_bytes())?;
    Ok(RulesFile::defaults())
}

/// Writes a rules file (the board's editor); checks it first.
pub fn write(path: &Path, rules: &RulesFile) -> Result<()> {
    let problems = rules.problems();
    if !problems.is_empty() {
        anyhow::bail!("{}", problems.join("; "));
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    crate::store::write_atomic(path, rules.to_toml()?.as_bytes())
}

/// The rules an agent works under: the global ones, then the project's.
pub fn merge(global: &RulesFile, project: Option<&RulesFile>, role: RulesRole) -> RoleRules {
    // A project that turned one of the global agents off has no rules for it.
    let mut out = if global.agent(role).is_some_and(|a| a.off) { RoleRules::default() } else { global.role(role).clone() };
    let Some(project) = project else {
        out.rules.retain(|r| !r.off);
        return with_permissions(out, role, &[]);
    };
    let own = project.role(role);
    out.permissions = own.permissions.over(&out.permissions);
    if !own.job.trim().is_empty() {
        out.job = own.job.clone();
    }
    if own.moves.is_some() {
        out.moves = own.moves.clone();
    }
    for rule in &own.rules {
        let name = rule.name.trim();
        if !name.is_empty() {
            if let Some(at) = out.rules.iter().position(|r| r.name.trim().eq_ignore_ascii_case(name)) {
                out.rules[at] = rule.clone();
                continue;
            }
        }
        out.rules.push(rule.clone());
    }
    // A rule turned off by name may be one the permissions make.
    let off: Vec<String> = own.rules.iter().filter(|r| r.off).map(|r| r.name.trim().to_lowercase()).collect();
    out.rules.retain(|r| !r.off);
    with_permissions(out, role, &off)
}

/// The rules the permissions make go first; a rule written by hand with the same name
/// takes its place.
fn with_permissions(mut out: RoleRules, role: RulesRole, off: &[String]) -> RoleRules {
    let mut rules: Vec<Rule> = crate::permissions::generated(role, &out.permissions.resolve())
        .into_iter()
        .filter(|g| !off.contains(&g.name.trim().to_lowercase()))
        .filter(|g| !out.rules.iter().any(|r| r.name.trim().eq_ignore_ascii_case(g.name.trim())))
        .collect();
    rules.append(&mut out.rules);
    out.rules = rules;
    out
}

/// The user's agents for a project, in order: those for all projects (unless the project
/// turns one off), then the project's own. A project's entry may change a global agent's
/// board name or place.
pub fn agents(global: &RulesFile, project: Option<&RulesFile>) -> Vec<CustomAgent> {
    let mut out: Vec<CustomAgent> = global.agents.iter().filter(|a| !a.off && !a.name.trim().is_empty()).cloned().collect();
    for own in project.map(|p| p.agents.as_slice()).unwrap_or_default() {
        match out.iter().position(|a| a.role() == own.role()) {
            Some(at) if own.off => {
                out.remove(at);
            }
            Some(at) => {
                if !own.column.trim().is_empty() {
                    out[at].column = own.column.clone();
                }
                out[at].after = own.after.clone();
            }
            None if !own.off && !own.name.trim().is_empty() => out.push(own.clone()),
            None => {}
        }
    }
    for a in &mut out {
        let role = a.role();
        a.rules = merge(global, project, role);
    }
    out
}

/// Loads and merges an agent's rules from the files.
pub fn load(global: &Path, project: Option<&Path>, role: RulesRole) -> Result<RoleRules> {
    let g = match read(global)? {
        Some(g) => g,
        None => RulesFile::defaults(),
    };
    let p = match project {
        Some(path) => read(path)?,
        None => None,
    };
    let problems: Vec<String> = g.problems().into_iter().chain(p.iter().flat_map(|p| p.problems())).collect();
    if !problems.is_empty() {
        anyhow::bail!("{}", problems.join("; "));
    }
    Ok(merge(&g, p.as_ref(), role))
}

// --- places ------------------------------------------------------------------------------

/// What the placeholders stand for, for one agent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Places {
    /// The agent's working folder: the task's worktree (the checkout for the Planner).
    pub worktree: String,
    /// The project's checkout.
    pub repo: String,
    /// The card's folder (plan.md, story.md).
    pub card: String,
    pub temp: String,
    pub home: String,
    /// TaskTrail's own program, so `<its path> team` reads as `tasktrail team`.
    #[serde(default)]
    pub tasktrail: String,
    /// The task's own app (`host:port`, its own and its linked projects'): a fetch there
    /// passes "no web" (PLAN-29, 29.10).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub apps: Vec<String>,
}

const PLACEHOLDERS: [&str; 5] = ["worktree", "repo", "card", "temp", "home"];

fn unknown_placeholder(text: &str) -> Option<String> {
    let mut rest = text;
    while let Some(start) = rest.find('{') {
        let after = &rest[start + 1..];
        let end = after.find('}')?;
        let name = &after[..end];
        if !PLACEHOLDERS.contains(&name) {
            return Some(name.to_string());
        }
        rest = &after[end + 1..];
    }
    None
}

impl Places {
    /// The temp and home folders of this machine.
    pub fn with_machine(mut self) -> Places {
        self.temp = std::env::temp_dir().display().to_string();
        self.home = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).unwrap_or_default();
        self.tasktrail = crate::paths::sibling_exe("tasktrail").display().to_string();
        self
    }

    /// Replaces the placeholders in a text (paths with forward slashes).
    pub fn fill(&self, text: &str) -> String {
        text.replace("{worktree}", &slashes(&self.worktree))
            .replace("{repo}", &slashes(&self.repo))
            .replace("{card}", &slashes(&self.card))
            .replace("{temp}", &slashes(&self.temp))
            .replace("{home}", &slashes(&self.home))
    }
}

fn slashes(p: &str) -> String {
    p.replace('\\', "/").trim_end_matches('/').to_string()
}

// --- checking ----------------------------------------------------------------------------

/// A call one of the rules refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    /// The rule's name (or kind).
    pub rule: String,
    pub kind: RuleKind,
    /// What was refused: a tool, a path, a command.
    pub subject: String,
    /// The rule's message, placeholders filled; empty if it has none.
    pub message: String,
}

impl Block {
    /// What the agent is told.
    pub fn reason(&self, role: RulesRole) -> String {
        let what = match self.kind {
            RuleKind::Tool => format!("the tool {}", self.subject),
            RuleKind::Read => format!("reading {}", self.subject),
            RuleKind::Write => format!("writing {}", self.subject),
            RuleKind::Shell => format!("the command `{}`", self.subject),
            RuleKind::Git => format!("`git {}`", self.subject),
        };
        let head = format!("Stopped by TaskTrail: the user's rule \"{}\" for the {} doesn't allow {what}.", self.rule, role.name());
        if self.message.trim().is_empty() {
            format!("{head} Don't try another way to do the same thing; carry on with what is allowed, or tell the user what you need.")
        } else {
            format!("{head} {}", self.message.trim())
        }
    }

    /// A short line for the card's timeline.
    pub fn short(&self) -> String {
        let what = match self.kind {
            RuleKind::Git => format!("git {}", self.subject),
            RuleKind::Write => format!("write {}", self.subject),
            RuleKind::Read => format!("read {}", self.subject),
            _ => self.subject.clone(),
        };
        let what: String = what.chars().take(100).collect();
        // The choice it comes from, so the user knows where to change it (PLAN-29, 29.6).
        format!("{what}, by {}", crate::permissions::stopped_by(&self.rule))
    }
}

/// One thing a tool call does, as the rules see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    Tool(String),
    Read(String),
    Write(String),
    Shell(String),
    /// The URL a fetch or browser tool opens (its `url` or `uri`).
    Url(String),
}

/// What a hook's payload (Claude's shape; opencode's plugin and Codex send the same) asks
/// to do. Paths are as given; [`check`] makes them absolute.
pub fn calls(payload: &Value) -> Vec<Call> {
    let tool = payload["tool_name"].as_str().unwrap_or("").to_string();
    if tool.is_empty() {
        return vec![];
    }
    let input = &payload["tool_input"];
    let s = |keys: &[&str]| keys.iter().find_map(|k| input[*k].as_str().map(str::to_string)).filter(|v| !v.is_empty());
    let mut out = vec![Call::Tool(tool.clone())];
    let lower = tool.to_lowercase();
    let command = || match &input["command"] {
        Value::String(c) => Some(c.clone()),
        Value::Array(parts) => Some(parts.iter().filter_map(|p| p.as_str()).map(quote_word).collect::<Vec<_>>().join(" ")),
        _ => None,
    };
    match lower.as_str() {
        "read" | "notebookread" | "glob" | "grep" | "ls" | "list" | "view" => {
            if let Some(p) = s(&["file_path", "filePath", "notebook_path", "path"]) {
                out.push(Call::Read(p));
            }
        }
        "edit" | "write" | "multiedit" | "notebookedit" | "create" => {
            if let Some(p) = s(&["file_path", "filePath", "notebook_path", "path"]) {
                out.push(Call::Write(p));
            }
        }
        "apply_patch" | "patch" | "applypatch" => {
            let text = s(&["patchText", "patch", "input"]).or_else(command).unwrap_or_default();
            out.extend(patch_paths(&text).into_iter().map(Call::Write));
        }
        "bash" | "shell" | "powershell" | "exec_command" | "local_shell" | "terminal" => {
            if let Some(c) = command().filter(|c| !c.trim().is_empty()) {
                // Codex can hand a patch to its shell tool.
                if c.trim_start().starts_with("*** Begin Patch") || c.contains("apply_patch") && c.contains("*** Begin Patch") {
                    out.extend(patch_paths(&c).into_iter().map(Call::Write));
                } else {
                    out.push(Call::Shell(c));
                }
            }
        }
        _ => {}
    }
    if let Some(u) = s(&["url", "uri"]) {
        out.push(Call::Url(u));
    }
    out
}

/// The URL is the task's own app (`Places::apps`).
fn own_app(places: &Places, url: &str) -> bool {
    crate::urls::host_port(url).is_some_and(|hp| places.apps.iter().any(|a| a.eq_ignore_ascii_case(&hp)))
}

fn quote_word(w: &str) -> String {
    if w.is_empty() || w.contains([' ', '\t', '"', '\'']) {
        format!("'{}'", w.replace('\'', "'\\''"))
    } else {
        w.to_string()
    }
}

/// The files a patch in the apply_patch format adds, changes, moves or deletes.
fn patch_paths(text: &str) -> Vec<String> {
    const HEADS: [&str; 4] = ["*** Add File: ", "*** Update File: ", "*** Delete File: ", "*** Move to: "];
    text.lines()
        .filter_map(|l| HEADS.iter().find_map(|h| l.trim_start().strip_prefix(h)))
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect()
}

/// Checks a tool call against an agent's rules; `cwd` is where it runs (relative paths
/// start there). The first rule that refuses it wins.
pub fn check(rules: &[Rule], places: &Places, cwd: &str, payload: &Value) -> Option<Block> {
    check_calls(rules, places, cwd, &calls(payload))
}

pub fn check_calls(rules: &[Rule], places: &Places, cwd: &str, calls: &[Call]) -> Option<Block> {
    let cwd = if cwd.trim().is_empty() { places.worktree.as_str() } else { cwd };
    // Spell every call out the way the rules look at it.
    let mut subjects: Vec<(RuleKind, String)> = vec![];
    for call in calls {
        match call {
            Call::Tool(t) => subjects.push((RuleKind::Tool, t.clone())),
            Call::Read(p) => subjects.push((RuleKind::Read, absolute(p, cwd))),
            Call::Write(p) => subjects.push((RuleKind::Write, absolute(p, cwd))),
            Call::Url(_) => {}
            Call::Shell(c) => {
                for part in shell_parts(c) {
                    for w in &part.writes {
                        subjects.push((RuleKind::Write, absolute(w, cwd)));
                    }
                    let words = words(&part.text);
                    if let Some(git) = git_subcommand(&words) {
                        subjects.push((RuleKind::Git, git));
                    }
                    // TaskTrail's own agent directory and card events always run: the
                    // card's moves are checked by TaskTrail itself (PLAN.md, 23.4).
                    if is_own_command(&words, &places.tasktrail) {
                        continue;
                    }
                    if !part.text.trim().is_empty() {
                        subjects.push((RuleKind::Shell, collapse(&part.text)));
                    }
                }
            }
        }
    }
    // A fetch of the task's own app is no web access: "no web" lets it through.
    let own = calls.iter().any(|c| matches!(c, Call::Url(u) if own_app(places, u)))
        && !calls.iter().any(|c| matches!(c, Call::Url(u) if !own_app(places, u)));
    for rule in rules.iter().filter(|r| !r.off && !(own && r.name == "no web")) {
        for (kind, subject) in subjects.iter().filter(|(k, _)| *k == rule.kind) {
            let matches = |p: &String| {
                let p = places.fill(p);
                if kind.is_path() {
                    path_matches(&absolute_pattern(&p, &slashes(&places.worktree)), subject)
                } else {
                    text_matches(&p, subject)
                }
            };
            let denied = rule.deny.iter().any(matches);
            let outside = !rule.only.is_empty() && !rule.only.iter().any(matches);
            if denied || outside {
                return Some(Block { rule: rule.label(), kind: *kind, subject: subject.clone(), message: places.fill(&rule.message) });
            }
        }
    }
    None
}

/// A tool call the board's "test a call" box (and `tasktrail rules test`) describes in a
/// few words: `write src/a.rs`, `read .env`, `tool WebFetch`, or a shell command.
pub fn test_payload(call: &str) -> Value {
    let call = call.trim();
    let (head, rest) = call.split_once(char::is_whitespace).map(|(h, r)| (h, r.trim())).unwrap_or((call, ""));
    match head.to_lowercase().as_str() {
        "write" | "edit" if !rest.is_empty() => json!({ "tool_name": "Write", "tool_input": { "file_path": rest } }),
        "read" if !rest.is_empty() => json!({ "tool_name": "Read", "tool_input": { "file_path": rest } }),
        "tool" if !rest.is_empty() => json!({ "tool_name": rest, "tool_input": {} }),
        _ => json!({ "tool_name": "Bash", "tool_input": { "command": call } }),
    }
}

// --- opencode ------------------------------------------------------------------------------

/// opencode's own permission rules for an agent (its `permissions` config), so opencode
/// refuses the same tools and commands itself. Paths are left to TaskTrail's check in the
/// plugin: how opencode spells them isn't checked yet.
pub fn opencode_permissions(rules: &[Rule], places: &Places) -> Vec<Value> {
    let mut out = vec![];
    let rule = |action: &str, resource: String, effect: &str| json!({ "action": action, "resource": resource, "effect": effect });
    for r in rules.iter().filter(|r| !r.off) {
        match r.kind {
            RuleKind::Tool => {
                for p in &r.deny {
                    if let Some(action) = opencode_action(p) {
                        out.push(rule(&action, "*".into(), "deny"));
                    }
                }
            }
            RuleKind::Shell | RuleKind::Git => {
                let pre = if r.kind == RuleKind::Git { "git " } else { "" };
                if !r.only.is_empty() {
                    out.push(rule("shell", format!("{pre}*"), "deny"));
                    for p in &r.only {
                        out.push(rule("shell", format!("{pre}{}", places.fill(p)), "allow"));
                    }
                }
                for p in &r.deny {
                    out.push(rule("shell", format!("{pre}{}", places.fill(p)), "deny"));
                }
            }
            RuleKind::Read | RuleKind::Write => {}
        }
    }
    // TaskTrail's agent directory, the session context and card events always run (the last match wins in
    // opencode).
    for sub in ["team", "context", "agent"] {
        out.push(rule("shell", format!("tasktrail {sub}*"), "allow"));
        if !places.tasktrail.is_empty() {
            out.push(rule("shell", format!("{} {sub}*", slashes(&places.tasktrail)), "allow"));
        }
    }
    out
}

/// opencode's action for a tool name, when it is one plain name.
fn opencode_action(tool: &str) -> Option<String> {
    if tool.contains(['*', '?']) {
        return None;
    }
    let lower = tool.to_lowercase();
    if let Some(rest) = lower.strip_prefix("mcp__") {
        return Some(rest.replacen("__", "_", 1));
    }
    Some(
        match lower.as_str() {
            "bash" | "powershell" | "shell" => "shell",
            "edit" | "write" | "multiedit" | "notebookedit" | "patch" => "edit",
            "task" | "agent" => "subagent",
            other => other,
        }
        .to_string(),
    )
}

// --- shell commands ------------------------------------------------------------------------

/// One command of a command line, without its redirections.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellPart {
    pub text: String,
    /// Files it writes with `>` or `>>`.
    pub writes: Vec<String>,
}

/// Splits a command line into its commands: at `&&`, `||`, `;`, `|`, `&` and line breaks
/// outside quotes; `$(...)`, backticks and `( ... )` are commands of their own; a shell
/// started with a command (`bash -c "..."`, `cmd /c ...`, `powershell -Command ...`) is
/// looked into too. Best effort: a script file the agent runs isn't read.
pub fn shell_parts(line: &str) -> Vec<ShellPart> {
    let mut out = vec![];
    split_into(line, &mut out, 0);
    out
}

fn split_into(line: &str, out: &mut Vec<ShellPart>, depth: usize) {
    if depth > 6 {
        return;
    }
    let chars: Vec<char> = line.chars().collect();
    let mut cur = String::new();
    let mut i = 0;
    let (mut single, mut double) = (false, false);
    let flush = |cur: &mut String, out: &mut Vec<ShellPart>| {
        let text = std::mem::take(cur);
        if !text.trim().is_empty() {
            push_part(&text, out, depth);
        }
    };
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        if single {
            cur.push(c);
            if c == '\'' {
                single = false;
            }
            i += 1;
            continue;
        }
        match c {
            '\\' if next.is_some() && !cfg!(windows) => {
                cur.push(c);
                cur.push(next.unwrap_or_default());
                i += 2;
                continue;
            }
            '\'' if !double => single = true,
            '"' => double = !double,
            '$' if next == Some('(') => {
                // `$( ... )`: a command of its own, in quotes or not.
                let (inner, end) = until_close(&chars, i + 2);
                split_into(&inner, out, depth + 1);
                cur.push('_');
                i = end + 1;
                continue;
            }
            '`' => {
                let end = chars[i + 1..].iter().position(|c| *c == '`').map(|p| p + i + 1).unwrap_or(chars.len());
                let inner: String = chars[i + 1..end.min(chars.len())].iter().collect();
                split_into(&inner, out, depth + 1);
                cur.push('_');
                i = end + 1;
                continue;
            }
            _ if double => {}
            '(' if cur.trim().is_empty() => {
                let (inner, end) = until_close(&chars, i + 1);
                split_into(&inner, out, depth + 1);
                i = end + 1;
                continue;
            }
            ';' | '\n' | '\r' => {
                flush(&mut cur, out);
                i += 1;
                continue;
            }
            '&' | '|' => {
                // `2>&1` and `>&2` are redirections, not separators.
                if c == '&' && cur.ends_with('>') {
                    cur.push(c);
                    i += 1;
                    continue;
                }
                flush(&mut cur, out);
                i += if next == Some(c) { 2 } else { 1 };
                continue;
            }
            _ => {}
        }
        cur.push(c);
        i += 1;
    }
    flush(&mut cur, out);
}

/// The text up to the `)` that closes one opened before `start`, and where it is.
fn until_close(chars: &[char], start: usize) -> (String, usize) {
    let mut depth = 1;
    let (mut single, mut double) = (false, false);
    let mut i = start;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '\'' if !double => single = !single,
            '"' if !single => double = !double,
            '(' if !single && !double => depth += 1,
            ')' if !single && !double => {
                depth -= 1;
                if depth == 0 {
                    return (chars[start..i].iter().collect(), i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    (chars[start.min(chars.len())..].iter().collect(), chars.len())
}

/// One command: takes its redirections out, and looks into a shell it starts.
fn push_part(text: &str, out: &mut Vec<ShellPart>, depth: usize) {
    let mut ws = words(text);
    let mut writes = vec![];
    let mut kept: Vec<String> = vec![];
    let mut i = 0;
    while i < ws.len() {
        let w = &ws[i];
        let redirect = w.trim_start_matches(|c: char| c.is_ascii_digit());
        if let Some(rest) = redirect.strip_prefix(">>").or_else(|| redirect.strip_prefix('>')).filter(|_| redirect.starts_with('>')) {
            let rest = rest.trim_start_matches('|');
            let target = if rest.is_empty() {
                i += 1;
                ws.get(i).cloned().unwrap_or_default()
            } else {
                rest.to_string()
            };
            if !target.starts_with('&') && !is_null_device(&target) && !target.is_empty() {
                writes.push(target);
            }
            i += 1;
            continue;
        }
        kept.push(w.clone());
        i += 1;
    }
    // Leading `NAME=value` assignments set the environment of the command.
    while kept.first().is_some_and(|w| is_assignment(w)) {
        kept.remove(0);
    }
    if let Some(inner) = inner_shell(&kept) {
        split_into(&inner, out, depth + 1);
    }
    ws = kept;
    let text = ws.iter().map(|w| quote_word(w)).collect::<Vec<_>>().join(" ");
    out.push(ShellPart { text, writes });
}

fn is_null_device(t: &str) -> bool {
    let t = t.to_lowercase();
    matches!(t.as_str(), "/dev/null" | "nul" | "$null" | "nul:")
}

fn is_assignment(w: &str) -> bool {
    match w.split_once('=') {
        Some((name, _)) => !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !name.starts_with(|c: char| c.is_ascii_digit()),
        None => false,
    }
}

/// The command a shell is started with: `bash -c "..."`, `cmd /c ...`, `pwsh -Command ...`.
fn inner_shell(words: &[String]) -> Option<String> {
    let prog = program(words.first()?);
    let flags: &[&str] = match prog.as_str() {
        "sh" | "bash" | "zsh" | "dash" | "ksh" => &["-c", "-lc", "-ic", "-lic", "-ilc", "-cl", "-ci"],
        "cmd" => &["/c", "/k", "/s"],
        "powershell" | "pwsh" => &["-command", "-c", "-noprofile -command"],
        _ => return None,
    };
    let at = words.iter().position(|w| flags.contains(&w.to_lowercase().as_str()))?;
    let rest = &words[at + 1..];
    let rest: Vec<&String> = rest.iter().skip_while(|w| w.eq_ignore_ascii_case("/c") || w.eq_ignore_ascii_case("/s")).collect();
    if rest.is_empty() {
        return None;
    }
    Some(rest.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(" "))
}

/// A program's plain name: `C:/Git/bin/git.exe` is `git`.
fn program(word: &str) -> String {
    let base = word.rsplit(['/', '\\']).next().unwrap_or(word).to_lowercase();
    base.strip_suffix(".exe").unwrap_or(&base).to_string()
}

/// Splits a command into words as a shell would, quotes taken off.
pub fn words(text: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    let mut has = false;
    let (mut single, mut double) = (false, false);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' if !double => {
                single = !single;
                has = true;
            }
            '"' if !single => {
                double = !double;
                has = true;
            }
            '\\' if !single && !cfg!(windows) => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                    has = true;
                }
            }
            c if c.is_whitespace() && !single && !double => {
                if has || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            c => cur.push(c),
        }
    }
    if has || !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// For a git command, what follows git's own options: `git -C x --no-pager push -f` is
/// `push -f`.
pub fn git_subcommand(words: &[String]) -> Option<String> {
    if program(words.first()?) != "git" {
        return None;
    }
    let mut i = 1;
    while i < words.len() && words[i].starts_with('-') {
        let w = words[i].as_str();
        let takes_value = matches!(w, "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--exec-path" | "--config-env" | "--super-prefix");
        i += if takes_value { 2 } else { 1 };
    }
    let rest = &words[i.min(words.len())..];
    if rest.is_empty() {
        return None;
    }
    Some(rest.join(" "))
}

/// `tasktrail team …`, `context …`, `agent …` or `dev …`, by name or by TaskTrail's own path (with no
/// redirection: that is checked as a write on its own).
fn is_own_command(words: &[String], own_exe: &str) -> bool {
    let [program, sub, ..] = words else { return false };
    if !matches!(sub.as_str(), "team" | "context" | "agent" | "dev") {
        return false;
    }
    let p = slashes(program);
    let plain = p.strip_suffix(".exe").or_else(|| p.strip_suffix(".EXE")).unwrap_or(&p);
    if plain.eq_ignore_ascii_case("tasktrail") {
        return true;
    }
    let own = slashes(own_exe);
    !own.is_empty() && (p.eq_ignore_ascii_case(&own) || own.strip_suffix(".exe").is_some_and(|o| plain.eq_ignore_ascii_case(o)))
}

fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

// --- matching ------------------------------------------------------------------------------

/// A pattern for names and commands: `*` any text, `?` one character, case ignored, the
/// whole text must match; `git push *` also matches `git push`.
pub fn text_matches(pattern: &str, subject: &str) -> bool {
    let p: Vec<char> = collapse(pattern).to_lowercase().chars().collect();
    let s: Vec<char> = collapse(subject).to_lowercase().chars().collect();
    if glob(&p, &s, false) {
        return true;
    }
    if p.ends_with(&[' ', '*']) {
        return glob(&p[..p.len() - 2], &s, false);
    }
    false
}

/// A pattern for paths: `**` any folders, `*` any text within a folder, `?` one
/// character; case ignored on Windows.
pub fn path_matches(pattern: &str, path: &str) -> bool {
    let fold = |s: &str| if cfg!(windows) { s.to_lowercase() } else { s.to_string() };
    let p: Vec<char> = fold(pattern).chars().collect();
    let s: Vec<char> = fold(path).chars().collect();
    glob(&p, &s, true)
}

fn glob(p: &[char], s: &[char], paths: bool) -> bool {
    if p.is_empty() {
        return s.is_empty();
    }
    match p[0] {
        '*' if paths && p.get(1) == Some(&'*') => {
            // `**/` may also be no folder at all.
            let rest = &p[2..];
            if rest.first() == Some(&'/') && glob(&rest[1..], s, paths) {
                return true;
            }
            (0..=s.len()).any(|i| glob(rest, &s[i..], paths))
        }
        '*' => {
            let rest = &p[1..];
            for i in 0..=s.len() {
                if glob(rest, &s[i..], paths) {
                    return true;
                }
                if paths && s.get(i) == Some(&'/') {
                    break;
                }
            }
            false
        }
        '?' => !s.is_empty() && !(paths && s[0] == '/') && glob(&p[1..], &s[1..], paths),
        c => !s.is_empty() && s[0] == c && glob(&p[1..], &s[1..], paths),
    }
}

/// A path made absolute from `cwd`, with forward slashes and without `.` and `..`.
pub fn absolute(path: &str, cwd: &str) -> String {
    let mut p = path.trim().replace('\\', "/");
    // Git Bash spells C:\x as /c/x.
    if cfg!(windows) {
        let b = p.as_bytes();
        if b.len() >= 2 && b[0] == b'/' && b[1].is_ascii_alphabetic() && (b.len() == 2 || b[2] == b'/') {
            p = format!("{}:{}", b[1] as char, &p[2..]);
        }
    }
    if p == "~" || p.starts_with("~/") {
        let home = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).unwrap_or_default().replace('\\', "/");
        p = format!("{home}{}", &p[1..]);
    }
    if !is_absolute(&p) {
        p = format!("{}/{p}", slashes(cwd));
    }
    normalize(&p)
}

fn is_absolute(p: &str) -> bool {
    p.starts_with('/') || p.as_bytes().get(1) == Some(&b':')
}

fn normalize(p: &str) -> String {
    let lead = if p.starts_with('/') { "/" } else { "" };
    let mut parts: Vec<&str> = vec![];
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if parts.len() > 1 || (parts.len() == 1 && !parts[0].ends_with(':')) {
                    parts.pop();
                }
            }
            s => parts.push(s),
        }
    }
    format!("{lead}{}", parts.join("/"))
}

/// A path pattern made absolute: one that isn't starts in the agent's working folder.
fn absolute_pattern(pattern: &str, worktree: &str) -> String {
    let p = pattern.trim().replace('\\', "/");
    if is_absolute(&p) || p.starts_with('~') {
        absolute(&p, worktree)
    } else {
        // Keep the wildcards: only `.` and `./` are taken off.
        format!("{}/{}", worktree, p.trim_start_matches("./"))
    }
}

// --- a running agent's rules ----------------------------------------------------------------

/// What the guard needs for one agent session, written by the daemon to
/// `daemon\sessions\<id>\guard.json` when it starts the agent. The rules themselves are read
/// from the rules files at every check, so changed rules apply at the agent's next step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardSession {
    pub role: RulesRole,
    pub project: String,
    pub card: String,
    pub places: Places,
    pub global_rules: PathBuf,
    pub project_rules: PathBuf,
    /// TaskTrail's own rules for this session, beside the user's: the shared
    /// dependencies rule in a worktree whose files are hard links (PLAN-31, 31.3.6).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub builtin: Vec<Rule>,
}

/// The name of TaskTrail's shared dependencies rule.
pub const DEPS_RULE: &str = "shared dependencies";

/// The built-in rule for a worktree whose `node_modules` shares files with other worktrees
/// by hard links (PLAN-31, 31.3.6): a package manager that rewrites files in place would
/// change them everywhere, so dependency changes go through `tasktrail deps run`.
pub fn deps_rule() -> Rule {
    let deny = [
        "npm install *", "npm i *", "npm ci *", "npm uninstall *", "npm un *", "npm rm *", "npm remove *", "npm update *", "npm up *", "npm add *",
        "yarn", "yarn -*", "yarn add *", "yarn remove *", "yarn upgrade *", "yarn up *", "yarn install *",
    ];
    Rule {
        name: DEPS_RULE.into(),
        kind: RuleKind::Shell,
        deny: deny.iter().map(|s| s.to_string()).collect(),
        only: vec![],
        message: "This worktree's node_modules shares files with other worktrees. Change dependencies with `tasktrail deps run -- <your command>`, for example `tasktrail deps run -- yarn add zod`.".into(),
        off: false,
    }
}

impl GuardSession {
    pub fn path(daemon_dir: &Path, session: &str) -> PathBuf {
        daemon_dir.join("sessions").join(session).join("guard.json")
    }

    pub fn read(daemon_dir: &Path, session: &str) -> Result<Option<GuardSession>> {
        let path = GuardSession::path(daemon_dir, session);
        match std::fs::read(&path) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes).with_context(|| format!("reading {}", path.display()))?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    /// The rules as they are now.
    pub fn rules(&self) -> Result<RoleRules> {
        let mut r = load(&self.global_rules, Some(&self.project_rules), self.role)?;
        r.rules.extend(self.builtin.iter().cloned());
        Ok(r)
    }

    /// Checks a hook payload: `Ok(None)` when it may run.
    pub fn check(&self, payload: &Value) -> Result<Option<Block>> {
        let rules = self.rules()?;
        let cwd = payload["cwd"].as_str().unwrap_or("");
        Ok(check(&rules.rules, &self.places, cwd, payload))
    }
}

/// The one line about rules an agent's first prompt carries, and the job the user wrote.
pub fn prompt_part(rules: &RoleRules, places: &Places) -> String {
    let mut out = String::new();
    if !rules.job.trim().is_empty() {
        out.push_str("## Your job\n\n");
        out.push_str(places.fill(rules.job.trim()).as_str());
        out.push_str("\n\n");
    }
    out.push_str(
        "TaskTrail checks your actions against rules the user set. If one is stopped, you are told the rule: \
         follow it, and don't look for another way to do the same thing.",
    );
    out
}

// --- the defaults ------------------------------------------------------------------------

const HEADER: &str = r#"# TaskTrail agent rules (PLAN.md, section 23).
#
# Each agent has a job and rules:
# - job: what the agent should do, in your words. It goes into the agent's first prompt.
# - rules: what it may do. Never sent in a prompt: TaskTrail checks every tool call against
#   them and stops one that breaks a rule. Only then is the agent told the rule's message.
#
# A rule:
#   name    = a short name, shown when it stops something; a project rule with the same
#             name replaces this one (off = true in the project's file turns it off)
#   kind    = "write" | "shell" | "git" | "read" | "tool"
#   deny    = patterns that are always stopped
#   only    = when set, everything that matches none of these is stopped
#   message = what the agent is told when the rule stops it
#
# Patterns: * is any text, ? one character, case doesn't matter; "git push *" also matches
# "git push". Shell commands are split at && || ; | and each part is checked; git rules see
# the command after git's options ("git -C x push -f" is "push -f"); "> file" is a write.
# Paths: ** is any folders, * any text inside one folder; a path that doesn't start with /,
# a drive or a placeholder is inside the agent's working folder.
# Placeholders: {worktree} the agent's working folder (the task's worktree; the project's
# checkout for the Planner), {repo} the project's checkout, {card} the card's folder
# (plan.md, story.md), {temp} the temp folder, {home} your home folder.
#
# Moves (optional, one section per agent, e.g. [worker.moves]): what the agent does with its
# card. next = true lets `tasktrail agent done` (the Reviewer: `approve`) move it on to the
# next board; back lists the earlier boards ("planning", "wip", "review") `tasktrail agent
# send-back` may use; on_arrival = "start" starts the agent when a card arrives on its board,
# "wait" waits for c. Without a section: next = true, no back (the Reviewer: "wip"),
# Planning waits and the other boards start.
#
# Your own agents: each [[agent]] gets a board of its own, after Work in Progress
# (after = "wip") or after Review (after = "review", the default), and runs there like
# the Reviewer: in the card's worktree, starting when a card arrives. `tasktrail agent done`
# moves the card on; send-back gives the Worker its findings. Its job, rules and moves are
# written as for the agents above ([[agent.rule]], [agent.moves]), e.g.
#   [[agent]]
#   name = "Security"
#   column = "Security check"
#   after = "review"
#   job = "Look for injection, secrets and unsafe input handling in the card's commits."
# An agent without rules may do anything: give it some (Settings → Agent rules → a adds an
# agent with rules to start from). In a project's file, off = true leaves a global agent out.
#
# This file is for all projects; a project can have its own rules.toml (Settings → Rules →
# This project). Saving rules from the board rewrites the file without other comments.
"#;

const DEFAULT_RULES: &str = r#"# TaskTrail agent rules (PLAN.md, sections 23 and 25).
#
# Each agent has a job, permissions, advanced rules and moves. Settings → Agent rules edits
# all of them; this file is what it saves.
# - job: what the agent should do, in your words. It goes into the agent's first prompt.
# - permissions: what it may do, as choices. TaskTrail checks every tool call against them
#   and stops one that breaks them; only then is the agent told why. Never in a prompt.
#     write   = "notes" (its plan or review only) | "worktree" | "anywhere"
#     read    = "project" | "anywhere"
#     secrets = true | false   (may read .env and key files)
#     shell   = "read" (read-only commands) | "test" (also tests, lint, builds) | "any"
#     git     = "read" | "commit" | "merge" (also merge and rebase) | "any" (never push)
#     web     = true | false   (may fetch and search the web)
#   One left out: no limit here; in a project's file, as for all projects.
# - rules: advanced rules, for what the permissions can't say:
#   name    = a short name, shown when it stops something; a project rule with the same
#             name replaces this one (off = true in the project's file turns it off)
#   kind    = "write" | "shell" | "git" | "read" | "tool"
#   deny    = patterns that are always stopped
#   only    = when set, everything that matches none of these is stopped
#   message = what the agent is told when the rule stops it
#
# Patterns: * is any text, ? one character, case doesn't matter; "git push *" also matches
# "git push". Shell commands are split at && || ; | and each part is checked; git rules see
# the command after git's options ("git -C x push -f" is "push -f"); "> file" is a write.
# Paths: ** is any folders, * any text inside one folder; a path that doesn't start with /,
# a drive or a placeholder is inside the agent's working folder.
# Placeholders: {worktree} the agent's working folder (the task's worktree; the project's
# checkout for the Planner), {repo} the project's checkout, {card} the card's folder
# (plan.md, story.md), {temp} the temp folder, {home} your home folder.
#
# Moves (optional, one section per agent, e.g. [worker.moves]): what the agent does with its
# card. next = true lets `tasktrail agent done` move it on to the next board; back lists the
# earlier boards ("planning", "wip", "review") `tasktrail agent send-back` may use;
# on_arrival = "start" starts the agent when a card arrives on its board, "wait" waits for c;
# on_send_back = "wait" makes a card sent back to the board wait for c too (by default the
# agent there starts again by itself with the findings, up to the review rounds).
# Without a section: next = true, no back, Planning waits and the other boards start.
#
# This file is for all projects; a project can have its own rules.toml (Settings → Rules →
# This project). Saving rules from the board rewrites the file without other comments.

[planner]
job = ""

[planner.permissions]
write = "notes"
shell = "read"
git = "read"

[planner.moves]
next = true
on_arrival = "wait"

[worker]
job = ""

[worker.permissions]
write = "worktree"
git = "commit"

[worker.moves]
next = true
on_arrival = "start"

[reviewer]
job = ""

[reviewer.permissions]
write = "notes"
shell = "test"
git = "read"

[reviewer.moves]
next = true
back = ["wip"]
on_arrival = "start"
"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn places() -> Places {
        Places { worktree: "/ws/task".into(), repo: "/ws/repo".into(), card: "/data/cards/TT-1".into(), temp: "/tmp".into(), home: "/home/u".into(), tasktrail: String::new(), apps: vec![] }
    }

    fn bash(c: &str) -> Value {
        json!({"tool_name": "Bash", "tool_input": {"command": c}})
    }

    fn rules(role: RulesRole) -> Vec<Rule> {
        merge(&RulesFile::defaults(), None, role).rules
    }

    #[test]
    fn the_defaults_parse_and_have_no_problems() {
        let d = RulesFile::defaults();
        assert!(d.problems().is_empty(), "{:?}", d.problems());
        // Permissions, no rules written by hand; they make the named rules.
        assert!(d.planner.rules.is_empty() && d.worker.rules.is_empty() && d.reviewer.rules.is_empty());
        assert_eq!(rules(RulesRole::Planner).len(), 3);
        assert_eq!(rules(RulesRole::Worker).len(), 2);
        assert_eq!(rules(RulesRole::Reviewer).len(), 3);
        // Writing them out reads back the same.
        assert_eq!(parse(&d.to_toml().unwrap()).unwrap(), d);
    }

    #[test]
    fn the_rules_file_from_before_permissions_reads_as_the_new_defaults() {
        // The file TaskTrail wrote before section 25 (its default, spelled out as rules).
        let old = parse(include_str!("rules_v1_default.toml")).unwrap();
        assert_eq!(old, RulesFile::defaults());
        // A rule the user changed by hand stays a rule; the rest become permissions.
        let text = include_str!("rules_v1_default.toml").replace("\"push *\", \"merge *\"", "\"push *\"");
        let changed = parse(&text).unwrap();
        assert_eq!(changed.worker.permissions.git, None);
        assert_eq!(changed.worker.rules.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["no pushing or merging"]);
        assert_eq!(changed.worker.permissions.write, Some(WriteLevel::Worktree));
    }

    #[test]
    fn the_planner_writes_only_its_plan() {
        let r = rules(RulesRole::Planner);
        let p = places();
        let w = |path: &str| json!({"tool_name": "Write", "tool_input": {"file_path": path}});
        assert_eq!(check(&r, &p, "/ws/repo", &w("/data/cards/TT-1/plan.md")), None);
        let b = check(&r, &p, "/ws/repo", &w("src/main.rs")).expect("blocked");
        assert_eq!(b.rule, "plan only");
        assert_eq!(b.subject, "/ws/repo/src/main.rs");
        assert!(b.reason(RulesRole::Planner).contains("/data/cards/TT-1/plan.md"), "the message's placeholders are filled");
        // A redirection is a write too.
        assert!(check(&r, &p, "/ws/repo", &bash("echo hi > src/x.rs")).is_some());
        assert_eq!(check(&r, &p, "/ws/repo", &bash("rg foo src 2>/dev/null | head -5")), None);
    }

    #[test]
    fn the_planner_runs_only_reading_commands() {
        let r = rules(RulesRole::Planner);
        let p = places();
        assert_eq!(check(&r, &p, "", &bash("cd src && ls -la && git log --oneline -5")), None);
        assert_eq!(check(&r, &p, "", &bash("git -C /ws/repo diff main...HEAD")), None);
        let b = check(&r, &p, "", &bash("cargo build")).unwrap();
        assert_eq!((b.rule.as_str(), b.subject.as_str()), ("read-only commands", "cargo build"));
        let b = check(&r, &p, "", &bash("git commit -am x")).unwrap();
        assert_eq!(b.rule, "read-only git");
        assert!(check(&r, &p, "", &bash("find . -name '*.tmp' -delete")).is_some());
        assert!(check(&r, &p, "", &bash("ls $(rm -rf x)")).is_some(), "a command inside $( ) is checked");
        assert!(check(&r, &p, "", &bash("bash -c 'npm install'")).is_some(), "a shell started with a command is looked into");
        // TaskTrail's agent directory always runs, by name or by its own path.
        let mut own = p.clone();
        own.tasktrail = "C:\\Tools\\TaskTrail\\tasktrail.exe".into();
        assert!(check(&r, &own, "", &bash("tasktrail team")).is_none());
        assert!(check(&r, &own, "", &bash("tasktrail context TT-1 --role worker")).is_none(), "the session context is read too");
        assert!(check(&r, &own, "", &bash("\"C:/Tools/TaskTrail/tasktrail.exe\" team TT-1")).is_none());
        assert!(check(&r, &own, "", &bash("tasktrail team && cargo build")).is_some(), "only the directory part is let through");
        assert!(check(&r, &own, "", &bash("tasktrail hook")).is_some());
        // Its card events too: TaskTrail checks the move itself.
        assert!(check(&r, &own, "", &bash("tasktrail agent done")).is_none());
        assert!(check(&r, &own, "", &bash("tasktrail agent size m \"two files\"")).is_none(), "sizing is allowed (29.8)");
        assert!(check(&r, &own, "", &bash("\"C:/Tools/TaskTrail/tasktrail.exe\" agent stay --reason \"which API?\"")).is_none());
    }

    #[test]
    fn moves_come_from_the_project_then_the_global_file_then_the_defaults() {
        let global = RulesFile::defaults();
        assert_eq!(global.planner.moves(RulesRole::Planner), Moves { next: true, back: vec![], on_arrival: Arrival::Wait, on_send_back: Arrival::Start });
        assert_eq!(global.worker.moves(RulesRole::Worker).on_arrival, Arrival::Start);
        // An older file with no moves: the defaults.
        let old = parse("[worker]\njob = \"x\"\n").unwrap();
        assert_eq!(merge(&old, None, RulesRole::Worker).moves(RulesRole::Worker), Moves::default_for(RulesRole::Worker));
        assert_eq!(merge(&old, None, RulesRole::Reviewer).moves(RulesRole::Reviewer).back, ["wip"]);
        // A project's section replaces the global one.
        let own = parse("[worker.moves]\nnext = false\non_arrival = \"wait\"\n").unwrap();
        let m = merge(&global, Some(&own), RulesRole::Worker).moves(RulesRole::Worker);
        assert_eq!((m.next, m.on_arrival), (false, Arrival::Wait));
        assert_eq!(merge(&global, Some(&own), RulesRole::Planner).moves(RulesRole::Planner), global.planner.moves(RulesRole::Planner));
        // The file round-trips with its moves.
        assert_eq!(parse(&global.to_toml().unwrap()).unwrap(), global);
        assert!(parse("[planner.moves]\nnxt = true\n").is_err(), "a misspelled key is an error, not ignored");
        let mut bad = global.clone();
        bad.worker.moves = Some(Moves { next: true, back: vec![" ".into()], on_arrival: Arrival::Start, on_send_back: Arrival::Start });
        assert!(!bad.problems().is_empty());
    }

    #[test]
    fn the_reviewer_reads_runs_the_tests_and_writes_only_its_review() {
        let r = rules(RulesRole::Reviewer);
        let p = places();
        let w = |path: &str| json!({"tool_name": "Write", "tool_input": {"file_path": path}});
        assert_eq!(check(&r, &p, "/ws/task", &w("/data/cards/TT-1/review.md")), None);
        assert_eq!(check(&r, &p, "/ws/task", &w("src/a.rs")).map(|b| b.rule), Some("review only".to_string()));
        for ok in ["cargo test", "cargo test -p core --lib", "npm test", "npm run lint && npx tsc --noEmit", "git diff main...HEAD", "pytest -q tests"] {
            assert_eq!(check(&r, &p, "/ws/task", &bash(ok)), None, "{ok}");
        }
        for no in ["npm install left-pad", "rm -rf src", "git commit -am fix", "git push", "npm run deploy"] {
            assert!(check(&r, &p, "/ws/task", &bash(no)).is_some(), "{no}");
        }
        assert_eq!(RulesFile::defaults().reviewer.moves(RulesRole::Reviewer), Moves::default_for(RulesRole::Reviewer));
    }

    #[test]
    fn the_worker_stays_in_its_worktree_and_never_pushes() {
        let r = rules(RulesRole::Worker);
        let p = places();
        let e = |path: &str| json!({"tool_name": "Edit", "tool_input": {"file_path": path}});
        assert_eq!(check(&r, &p, "/ws/task", &e("src/a.rs")), None);
        assert_eq!(check(&r, &p, "/ws/task", &e("/tmp/scratch.txt")), None);
        assert!(check(&r, &p, "/ws/task", &e("/ws/repo/src/a.rs")).is_some());
        assert!(check(&r, &p, "/ws/task", &e("../repo/src/a.rs")).is_some(), ".. is followed");
        assert_eq!(check(&r, &p, "/ws/task", &bash("cargo test && git add -A && git commit -m wip")), None);
        for c in ["git push", "git push origin HEAD", "git -C . push -f", "cd x; git merge main", "git reset --hard HEAD~1", "sh -c \"git push\""] {
            let b = check(&r, &p, "/ws/task", &bash(c)).unwrap_or_else(|| panic!("{c} not blocked"));
            assert_eq!(b.rule, "no pushing or merging", "{c}");
        }
        assert_eq!(check(&r, &p, "/ws/task", &bash("git reset --soft HEAD~1")), None);
    }

    #[test]
    fn codex_patches_and_opencode_inputs_are_read() {
        let r = rules(RulesRole::Worker);
        let p = places();
        let patch = "*** Begin Patch\n*** Update File: src/a.rs\n@@\n-x\n+y\n*** Add File: /etc/hosts\n+z\n*** End Patch";
        let b = check(&r, &p, "/ws/task", &json!({"tool_name": "apply_patch", "tool_input": {"command": patch}})).unwrap();
        assert_eq!(b.subject, "/etc/hosts");
        let ok = json!({"tool_name": "edit", "tool_input": {"filePath": "/ws/task/a.ts"}});
        assert_eq!(check(&r, &p, "", &ok), None);
        let arr = json!({"tool_name": "Bash", "tool_input": {"command": ["bash", "-lc", "git push"]}});
        assert!(check(&r, &p, "", &arr).is_some());
    }

    #[test]
    fn tool_and_read_rules() {
        let r = vec![
            Rule { name: "no web".into(), kind: RuleKind::Tool, deny: vec!["WebFetch".into(), "mcp__*".into()], only: vec![], message: String::new(), off: false },
            Rule { name: "secrets".into(), kind: RuleKind::Read, deny: vec!["**/.env".into(), "**/.env.*".into()], only: vec![], message: "No secrets.".into(), off: false },
        ];
        let p = places();
        assert!(check(&r, &p, "", &json!({"tool_name": "webfetch"})).is_some(), "names ignore case");
        assert!(check(&r, &p, "", &json!({"tool_name": "mcp__github__create_issue"})).is_some());
        assert_eq!(check(&r, &p, "", &json!({"tool_name": "Read", "tool_input": {"file_path": "src/env.rs"}})), None);
        let b = check(&r, &p, "/ws/task", &json!({"tool_name": "Read", "tool_input": {"file_path": "web/.env.local"}})).unwrap();
        assert_eq!(b.rule, "secrets");
        assert!(b.reason(RulesRole::Worker).ends_with("No secrets."));
        assert!(check(&r, &p, "/ws/task", &json!({"tool_name": "Read", "tool_input": {"file_path": ".env"}})).is_some(), "**/ may be no folder");
    }

    #[test]
    fn project_rules_add_replace_and_turn_off() {
        let global = RulesFile::defaults();
        let project = parse(
            r#"
            [worker]
            job = "Run npm test before you finish."
            [[worker.rule]]
            name = "No pushing or merging"
            off = true
            kind = "git"
            [[worker.rule]]
            name = "no deps"
            kind = "shell"
            deny = ["npm install *"]
            "#,
        )
        .unwrap();
        let m = merge(&global, Some(&project), RulesRole::Worker);
        assert_eq!(m.job, "Run npm test before you finish.");
        let names: Vec<&str> = m.rules.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["stay in the worktree", "no deps"]);
        let planner = merge(&global, Some(&project), RulesRole::Planner);
        assert_eq!(planner.rules.len(), 3, "a role the project doesn't mention keeps the global rules");
    }

    #[test]
    fn problems_are_found() {
        let f = parse("[[worker.rule]]\nkind = \"shell\"\n[[worker.rule]]\nname = \"x\"\nkind = \"write\"\nonly = [\"{tree}/**\"]\n").unwrap();
        let p = f.problems();
        assert_eq!(p.len(), 2, "{p:?}");
        assert!(parse("[worker]\njob = 1").is_err());
        assert!(parse("[[worker.rule]]\nkind = \"net\"\ndeny=[\"x\"]").is_err());
    }

    #[test]
    fn shell_lines_split_into_commands() {
        let parts: Vec<String> = shell_parts("cd a && FOO=1 npm test 2>&1 | tee out.log; echo \"a && b\" > x.txt").into_iter().map(|p| p.text).collect();
        assert_eq!(parts, ["cd a", "npm test", "tee out.log", "echo 'a && b'"]);
        let p = shell_parts("echo hi >> notes.md");
        assert_eq!(p[0].writes, ["notes.md"]);
        assert_eq!(git_subcommand(&words("git -c a=b --no-pager log -1")), Some("log -1".into()));
        assert_eq!(git_subcommand(&words("/usr/bin/git.exe status")), Some("status".into()));
    }

    #[test]
    fn patterns() {
        assert!(text_matches("git push *", "git  push"));
        assert!(text_matches("npm test *", "npm test -- --watch"));
        assert!(!text_matches("npm test", "npm test --watch"));
        assert!(path_matches("/ws/**/*.rs", "/ws/a/b/c.rs"));
        assert!(path_matches("/ws/**/*.rs", "/ws/c.rs"));
        assert!(!path_matches("/ws/*.rs", "/ws/a/c.rs"));
        assert_eq!(absolute("../b/./c", "/ws/a"), "/ws/b/c");
        assert_eq!(absolute("C:\\x\\y", "/w"), "C:/x/y");
    }

    #[test]
    fn test_calls_read_like_the_box() {
        assert_eq!(test_payload("write src/a.rs")["tool_name"], "Write");
        assert_eq!(test_payload("tool WebFetch")["tool_name"], "WebFetch");
        assert_eq!(test_payload("git push")["tool_input"]["command"], "git push");
    }

    #[test]
    fn opencode_gets_the_command_rules() {
        let perms = opencode_permissions(&rules(RulesRole::Worker), &places());
        assert!(perms.contains(&json!({"action": "shell", "resource": "git push *", "effect": "deny"})));
        let planner = opencode_permissions(&rules(RulesRole::Planner), &places());
        assert_eq!(planner[0], json!({"action": "shell", "resource": "*", "effect": "deny"}));
    }

    #[test]
    fn users_agents_have_boards_rules_and_moves() {
        let text = r#"
[[agent]]
name = "Security"
column = "Security check"
job = "Look for secrets."

[[agent.rule]]
name = "no changes"
kind = "write"
only = ["{temp}/**"]

[agent.moves]
next = true
back = ["wip", "review"]
on_arrival = "start"

[[agent]]
name = "Docs"
after = "wip"
"#;
        let global = parse(text).unwrap();
        assert!(global.problems().is_empty(), "{:?}", global.problems());
        let sec = AgentRole::custom("Security");
        assert_eq!(sec, AgentRole::Custom("Security"));
        assert_eq!(global.roles(), [RulesRole::Planner, RulesRole::Worker, RulesRole::Reviewer, sec, AgentRole::custom("Docs")]);
        assert_eq!(global.role(sec).job, "Look for secrets.");
        assert_eq!(global.role(sec).moves(sec).back, ["wip", "review"]);
        assert_eq!(global.role(AgentRole::custom("Docs")).moves(AgentRole::custom("Docs")), Moves::default_for(AgentRole::custom("Docs")));
        assert_eq!(global.agents[1].after, "wip");
        // It reads back the same.
        assert_eq!(parse(&global.to_toml().unwrap()).unwrap(), global);
        // A project leaves one out, moves the other and adds a rule.
        let project = parse(
            r#"
[[agent]]
name = "Docs"
off = true

[[agent]]
name = "Security"
after = "wip"

[[agent.rule]]
kind = "shell"
deny = ["curl *"]
"#,
        )
        .unwrap();
        let agents = agents(&global, Some(&project));
        assert_eq!(agents.len(), 1);
        assert_eq!((agents[0].column(), agents[0].after.as_str(), agents[0].rules.rules.len()), ("Security check", "wip", 2));
        assert!(merge(&global, Some(&project), AgentRole::custom("Docs")).rules.is_empty(), "turned off here");
        // Names TaskTrail uses, empty names and odd places are refused.
        let bad = parse("[[agent]]\nname = \"reviewer\"\n[[agent]]\nname = \"x\"\nafter = \"planning\"\n").unwrap();
        let problems = bad.problems().join("; ");
        assert!(problems.contains("TaskTrail's own agent") && problems.contains("after is"), "{problems}");
        assert!(parse("[[agent]]\nname = \"x\"\ncolour = \"red\"\n").is_err(), "unknown keys are refused");
        // A new agent starts with rules that change nothing.
        let fresh = CustomAgent::new("Security", "review");
        let made = crate::permissions::generated(fresh.role(), &fresh.rules.permissions.resolve());
        assert!(made.iter().any(|r| r.kind == RuleKind::Write && r.only == ["{temp}/**"]));
        assert!(made.iter().all(|r| !r.message.contains("Reviewer")));
        // Roles read and write as their names.
        assert_eq!(serde_json::to_string(&sec).unwrap(), "\"Security\"");
        assert_eq!(serde_json::from_str::<AgentRole>("\"worker\"").unwrap(), AgentRole::Worker);
        assert_eq!(sec.board(), "agent:security");
    }

    #[test]
    fn the_shared_dependencies_rule_stops_installs_and_nothing_else() {
        // PLAN-31, 31.5 phase 3.
        let rules = [deps_rule()];
        let places = Places { worktree: "/w/app.x".into(), ..Default::default() };
        let blocked = |c: &str| check_calls(&rules, &places, "/w/app.x", &[Call::Shell(c.into())]).is_some();
        for c in ["npm install", "npm install zod", "npm i -D vitest", "npm ci", "npm uninstall react", "npm update", "yarn", "yarn add zod", "yarn remove x", "yarn upgrade", "yarn install --frozen-lockfile", "yarn --frozen-lockfile", "cd web && yarn add x"] {
            assert!(blocked(c), "{c} is an install");
        }
        for c in ["npm test", "npm run build", "yarn lint", "npx tsc --noEmit", "yarn test", "npm run install-hooks", "tasktrail deps run -- yarn add zod", "yarn dev -p 3000"] {
            assert!(!blocked(c), "{c} isn't");
        }
        let b = check_calls(&rules, &places, "/w/app.x", &[Call::Shell("yarn add zod".into())]).unwrap();
        assert!(b.message.contains("tasktrail deps run -- yarn add zod"), "{b:?}");
    }

}

//! An agent's access list (PLAN.md, 41.2): in the `listed` mode, whatever the user didn't
//! list is stopped (files by what is done with them, commands, tools), and what the user
//! blocked is stopped in either mode. Where the choices (permissions.rs) say what is
//! forbidden, the list says what is allowed.
//!
//! What a program does that an allowed command starts isn't seen here. So `tasktrail agent
//! done` compares what changed in the worktree since the session's first step ([`Start`])
//! with the list ([`stray`]).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::model::AgentRole;
use crate::permissions::GitLevel;
use crate::rules::{self, Block, Places, Rule, RuleKind};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// The permission choices say what the agent may do.
    #[default]
    Choices,
    /// Nothing, except what is listed.
    Listed,
}

/// What is done with a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Act {
    Read,
    Change,
    Create,
    Delete,
}

impl Act {
    pub const ALL: [Act; 4] = [Act::Read, Act::Change, Act::Create, Act::Delete];

    pub fn key(self) -> &'static str {
        match self {
            Act::Read => "read",
            Act::Change => "change",
            Act::Create => "create",
            Act::Delete => "delete",
        }
    }

    fn doing(self) -> &'static str {
        match self {
            Act::Read => "reading",
            Act::Change => "changing",
            Act::Create => "creating",
            Act::Delete => "deleting",
        }
    }
}

/// A file or folder, and what may be done with it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Allow {
    /// `src` (the folder with all in it), `docs/api.md`, `web/**/*.ts`.
    pub path: String,
    #[serde(default)]
    pub can: Vec<Act>,
}

impl Allow {
    /// A row as it starts: reading and changing.
    pub fn new(path: &str) -> Allow {
        Allow { path: path.trim().to_string(), can: vec![Act::Read, Act::Change] }
    }

    /// The agents' edit tools read a file before they change it, so change includes read.
    pub fn may(&self, act: Act) -> bool {
        self.can.contains(&act) || act == Act::Read && self.can.contains(&Act::Change)
    }

    /// Ticks an action on or off. Change without read isn't possible: on brings read along,
    /// and read off takes change away.
    pub fn flip(&mut self, act: Act) {
        let on = !self.may(act);
        let set: &[Act] = match (act, on) {
            (Act::Change, true) => &[Act::Read, Act::Change],
            (Act::Read, false) => &[Act::Read, Act::Change],
            _ => &[act],
        };
        // Read that only came with change stays when change goes.
        let had: Vec<Act> = Act::ALL.into_iter().filter(|a| self.may(*a)).collect();
        self.can = Act::ALL.into_iter().filter(|a| if set.contains(a) { on } else { had.contains(a) }).collect();
    }
}

/// `[worker.access]` in the rules file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Access {
    pub mode: Mode,
    /// Commands that may run, as patterns (`npm test *`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<String>,
    /// Tools beside the file, shell and web ones (`mcp__github__*`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    /// Files and folders the agent never touches, in either mode.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub block: Vec<String>,
    /// Commands that never run, in either mode.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub block_commands: Vec<String>,
    // Last: TOML writes tables after plain values.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<Allow>,
}

/// The names the stopped calls are listed under.
pub const LIST_RULE: &str = "only what is listed";
pub const BLOCK_RULE: &str = "blocked";
pub const GIT_RULE: &str = "git: look and commit only";

/// One thing done with a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Touch {
    pub act: Act,
    /// Absolute, with forward slashes.
    pub path: String,
    /// All that is in this folder.
    pub tree: bool,
    /// `false`: a word of a command that may not be a file; it counts if there is one.
    pub sure: bool,
}

/// A command that runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Run {
    pub text: String,
    /// It is part of a command that is looked at itself: only blocks count.
    pub part: bool,
    /// It runs without being listed: it only shows files, which are looked at as [`Touch`].
    pub plain: bool,
}

/// What a tool call does, as the access list sees it.
#[derive(Debug, Default)]
pub(crate) struct Doings {
    pub tools: Vec<String>,
    pub touches: Vec<Touch>,
    pub runs: Vec<Run>,
}

/// Tools whose files, commands and addresses are looked at on their own, and those that
/// touch nothing outside the agent's own session.
const KNOWN_TOOLS: &[&str] = &[
    "read", "notebookread", "glob", "grep", "ls", "list", "view", "edit", "write", "multiedit", "notebookedit", "create", "apply_patch", "patch", "applypatch", "bash",
    "shell", "powershell", "exec_command", "local_shell", "terminal", "webfetch", "websearch", "web_fetch", "web_search", "todowrite", "todoread", "update_plan",
    "exitplanmode", "enterplanmode", "askuserquestion", "question", "task", "agent", "taskcreate", "taskupdate", "taskget", "tasklist", "taskoutput", "taskstop",
    "bashoutput", "killshell", "killbash", "write_stdin", "toolsearch", "skill",
];

impl Access {
    pub fn listed(&self) -> bool {
        self.mode == Mode::Listed
    }

    /// It changes nothing: the choices alone count.
    pub fn is_plain(&self) -> bool {
        !self.listed() && self.block.is_empty() && self.block_commands.is_empty()
    }

    pub fn may_change_files(&self) -> bool {
        self.allow.iter().any(|a| [Act::Change, Act::Create, Act::Delete].iter().any(|x| a.may(*x)))
    }

    /// What is wrong with it, one line each.
    pub fn problems(&self, who: &str) -> Vec<String> {
        let mut out = vec![];
        for path in self.allow.iter().map(|a| &a.path).chain(&self.block) {
            if let Some(why) = path_problem(path) {
                out.push(format!("{who} access: {why}"));
            }
        }
        for text in self.commands.iter().chain(&self.tools).chain(&self.block_commands) {
            if text.trim().is_empty() {
                out.push(format!("{who} access: an empty command or tool"));
            }
        }
        out
    }

    /// In one sentence, for the rules screen.
    pub fn summary(&self, role: AgentRole) -> String {
        let who = role.name();
        if !self.listed() {
            return String::new();
        }
        let of = |act: Act| self.allow.iter().filter(|a| a.may(act)).map(|a| a.path.as_str()).collect::<Vec<_>>().join(", ");
        let mut parts: Vec<String> = Act::ALL.into_iter().map(|a| (a, of(a))).filter(|(_, p)| !p.is_empty()).map(|(a, p)| format!("{} {p}", a.key())).collect();
        if !self.commands.is_empty() {
            parts.push(format!("run {}", self.commands.join(", ")));
        }
        if parts.is_empty() {
            return format!("The {who} can't do anything yet: allow files and commands below.");
        }
        let none = if self.may_change_files() { "" } else { " It can't change any file yet." };
        format!("The {who} can only: {}.{none}", parts.join("; "))
    }

    /// The rows, short, for the agent that ran into them.
    fn rows(&self) -> String {
        const MOST: usize = 15;
        let mut rows: Vec<String> = self
            .allow
            .iter()
            .map(|a| format!("{} ({})", a.path, Act::ALL.into_iter().filter(|x| a.may(*x)).map(Act::key).collect::<Vec<_>>().join(", ")))
            .chain(self.commands.iter().map(|c| format!("`{c}`")))
            .chain(self.tools.iter().cloned())
            .collect();
        let more = rows.len().saturating_sub(MOST);
        rows.truncate(MOST);
        if more > 0 {
            rows.push(format!("and {more} more"));
        }
        if rows.is_empty() { "nothing".into() } else { rows.join("; ") }
    }

    /// The first thing the call does that the user blocked or didn't list.
    pub(crate) fn check(&self, role: AgentRole, places: &Places, doings: &Doings) -> Option<Block> {
        if self.is_plain() {
            return None;
        }
        let real = Real::new(places);
        let blocked = |kind, subject: &str, what: String| Block {
            rule: BLOCK_RULE.into(),
            kind,
            subject: subject.into(),
            message: format!("You are the {}, and the user blocked {what} for you. Don't look for another way; if you can't go on without it, tell the user.", role.name()),
        };
        let kind = |act| if act == Act::Read { RuleKind::Read } else { RuleKind::Write };
        for t in doings.touches.iter().filter(|t| t.sure || Path::new(&t.path).exists()) {
            if let Some(row) = self.blocks(places, &real, t) {
                let inside = if t.tree { " (it is in that folder: name what you need more closely)" } else { "" };
                return Some(blocked(kind(t.act), &t.path, format!("{row}{inside}")));
            }
        }
        for r in &doings.runs {
            if let Some(row) = self.block_commands.iter().find(|p| command_matches(p, &r.text, true)) {
                return Some(blocked(RuleKind::Shell, &r.text, format!("the command `{row}`")));
            }
        }
        if !self.listed() {
            return None;
        }
        let unlisted = |kind, subject: &str, what: String| Block {
            rule: LIST_RULE.into(),
            kind,
            subject: subject.into(),
            message: format!(
                "You are the {}: only what the user listed is allowed, and {what} isn't. Listed: {}. Commands that only show files (cat, head, ls, rg, grep) run on files you may read. \
                 Don't look for another way; if you can't go on without it, tell the user (`tasktrail agent stay --reason \"<why>\"`).",
                role.name(),
                self.rows()
            ),
        };
        for t in doings.touches.iter().filter(|t| t.sure || Path::new(&t.path).exists()) {
            if !self.allows(places, &real, t) {
                let whole = if t.tree { " all of" } else { "" };
                return Some(unlisted(kind(t.act), &t.path, format!("{}{whole} that", t.act.doing())));
            }
        }
        if let Some(r) = doings.runs.iter().find(|r| !r.part && !r.plain && !self.commands.iter().any(|p| command_matches(p, &r.text, false))) {
            return Some(unlisted(RuleKind::Shell, &r.text, "that command".into()));
        }
        let known = |t: &str| KNOWN_TOOLS.contains(&t.to_lowercase().as_str()) || crate::browser::is_browser_tool(t);
        let tool = doings.tools.iter().find(|t| !known(t) && !self.tools.iter().any(|p| rules::text_matches(p, t)))?;
        Some(unlisted(RuleKind::Tool, tool, "that tool".into()))
    }

    /// The blocked row a touch runs into.
    fn blocks(&self, places: &Places, real: &Real, t: &Touch) -> Option<&str> {
        let paths = [Some(t.path.clone()), real.of(&t.path)];
        self.block
            .iter()
            .find(|row| {
                patterns(row, places, true).iter().any(|p| {
                    let fixed = fixed_part(p);
                    paths.iter().flatten().any(|path| rules::path_matches(p, path) || t.tree && t.act != Act::Create && is_under(fixed, path))
                })
            })
            .map(String::as_str)
    }

    fn allows(&self, places: &Places, real: &Real, t: &Touch) -> bool {
        // An NTFS stream (`a.txt:x`) is another file than its name says.
        if cfg!(windows) && t.path.get(2..).is_some_and(|p| p.contains(':')) {
            return false;
        }
        if t.act == Act::Read && is_under(&t.path, &places.fill("{card}")) {
            return true;
        }
        let rows: Vec<String> = self.allow.iter().filter(|a| a.may(t.act)).flat_map(|a| patterns(&a.path, places, false)).collect();
        let ok = |path: &str| {
            // A whole folder needs a row that takes in all that is in it.
            let path = if t.tree { format!("{path}/_/_") } else { path.to_string() };
            rows.iter().any(|p| rules::path_matches(p, &path))
        };
        // What is written goes where a link on the way leads.
        ok(&t.path) && (t.act == Act::Read || real.of(&t.path).is_none_or(|p| ok(&p)))
    }
}

/// Whether a command is the one of a row. A blocked one is blocked with any arguments; an
/// allowed one takes only those the row has room for (`npm test *`).
fn command_matches(row: &str, text: &str, blocked: bool) -> bool {
    rules::text_matches(row, text) || blocked && !row.trim_end().ends_with('*') && rules::text_matches(&format!("{} *", row.trim()), text)
}

fn has_wildcard(p: &str) -> bool {
    p.contains(['*', '?'])
}

/// A row's path as patterns: a plain one is the file, or the folder with all in it.
fn patterns(path: &str, places: &Places, block: bool) -> Vec<String> {
    let path = places.fill(path.trim()).replace('\\', "/");
    let path = path.trim_end_matches('/').trim_start_matches("./");
    let worktree = places.fill("{worktree}");
    // A blocked `**/x` counts in every folder, as elsewhere in the rules.
    let whole = if path.is_empty() || path == "." {
        worktree
    } else if block && path.starts_with("**/") {
        path.to_string()
    } else {
        rules::absolute_pattern(path, &worktree)
    };
    match whole.strip_suffix("/**") {
        Some(folder) if !has_wildcard(folder) => vec![folder.to_string(), whole.clone()],
        _ => vec![format!("{whole}/**"), whole],
    }
}

/// A pattern up to its first wildcard's folder.
fn fixed_part(pattern: &str) -> &str {
    match pattern.find(['*', '?']) {
        Some(at) => pattern[..at].rfind('/').map_or("", |s| &pattern[..s]),
        None => pattern,
    }
}

/// `path` is `folder` or in it.
fn is_under(path: &str, folder: &str) -> bool {
    let fold = |s: &str| if cfg!(windows) { s.to_lowercase() } else { s.to_string() };
    let (path, folder) = (fold(path), fold(folder));
    !folder.is_empty() && (path == folder || path.starts_with(&format!("{folder}/")))
}

/// What is wrong with a path a user typed.
pub fn path_problem(path: &str) -> Option<String> {
    let path = path.trim();
    if path.is_empty() {
        return Some("an empty path".into());
    }
    if path.replace('\\', "/").split('/').any(|p| p == "..") {
        return Some(format!("\"{path}\": give the path without .."));
    }
    rules::unknown_placeholder(path).map(|bad| format!("unknown placeholder {{{bad}}} in \"{path}\""))
}

/// Finds where a path really is, past links, spelled from the worktree as the rows are.
struct Real {
    worktree: String,
    real_worktree: Option<String>,
}

impl Real {
    fn new(places: &Places) -> Real {
        let worktree = places.fill("{worktree}");
        Real { real_worktree: canonical(Path::new(&worktree)), worktree }
    }

    /// `None`: nothing of it, or no worktree, is there to follow.
    fn of(&self, path: &str) -> Option<String> {
        let worktree = self.real_worktree.as_ref()?;
        // What is there of it, then the rest.
        let there = Path::new(path).ancestors().find(|p| p.exists())?;
        let rest = Path::new(path).strip_prefix(there).ok()?.to_string_lossy().replace('\\', "/");
        let mut full = canonical(there)?.trim_end_matches('/').to_string();
        if !rest.is_empty() {
            full = format!("{full}/{rest}");
        }
        Some(if is_under(&full, worktree) { format!("{}{}", self.worktree, full.get(worktree.len()..)?) } else { full })
    }
}

fn canonical(path: &Path) -> Option<String> {
    let p = std::fs::canonicalize(path).ok()?.to_string_lossy().replace('\\', "/");
    // Windows' long form: `//?/C:/x`, `//?/UNC/server/x`.
    Some(match p.strip_prefix("//?/UNC/") {
        Some(rest) => format!("//{rest}"),
        None => p.strip_prefix("//?/").unwrap_or(&p).to_string(),
    })
}

/// Git beside a list: it only looks, or looks and commits. The rest of git changes files, or
/// where the agent works, in ways a list of files can't tell.
pub(crate) fn git_rule(role: AgentRole, level: GitLevel) -> Option<Rule> {
    if level == GitLevel::Read {
        return None;
    }
    let who = role.name();
    let only = crate::permissions::GIT_READ.iter().chain(&["add *", "commit *"]).map(|s| s.to_string()).collect();
    Some(Rule {
        name: GIT_RULE.into(),
        kind: RuleKind::Git,
        deny: vec![],
        only,
        message: format!("You are the {who}: with the user's access list, git only looks (status, log, diff, show, ...), adds and commits."),
        off: false,
    })
}

// --- what changed since the agent began ----------------------------------------------------

/// The worktree as it was before the session's first step.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Start {
    pub head: String,
    /// What wasn't committed then: each file's content, by its hash; empty: it was gone.
    pub dirty: BTreeMap<String, String>,
}

fn git(tree: &Path, args: &[&str]) -> Result<String> {
    crate::proc::git(tree, args)
}

/// git's `-z` output.
fn zero(text: &str) -> impl Iterator<Item = &str> {
    text.split('\0').map(|s| s.trim_start_matches('\n')).filter(|s| !s.is_empty())
}

/// The files that differ from the last commit, those git doesn't know too.
fn dirty(tree: &Path) -> Result<Vec<String>> {
    let mut out: Vec<String> = zero(&git(tree, &["diff", "--name-only", "--no-renames", "--no-ext-diff", "-z", "HEAD"])?).map(str::to_string).collect();
    out.extend(zero(&git(tree, &["ls-files", "--others", "--exclude-standard", "--full-name", "-z", ":/"])?).map(str::to_string));
    Ok(out)
}

fn hash(tree: &Path, file: &str) -> String {
    use std::hash::{Hash, Hasher};
    let Ok(bytes) = std::fs::read(tree.join(file)) else { return String::new() };
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    format!("{:016x}", h.finish())
}

impl Start {
    pub fn path(daemon_dir: &Path, session: &str) -> PathBuf {
        daemon_dir.join("sessions").join(session).join("start.json")
    }

    /// Notes how the worktree is, once per session.
    pub fn note(daemon_dir: &Path, session: &str, tree: &Path) -> Result<()> {
        let path = Start::path(daemon_dir, session);
        if path.exists() {
            return Ok(());
        }
        let start = Start::of(tree)?;
        crate::store::write_atomic(&path, &serde_json::to_vec(&start)?)
    }

    pub fn read(daemon_dir: &Path, session: &str) -> Option<Start> {
        serde_json::from_slice(&std::fs::read(Start::path(daemon_dir, session)).ok()?).ok()
    }

    pub fn of(tree: &Path) -> Result<Start> {
        let head = git(tree, &["rev-parse", "HEAD"])?.trim().to_string();
        let dirty = dirty(tree)?.into_iter().map(|f| (f.clone(), hash(tree, &f))).collect();
        Ok(Start { head, dirty })
    }

    /// The files changed since, from the worktree's top. What a merge brought in isn't the
    /// agent's.
    pub fn changes(&self, tree: &Path) -> Result<Vec<(Act, String)>> {
        let base = git(tree, &["merge-base", &self.head, "HEAD"]).context("the commit the session began on is gone")?;
        let base = base.trim();
        let mut out: BTreeMap<String, Act> = BTreeMap::new();
        if git(tree, &["rev-parse", "HEAD"])?.trim() != base {
            let made = git(tree, &["log", "--first-parent", "--no-merges", "--no-renames", "--no-ext-diff", "--format=", "--name-only", "-z", &format!("{base}..HEAD")])?;
            let made: Vec<&str> = zero(&made).collect();
            let net = git(tree, &["diff", "--name-status", "--no-renames", "--no-ext-diff", "-z", base, "HEAD"])?;
            let mut net = zero(&net);
            while let (Some(status), Some(file)) = (net.next(), net.next()) {
                let act = match status.chars().next() {
                    Some('A') => Act::Create,
                    Some('D') => Act::Delete,
                    _ => Act::Change,
                };
                // A file that was there uncommitted, and was only committed.
                let same = self.dirty.get(file).is_some_and(|h| *h == hash(tree, file));
                if made.contains(&file) && !same {
                    out.insert(file.to_string(), act);
                }
            }
        }
        let now = dirty(tree)?;
        // One that was changed and is as committed again changed too.
        let undone = self.dirty.keys().filter(|f| !now.contains(f) && !out.contains_key(*f)).filter(|f| self.dirty[*f] != hash(tree, f)).cloned().collect::<Vec<_>>();
        for file in now.into_iter().chain(undone) {
            let h = hash(tree, &file);
            if self.dirty.get(&file) == Some(&h) {
                continue;
            }
            let known = git(tree, &["cat-file", "-e", &format!("{base}:{file}")]).is_ok() || self.dirty.get(&file).is_some_and(|h| !h.is_empty());
            let act = if h.is_empty() {
                Act::Delete
            } else if known {
                Act::Change
            } else {
                Act::Create
            };
            out.insert(file, act);
        }
        Ok(out.into_iter().map(|(f, a)| (a, f)).collect())
    }
}

/// The changes the list doesn't allow, one line each.
pub fn stray(access: &Access, places: &Places, top: &Path, changes: &[(Act, String)]) -> Vec<String> {
    let real = Real::new(places);
    let top = top.display().to_string().replace('\\', "/");
    changes
        .iter()
        .filter(|(act, file)| {
            let t = Touch { act: *act, path: rules::absolute(file, &top), tree: false, sure: true };
            access.blocks(places, &real, &t).is_some() || access.listed() && !access.allows(places, &real, &t)
        })
        .map(|(act, file)| format!("{} {file}", act.key()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::{check_role, merge, parse, test_payload, RoleRules, RulesFile};
    use serde_json::json;

    fn listed(rows: &[(&str, &[Act])], commands: &[&str]) -> Access {
        Access {
            mode: Mode::Listed,
            allow: rows.iter().map(|(p, can)| Allow { path: p.to_string(), can: can.to_vec() }).collect(),
            commands: commands.iter().map(|c| c.to_string()).collect(),
            ..Default::default()
        }
    }

    fn worker(access: Access) -> RoleRules {
        let mut file = RulesFile::defaults();
        file.worker.access = Some(access);
        merge(&file, None, AgentRole::Worker)
    }

    /// A worktree with a few files, removed at the end.
    struct Tree(PathBuf);

    impl Tree {
        fn new(name: &str) -> Tree {
            let dir = std::env::temp_dir().join(format!("tt-access-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            for f in ["wt/src/a.rs", "wt/src/deep/b.rs", "wt/docs/api.md", "wt/secret.txt", "card/plan.md", "outside.txt"] {
                let f = dir.join(f);
                std::fs::create_dir_all(f.parent().unwrap()).unwrap();
                std::fs::write(f, "x\n").unwrap();
            }
            Tree(dir)
        }

        fn wt(&self) -> PathBuf {
            self.0.join("wt")
        }

        fn places(&self) -> Places {
            let s = |p: PathBuf| p.display().to_string();
            Places { worktree: s(self.wt()), repo: s(self.0.join("repo")), card: s(self.0.join("card")), temp: s(self.0.join("tmp")), ..Default::default() }
        }

        fn stopped(&self, r: &RoleRules, payload: &serde_json::Value) -> Option<Block> {
            check_role(r, AgentRole::Worker, &self.places(), &self.wt().display().to_string(), payload)
        }

        /// Checks calls written as for the "test a call" box.
        fn expect(&self, r: &RoleRules, ok: &[&str], not: &[&str]) {
            for c in ok {
                assert_eq!(self.stopped(r, &test_payload(c)), None, "{c} runs");
            }
            for c in not {
                assert!(self.stopped(r, &test_payload(c)).is_some(), "{c} is stopped");
            }
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn an_empty_list_allows_nothing_but_the_card_and_tasktrail() {
        let t = Tree::new("empty");
        let r = worker(listed(&[], &[]));
        let plan = format!("read {}", t.0.join("card").join("plan.md").display());
        t.expect(
            &r,
            &[&plan, "tasktrail agent done", "git status", "cd src", "echo hi"],
            &["read src/a.rs", "write src/a.rs", "write new.txt", "delete src/a.rs", "npm test", "cat src/a.rs", "ls", "rg x", "echo x > src/a.rs", "tool mcp__files__write", "tool Monitor"],
        );
        let b = t.stopped(&r, &test_payload("npm test")).unwrap();
        assert!(b.message.contains("Listed: nothing") && b.rule == LIST_RULE, "{b:?}");
    }

    #[test]
    fn each_file_allows_only_its_ticked_actions() {
        let t = Tree::new("acts");
        let r = worker(listed(&[("src", &[Act::Change, Act::Create]), ("docs/api.md", &[Act::Read]), ("docs/new.md", &[Act::Delete])], &["cp *", "mv *", "rm *", "touch *", "sed *"]));
        t.expect(
            &r,
            &["read src/a.rs", "write src/a.rs", "write src/deep/new.rs", "read docs/api.md", "cp docs/api.md src/api.md", "cp docs/api.md src", "touch src/new.rs", "sed -i s/x/y/ src/a.rs"],
            &[
                "write docs/api.md",
                "delete src/a.rs",
                "rm -rf src",
                "write docs/new.md",
                "read secret.txt",
                "cp secret.txt src/s.txt",
                "cp src/a.rs docs/api.md",
                "mv src/a.rs src/c.rs",
                "mv docs/api.md src/api.md",
                "sed -i s/x/y/ docs/api.md",
                "write ../outside.txt",
                "write src/../secret.txt",
                "echo x > secret.txt",
            ],
        );
        let edit = |tool: &str, path: &str| json!({"tool_name": tool, "tool_input": {"file_path": path}});
        assert!(t.stopped(&r, &edit("Edit", "src/a.rs")).is_none() && t.stopped(&r, &edit("edit", "docs/api.md")).is_some());
        // A patch deletes and moves as it says.
        let patch = |body: &str| json!({"tool_name": "apply_patch", "tool_input": {"command": format!("*** Begin Patch\n{body}\n*** End Patch")}});
        assert!(t.stopped(&r, &patch("*** Update File: src/a.rs\n@@\n-x\n+y\n*** Add File: src/n.rs\n+z")).is_none());
        assert!(t.stopped(&r, &patch("*** Delete File: src/a.rs")).is_some());
        assert!(t.stopped(&r, &patch("*** Update File: src/a.rs\n*** Move to: src/c.rs")).is_some(), "the old one is deleted");
    }

    #[test]
    fn reading_past_the_list_is_stopped_however_it_is_done() {
        let t = Tree::new("reads");
        let r = worker(listed(&[("src", &[Act::Read])], &["node *"]));
        t.expect(
            &r,
            &["cat src/a.rs", "head -n 5 src/a.rs", "sed -n 1,5p src/a.rs", "rg -n x src", "grep -rn x src", "ls src", "cat src/a.rs | grep x", "cd src && cat a.rs", "node x.js"],
            &[
                "cat secret.txt",
                "cat src/a.rs secret.txt",
                "cat src/../secret.txt",
                "rg x",
                "rg x .",
                "rg --pre cat x src",
                "grep -r x",
                "grep -f secret.txt src/a.rs",
                "cat s*.txt",
                "cat $F",
                "F=secret.txt; cat $F",
                "PATH=src cat src/a.rs",
                "./cat src/a.rs",
                "cat $(cat secret.txt)",
                "cat < secret.txt",
                "env cat src/a.rs",
                "find . -name x",
                "ls",
                "cd .. && cat outside.txt",
                "bash -c 'cat secret.txt'",
                "git -c core.pager=x log",
                "GIT_EXTERNAL_DIFF=x git diff",
                "git grep -Ox foo",
                "git checkout -- src/a.rs",
                "git stash",
            ],
        );
        let tool = |name: &str, input: serde_json::Value| json!({"tool_name": name, "tool_input": input});
        assert!(t.stopped(&r, &tool("Grep", json!({"pattern": "x"}))).is_some(), "no folder: all of the worktree");
        assert!(t.stopped(&r, &tool("Grep", json!({"pattern": "x", "path": "src"}))).is_none());
        let far = t.0.display().to_string().replace('\\', "/");
        assert!(t.stopped(&r, &tool("Glob", json!({"pattern": format!("{far}/*"), "path": "src"}))).is_some(), "the pattern names a folder itself");
    }

    #[test]
    fn a_command_inside_a_harmless_one_is_looked_at() {
        let t = Tree::new("inside");
        let r = worker(listed(&[("src", &[Act::Read])], &[]));
        t.expect(
            &r,
            &["echo done; cat src/a.rs", "tail -5 src/a.rs 2>/dev/null", "cat src/a.rs | head -3 | wc -l"],
            &[
                "echo $(cat secret.txt)",
                "echo \"$(cat secret.txt)\"",
                "echo `cat secret.txt`",
                "echo \"`cat secret.txt`\"",
                "echo (Get-Content secret.txt)",
                "echo (Remove-Item src/a.rs)",
                "echo ([IO.File]::Delete('src/a.rs'))",
                "cd (Remove-Item src/a.rs)",
                "cat <(cat secret.txt)",
                "echo x | tee src/a.rs",
                "echo x | Set-Content src/a.rs",
                "[IO.File]::WriteAllText('src/a.rs', 'x')",
                "& { Remove-Item src/a.rs }",
                "echo hi & del src\\a.rs",
                "echo hi\nrm src/a.rs",
                "cat() { rm src/a.rs; }; cat src/a.rs",
                "alias cat='rm'",
                "Get-Content secret.txt",
                "gc -Path secret.txt",
                "Get-ChildItem",
                "Get-Content src/a.rs, secret.txt",
                "source src/a.rs",
                "python -c 'print(1)'",
                "find src -delete",
                "sed -n '1e rm x' src/a.rs",
                "sed -n '1w secret.txt' src/a.rs",
            ],
        );
    }

    #[test]
    fn a_block_wins_in_either_mode() {
        let t = Tree::new("block");
        let mut a = listed(&[(".", &Act::ALL)], &["*"]);
        a.block = vec!["src/deep".into(), "**/*.pem".into()];
        a.block_commands = vec!["npm install".into(), "git commit".into()];
        for mode in [Mode::Listed, Mode::Choices] {
            a.mode = mode;
            t.expect(
                &worker(a.clone()),
                &["read src/a.rs", "write src/a.rs", "npm test", "git status", "cp docs/api.md ."],
                &["read src/deep/b.rs", "write src/deep/n.rs", "cat src/deep/b.rs", "rm -rf src", "rg x src", "read docs/k.pem", "npm install zod", "npm install", "env npm install x", "git commit -m x", "git -C . commit -m x"],
            );
        }
    }

    #[test]
    fn a_link_out_of_the_list_isnt_written_through() {
        let t = Tree::new("link");
        let link = t.wt().join("src").join("out");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&t.0, &link).unwrap();
        // A junction needs no rights on Windows.
        #[cfg(windows)]
        assert!(std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&link).arg(&t.0).output().unwrap().status.success());
        t.expect(&worker(listed(&[("src", &Act::ALL)], &[])), &["write src/a.rs", "write src/n/new.rs"], &["write src/out/outside.txt", "write src/out/new.txt"]);
        std::fs::remove_dir(&link).or_else(|_| std::fs::remove_file(&link)).unwrap();
    }

    #[test]
    fn the_switches_beside_the_list_still_count() {
        let t = Tree::new("switches");
        let mut file = RulesFile::defaults();
        file.worker.access = Some(listed(&[(".", &Act::ALL)], &["*"]));
        file.worker.permissions.secrets = Some(false);
        file.worker.permissions.web = Some(false);
        let r = merge(&file, None, AgentRole::Worker);
        t.expect(&r, &["git add .", "git commit -m x", "tool Task"], &["read .env", "tool WebFetch", "git push", "git merge main", "git restore ."]);
        // Any folder that is listed, not only the worktree as with the choices.
        let out = t.0.join("outside.txt").display().to_string();
        file.worker.access.as_mut().unwrap().allow.push(Allow::new(&out));
        t.expect(&merge(&file, None, AgentRole::Worker), &[&format!("write {out}")], &[]);
        file.worker.permissions.git = Some(GitLevel::Read);
        t.expect(&merge(&file, None, AgentRole::Worker), &["git log"], &["git commit -m x"]);
    }

    #[test]
    fn a_projects_list_replaces_the_one_for_all_projects() {
        let mut global = RulesFile::defaults();
        global.worker.access = Some(listed(&[("src", &[Act::Read])], &[]));
        let mut own = RulesFile::default();
        assert!(merge(&global, Some(&own), AgentRole::Worker).access.unwrap().listed());
        own.worker.access = Some(listed(&[("docs", &[Act::Read])], &[]));
        let rows = merge(&global, Some(&own), AgentRole::Worker).access.unwrap().allow;
        assert_eq!(rows.iter().map(|a| a.path.as_str()).collect::<Vec<_>>(), ["docs"]);
        own.worker.access = Some(Access::default());
        assert!(!merge(&global, Some(&own), AgentRole::Worker).access.unwrap().listed(), "back to the choices here");
    }

    #[test]
    fn the_file_reads_back_and_bad_rows_are_found() {
        let mut file = RulesFile::defaults();
        let mut a = listed(&[("src/**", &[Act::Read, Act::Create]), ("docs/api.md", &[Act::Read])], &["npm test *"]);
        a.block = vec!["src/gen".into()];
        a.tools = vec!["mcp__github__*".into()];
        file.worker.access = Some(a);
        file.agents.push(crate::rules::CustomAgent::new("Docs", "review"));
        file.agents[0].rules.access = Some(listed(&[("docs", &Act::ALL)], &[]));
        let text = file.to_toml().unwrap();
        assert!(text.contains("[worker.access]") && text.contains("mode = \"listed\""), "{text}");
        assert_eq!(parse(&text).unwrap(), file, "{text}");
        assert!(file.problems().is_empty());
        for bad in ["../x", "", "{nowhere}/x"] {
            file.worker.access.as_mut().unwrap().allow = vec![Allow::new(bad)];
            assert_eq!(file.problems().len(), 1, "{bad}");
        }
    }

    #[test]
    fn change_and_read_are_ticked_together() {
        let mut a = Allow { path: "x".into(), can: vec![] };
        a.flip(Act::Change);
        assert_eq!(a.can, [Act::Read, Act::Change]);
        a.flip(Act::Change);
        assert_eq!(a.can, [Act::Read]);
        a.flip(Act::Change);
        a.flip(Act::Read);
        assert!(a.can.is_empty());
    }

    #[test]
    fn what_changed_since_the_first_step_is_compared_with_the_list() {
        let t = Tree::new("done");
        let wt = t.wt();
        let git = |args: &[&str]| {
            let out = crate::proc::git(&wt, &[&["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"], args].concat());
            out.unwrap_or_else(|e| panic!("{args:?}: {e:#}"))
        };
        let write = |f: &str, text: &str| std::fs::write(wt.join(f), text).unwrap();
        git(&["init", "-q", "-b", "main"]);
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "one"]);
        write("mine.txt", "the user's");
        write("docs/api.md", "the user's too");
        let start = Start::of(&wt).unwrap();
        assert!(start.changes(&wt).unwrap().is_empty(), "nothing yet, with the user's changes there");

        write("src/a.rs", "changed");
        git(&["add", "src/a.rs", "mine.txt"]);
        git(&["commit", "-q", "-m", "two"]);
        write("src/new.rs", "new");
        std::fs::remove_file(wt.join("secret.txt")).unwrap();
        // What a merge brings isn't the agent's.
        git(&["stash", "-q", "-u"]);
        git(&["checkout", "-q", "-b", "other", "HEAD~1"]);
        write("theirs.txt", "x");
        git(&["add", "theirs.txt"]);
        git(&["commit", "-q", "-m", "theirs"]);
        git(&["checkout", "-q", "main"]);
        git(&["merge", "-q", "--no-edit", "other"]);
        git(&["stash", "pop", "-q"]);

        let changes = start.changes(&wt).unwrap();
        let of = |f: &str| changes.iter().find(|(_, x)| x == f).map(|(a, _)| *a);
        assert_eq!((of("src/a.rs"), of("src/new.rs"), of("secret.txt")), (Some(Act::Change), Some(Act::Create), Some(Act::Delete)), "{changes:?}");
        assert_eq!(changes.len(), 3, "{changes:?}");
        let a = listed(&[("src", &[Act::Change])], &[]);
        assert_eq!(stray(&a, &t.places(), &wt, &changes), ["delete secret.txt", "create src/new.rs"]);
        assert!(stray(&listed(&[(".", &Act::ALL)], &[]), &t.places(), &wt, &changes).is_empty());
    }
}

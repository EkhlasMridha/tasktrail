//! An agent's basic permissions (PLAN.md, section 25): what it may write, read and run, as
//! a few choices instead of raw rules. TaskTrail turns them into the named rules the guard
//! checks ([`generated`]); a rule a file spells out by hand that is exactly what a choice
//! makes is read back as that choice ([`recognize`]), so older rules files keep working.

use serde::{Deserialize, Serialize};

use crate::model::AgentRole;
use crate::rules::{Rule, RuleKind};

/// Where the agent may write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteLevel {
    /// Only its own notes: the plan (Planner), the review (Reviewer), else the temp folder.
    Notes,
    /// Its worktree and the temp folder.
    Worktree,
    Anywhere,
}

/// Where the agent may read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadLevel {
    /// The project's checkout, its worktree, the card's folder and the temp folder.
    Project,
    Anywhere,
}

/// Which shell commands run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShellLevel {
    /// Commands that only read.
    Read,
    /// Those, and the project's test, lint and build commands.
    Test,
    Any,
}

/// What the agent may do with git. Agents never push, whatever this says (the pre-push
/// hook, PLAN.md 23.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitLevel {
    /// status, log, diff, show and the like.
    Read,
    /// Commits on its branch; no merging, rebasing or switching branches.
    Commit,
    /// Also merge, rebase and cherry-pick on its branch.
    Merge,
    Any,
}

impl WriteLevel {
    pub const ALL: [WriteLevel; 3] = [WriteLevel::Notes, WriteLevel::Worktree, WriteLevel::Anywhere];

    pub fn label(self, role: AgentRole) -> &'static str {
        match (self, role) {
            (WriteLevel::Notes, AgentRole::Planner) => "only its plan",
            (WriteLevel::Notes, AgentRole::Reviewer) => "only its review",
            (WriteLevel::Notes, _) => "no files (notes in temp only)",
            (WriteLevel::Worktree, _) => "its task's worktree",
            (WriteLevel::Anywhere, _) => "any folder",
        }
    }
}

impl ReadLevel {
    pub const ALL: [ReadLevel; 2] = [ReadLevel::Anywhere, ReadLevel::Project];

    pub fn label(self) -> &'static str {
        match self {
            ReadLevel::Project => "the project only",
            ReadLevel::Anywhere => "any folder",
        }
    }
}

impl ShellLevel {
    pub const ALL: [ShellLevel; 3] = [ShellLevel::Read, ShellLevel::Test, ShellLevel::Any];

    pub fn label(self) -> &'static str {
        match self {
            ShellLevel::Read => "only commands that read",
            ShellLevel::Test => "reading, tests, lint and builds",
            ShellLevel::Any => "any command",
        }
    }
}

impl GitLevel {
    pub const ALL: [GitLevel; 4] = [GitLevel::Read, GitLevel::Commit, GitLevel::Merge, GitLevel::Any];

    pub fn label(self) -> &'static str {
        match self {
            GitLevel::Read => "only look",
            GitLevel::Commit => "look and commit",
            GitLevel::Merge => "commit, merge and rebase",
            GitLevel::Any => "do anything except push",
        }
    }
}

/// The choices as a rules file keeps them. A choice left out means no limit in the file
/// for all projects, and "as for all projects" in a project's file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Permissions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub write: Option<WriteLevel>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read: Option<ReadLevel>,
    /// May read secret files (.env, keys).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secrets: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell: Option<ShellLevel>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git: Option<GitLevel>,
    /// May fetch from and search the web.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web: Option<bool>,
}

/// The choices in effect: every one decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Resolved {
    pub write: WriteLevel,
    pub read: ReadLevel,
    pub secrets: bool,
    pub shell: ShellLevel,
    pub git: GitLevel,
    pub web: bool,
}

impl Permissions {
    pub fn is_empty(&self) -> bool {
        *self == Permissions::default()
    }

    /// These choices, with `base`'s where these leave one out.
    pub fn over(&self, base: &Permissions) -> Permissions {
        Permissions {
            write: self.write.or(base.write),
            read: self.read.or(base.read),
            secrets: self.secrets.or(base.secrets),
            shell: self.shell.or(base.shell),
            git: self.git.or(base.git),
            web: self.web.or(base.web),
        }
    }

    /// Every choice decided: one left out is no limit.
    pub fn resolve(&self) -> Resolved {
        Resolved {
            write: self.write.unwrap_or(WriteLevel::Anywhere),
            read: self.read.unwrap_or(ReadLevel::Anywhere),
            secrets: self.secrets.unwrap_or(true),
            shell: self.shell.unwrap_or(ShellLevel::Any),
            git: self.git.unwrap_or(GitLevel::Any),
            web: self.web.unwrap_or(true),
        }
    }

    /// What a new agent of the user's starts with: it reads, runs read and test commands,
    /// uses git to read, and writes only to the temp folder.
    pub fn for_new_agent() -> Permissions {
        Permissions { write: Some(WriteLevel::Notes), shell: Some(ShellLevel::Test), git: Some(GitLevel::Read), ..Default::default() }
    }
}

// --- the rules they make ---------------------------------------------------------------

/// What an agent given a card on a board without one may do at most with the code there
/// (PLAN.md, 45): read it, and run read and test commands. Its own rules come on top.
pub fn reading_only(role: AgentRole) -> Vec<Rule> {
    let mut out = generated(role, &Permissions::for_new_agent().resolve());
    for r in &mut out {
        r.name = format!("read-only here: {}", r.name);
        r.message = format!("You are the {}, and on this board the code is only read. Put what you would change into your report (`tasktrail agent send`).", role.name());
    }
    out
}

const READ_CMDS: &[&str] = &[
    "cd *", "pwd", "ls *", "dir *", "tree *", "cat *", "type *", "head *", "tail *", "wc *", "nl *", "sort *", "uniq *", "cut *", "diff *", "file *",
    "stat *", "du *", "echo *", "printf *", "which *", "where *", "realpath *", "basename *", "dirname *", "true", "sed -n *", "jq *", "rg *",
    "grep *", "egrep *", "fgrep *", "fd *", "find *", "git *", "Get-ChildItem *", "Get-Content *", "Select-String *", "Get-Location", "Test-Path *",
    "Resolve-Path *",
];

const TEST_CMDS: &[&str] = &[
    "cargo test*", "cargo check*", "cargo clippy*", "cargo build*", "cargo fmt --check*", "cargo nextest *", "npm test*", "npm run test*",
    "npm run lint*", "npm run typecheck*", "npm run type-check*", "npm run check*", "npm run build*", "yarn test*", "yarn lint*", "yarn typecheck*",
    "yarn build*", "pnpm test*", "pnpm lint*", "pnpm typecheck*", "pnpm build*", "npx tsc *", "npx jest*", "npx vitest*", "npx eslint *",
    "npx playwright test*", "pytest*", "python -m pytest*", "py -m pytest*", "go test *", "go vet *", "dotnet test*", "dotnet build*", "mvn test*",
    "gradle test*", "./gradlew test*", "gradlew test*", "make test*", "make check*",
];

const FIND_WRITES: &[&str] = &["find * -delete*", "find * -exec*", "find * -ok*", "find * -fprint*"];

pub(crate) const GIT_READ: &[&str] = &[
    "status *", "log *", "diff *", "show *", "blame *", "grep *", "ls-files *", "ls-tree *", "rev-parse *", "rev-list *", "merge-base *",
    "describe *", "shortlog *", "cat-file *", "branch", "branch --list *", "branch -a *", "branch -r *", "branch -v *", "branch -vv *",
    "branch --show-current", "remote -v", "tag -l *", "tag --list *", "stash list *", "config --get *", "config --list *", "reflog show *",
];

/// Leaving the task branch, and undoing work: never, below "any".
const GIT_STAY: &[&str] =
    &["reset --hard *", "switch *", "checkout -b *", "checkout -B *", "branch -d *", "branch -D *", "branch -m *", "branch -M *", "worktree *", "clean *"];

const SECRETS: &[&str] = &["**/.env", "**/.env.*", "**/*.pem", "**/*.key", "**/*.p12", "**/id_rsa*", "**/id_ed25519*"];

const WEB_TOOLS: &[&str] = &["WebFetch", "WebSearch", "web_fetch", "web_search"];

fn strings(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

fn rule(name: &str, kind: RuleKind, deny: Vec<String>, only: Vec<String>, message: String) -> Rule {
    Rule { name: name.into(), kind, deny, only, message, off: false }
}

fn write_rule(role: AgentRole, level: WriteLevel) -> Option<Rule> {
    let who = role.name();
    Some(match (level, role) {
        (WriteLevel::Anywhere, _) => return None,
        (WriteLevel::Notes, AgentRole::Planner) => rule(
            "plan only",
            RuleKind::Write,
            vec![],
            strings(&["{card}/plan.md"]),
            "You are the Planner and write no files: put the change you would make into the plan, and send the plan with `tasktrail agent send`.".into(),
        ),
        (WriteLevel::Notes, AgentRole::Reviewer) => rule(
            "review only",
            RuleKind::Write,
            vec![],
            strings(&["{card}/review.md", "{temp}/**"]),
            "You are the Reviewer and don't change code: put what needs changing into your review, and send the card back with it (`tasktrail agent send-back --to wip --findings -`).".into(),
        ),
        (WriteLevel::Notes, _) => rule(
            "no changes",
            RuleKind::Write,
            vec![],
            strings(&["{temp}/**"]),
            format!("You are the {who} and don't change code: put what you found into what you send (your report, or your findings)."),
        ),
        (WriteLevel::Worktree, _) => rule(
            "stay in the worktree",
            RuleKind::Write,
            vec![],
            strings(&["{worktree}/**", "{temp}/**"]),
            format!("You are the {who}: write only inside your worktree ({{worktree}})."),
        ),
    })
}

fn shell_rule(role: AgentRole, level: ShellLevel) -> Option<Rule> {
    let who = role.name();
    let (name, only, message) = match (level, role) {
        (ShellLevel::Any, _) => return None,
        (ShellLevel::Read, AgentRole::Planner) => {
            ("read-only commands", strings(READ_CMDS), "You are the Planner: only commands that read run. Put anything that needs changing or running into the plan.".to_string())
        }
        (ShellLevel::Read, _) => (
            "read-only commands",
            strings(READ_CMDS),
            format!("You are the {who}: only commands that read run. If something else needs running, tell the user; they can allow it in the {who}'s rules."),
        ),
        (ShellLevel::Test, AgentRole::Reviewer) => (
            "read and test commands",
            strings(&[READ_CMDS, TEST_CMDS].concat()),
            "You are the Reviewer: only commands that read, and the project's test and check commands, run. If you need another check, say so in your review; the user can allow it in the Reviewer's rules.".to_string(),
        ),
        (ShellLevel::Test, AgentRole::Custom(_)) => (
            "read and test commands",
            strings(&[READ_CMDS, TEST_CMDS].concat()),
            format!("You are the {who}: only commands that read, and the project's test and check commands, run. If you need another check, say so in your findings; the user can allow it in the {who}'s rules."),
        ),
        (ShellLevel::Test, _) => (
            "read and test commands",
            strings(&[READ_CMDS, TEST_CMDS].concat()),
            format!("You are the {who}: only commands that read, and the project's test and check commands, run. If you need another, tell the user; they can allow it in the {who}'s rules."),
        ),
    };
    Some(rule(name, RuleKind::Shell, strings(FIND_WRITES), only, message))
}

fn git_rule(role: AgentRole, level: GitLevel) -> Option<Rule> {
    let who = role.name();
    Some(match (level, role) {
        (GitLevel::Any, _) => return None,
        (GitLevel::Read, AgentRole::Planner | AgentRole::Worker) => rule(
            "read-only git",
            RuleKind::Git,
            vec![],
            strings(GIT_READ),
            if role == AgentRole::Planner {
                "You are the Planner: git only reads here (status, log, diff, show, blame, ...). No commits, branches or other changes.".into()
            } else {
                format!("You are the {who}: git only reads here (status, log, diff, show, blame, ...). No commits, branches or other changes.")
            },
        ),
        (GitLevel::Read, _) => rule(
            "read-only git",
            RuleKind::Git,
            vec![],
            strings(GIT_READ),
            format!("You are the {who}: git only reads here (status, log, diff, show, ...). The Worker makes the commits; send the card back with what needs changing."),
        ),
        (GitLevel::Commit, _) => rule(
            "no pushing or merging",
            RuleKind::Git,
            [strings(&["push *", "merge *", "rebase *"]), strings(GIT_STAY)].concat(),
            vec![],
            format!("You are the {who}: stay on your task branch. TaskTrail does the merging and the user pushes, so don't push, merge, rebase, reset --hard, clean or switch branches."),
        ),
        (GitLevel::Merge, _) => rule(
            "no pushing",
            RuleKind::Git,
            [strings(&["push *"]), strings(GIT_STAY)].concat(),
            vec![],
            format!("You are the {who}: you may commit, merge and rebase on your task branch, but stay on it: don't push, reset --hard, clean or switch branches. The user pushes."),
        ),
    })
}

fn read_rule(role: AgentRole, level: ReadLevel) -> Option<Rule> {
    let who = role.name();
    match level {
        ReadLevel::Anywhere => None,
        ReadLevel::Project => Some(rule(
            "the project only",
            RuleKind::Read,
            vec![],
            strings(&["{worktree}/**", "{repo}/**", "{card}/**", "{temp}/**"]),
            format!("You are the {who}: read only inside the project ({{repo}}), your worktree and the card's folder."),
        )),
    }
}

fn secrets_rule(role: AgentRole, allowed: bool) -> Option<Rule> {
    let who = role.name();
    (!allowed).then(|| {
        rule(
            "no secret files",
            RuleKind::Read,
            strings(SECRETS),
            vec![],
            format!("You are the {who}: secret files (.env, keys) are not for agents. Ask the user for what you need from them."),
        )
    })
}

fn web_rule(role: AgentRole, allowed: bool) -> Option<Rule> {
    let who = role.name();
    (!allowed).then(|| rule("no web", RuleKind::Tool, strings(WEB_TOOLS), vec![], format!("You are the {who}: no web access here; work from the code and the card.")))
}

/// The agent's permissions in one plain sentence, for the rules screen (PLAN-29, 29.6):
/// "The Worker can change its worktree, run reading, test and build commands, commit, read
/// the project only; no secret files, no web."
pub fn summary(role: AgentRole, p: &Resolved) -> String {
    let write = match (p.write, role) {
        (WriteLevel::Notes, AgentRole::Planner) => "change only its plan".to_string(),
        (WriteLevel::Notes, AgentRole::Reviewer) => "change only its review".to_string(),
        (WriteLevel::Notes, _) => "change no files".to_string(),
        (WriteLevel::Worktree, _) => "change its worktree".to_string(),
        (WriteLevel::Anywhere, _) => "change files anywhere".to_string(),
    };
    let shell = match p.shell {
        ShellLevel::Read => "run only commands that read",
        ShellLevel::Test => "run reading, test and build commands",
        ShellLevel::Any => "run any command",
    };
    let git = match p.git {
        GitLevel::Read => "only look at git",
        GitLevel::Commit => "commit",
        GitLevel::Merge => "commit, merge and rebase",
        GitLevel::Any => "use git for anything but pushing",
    };
    let read = match p.read {
        ReadLevel::Project => "read the project only",
        ReadLevel::Anywhere => "read any folder",
    };
    let mut no = vec![];
    if !p.secrets {
        no.push("no secret files");
    }
    if !p.web {
        no.push("no web");
    }
    let tail = if no.is_empty() { String::new() } else { format!("; {}", no.join(", ")) };
    format!("The {} can {write}, {shell}, {git}, {read}{tail}.", role.name())
}

/// The choice on the rules screen a generated rule comes from, with its value, for the
/// "Stopped by" notices: `the Git choice (only look)`. `None` for a rule written by hand.
pub fn choice_of(rule: &str) -> Option<&'static str> {
    Some(match rule {
        "plan only" => "the Files choice (only its plan)",
        "review only" => "the Files choice (only its review)",
        "no changes" => "the Files choice (no files)",
        "stay in the worktree" => "the Files choice (its task's worktree)",
        "read-only commands" => "the Commands choice (only commands that read)",
        "read and test commands" => "the Commands choice (reading, tests, lint and builds)",
        "read-only git" => "the Git choice (only look)",
        "no pushing or merging" => "the Git choice (look and commit)",
        "no pushing" => "the Git choice (commit, merge and rebase)",
        "the project only" => "the Reading choice (the project only)",
        "no secret files" => "the Secret files choice (off)",
        "no web" => "the Web choice (off)",
        crate::access::GIT_RULE => "the Git choice (with an access list: look and commit)",
        crate::access::LIST_RULE => "the access list (it isn't on it)",
        crate::access::READ_ONLY_RULE => "a read-only file of the access list",
        crate::access::BLOCK_RULE => "a blocked row of the access list",
        crate::rules::CARDS_RULE => "the Work on cards choice",
        crate::rules::REMOVAL_RULE => "TaskTrail (it isn't clear what it removes)",
        crate::browser::OFF_RULE => "the browser setting (off)",
        crate::browser::TURN_RULE => "the browser's turns",
        crate::browser::SITES_RULE => "the test hosts setting",
        _ => return None,
    })
}

/// How a "Stopped by" notice names the rule: by its choice when it comes from one.
pub fn stopped_by(rule: &str) -> String {
    match choice_of(rule) {
        Some(c) => c.to_string(),
        None => format!("\"{rule}\""),
    }
}

/// The rules the choices make, in a fixed order: write, commands, git, read, secrets, web.
pub fn generated(role: AgentRole, p: &Resolved) -> Vec<Rule> {
    [
        write_rule(role, p.write),
        shell_rule(role, p.shell),
        git_rule(role, p.git),
        read_rule(role, p.read),
        secrets_rule(role, p.secrets),
        web_rule(role, p.web),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// A write rule as older versions spelled it out in the rules file: only its message differed.
fn old_write_rule(role: AgentRole, level: WriteLevel) -> Option<Rule> {
    let message = match (level, role) {
        (WriteLevel::Notes, AgentRole::Planner) => "You are the Planner and don't change code: the plan ({card}/plan.md) is the only file you write. Put the change you would make into the plan.",
        (WriteLevel::Notes, AgentRole::Reviewer) => {
            "You are the Reviewer and don't change code: your review ({card}/review.md) is the only file you write. Put what needs changing into the review and send the card back."
        }
        _ => return None,
    };
    write_rule(role, level).map(|r| Rule { message: message.into(), ..r })
}

/// Rules spelled out by hand that are exactly what a choice makes become that choice; the
/// rest stay as they are. A choice already made is kept.
pub fn recognize(role: AgentRole, permissions: &mut Permissions, rules: &mut Vec<Rule>) {
    rules.retain(|r| {
        if r.off {
            return true;
        }
        macro_rules! try_level {
            ($field:ident, $all:expr, $make:ident) => {
                if permissions.$field.is_none() {
                    if let Some(level) = $all.into_iter().find(|l| $make(role, *l).as_ref() == Some(r)) {
                        permissions.$field = Some(level);
                        return false;
                    }
                }
            };
        }
        try_level!(write, WriteLevel::ALL, write_rule);
        try_level!(write, WriteLevel::ALL, old_write_rule);
        try_level!(shell, ShellLevel::ALL, shell_rule);
        try_level!(git, GitLevel::ALL, git_rule);
        try_level!(read, ReadLevel::ALL, read_rule);
        try_level!(secrets, [false], secrets_rule);
        try_level!(web, [false], web_rule);
        true
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choices_left_out_are_no_limit_and_project_choices_win() {
        let none = Permissions::default().resolve();
        assert!(generated(AgentRole::Worker, &none).is_empty(), "nothing chosen: nothing limited");
        let global = Permissions { write: Some(WriteLevel::Worktree), git: Some(GitLevel::Commit), ..Default::default() };
        let here = Permissions { git: Some(GitLevel::Merge), web: Some(false), ..Default::default() };
        let r = here.over(&global).resolve();
        assert_eq!((r.write, r.git, r.web, r.shell), (WriteLevel::Worktree, GitLevel::Merge, false, ShellLevel::Any));
        let names: Vec<String> = generated(AgentRole::Worker, &r).into_iter().map(|r| r.name).collect();
        assert_eq!(names, ["stay in the worktree", "no pushing", "no web"]);
    }

    #[test]
    fn the_rules_they_make_stop_what_they_say() {
        use crate::rules::{check, test_payload, Places};
        let places = Places { reads_only: false, curl: false, worktree: "/ws/task".into(), repo: "/ws/repo".into(), card: "/data/cards/TT-1".into(), temp: "/tmp".into(), home: "/home/u".into(), tasktrail: String::new(), apps: vec![] };
        let p = Resolved { write: WriteLevel::Worktree, read: ReadLevel::Project, secrets: false, shell: ShellLevel::Any, git: GitLevel::Commit, web: false };
        let rules = generated(AgentRole::Worker, &p);
        let stops = |call: &str| check(&rules, &places, "/ws/task", &test_payload(call)).map(|b| b.rule);
        assert_eq!(stops("read /ws/repo/src/a.rs"), None);
        assert_eq!(stops("read /etc/passwd").as_deref(), Some("the project only"));
        assert_eq!(stops("read /ws/task/.env").as_deref(), Some("no secret files"));
        assert_eq!(stops("tool WebFetch").as_deref(), Some("no web"));
        assert_eq!(stops("git commit -m x"), None);
        assert_eq!(stops("git merge main").as_deref(), Some("no pushing or merging"));
        assert_eq!(stops("write /ws/task/src/a.rs"), None);
        assert_eq!(stops("write /ws/repo/src/a.rs").as_deref(), Some("stay in the worktree"));
    }

    #[test]
    fn code_that_is_only_read_stops_an_agent_that_may_change_anything() {
        use crate::rules::{check, test_payload, Places};
        let places = Places { worktree: "/ws/repo".into(), repo: "/ws/repo".into(), temp: "/tmp".into(), ..Default::default() };
        let rules = reading_only(AgentRole::custom("Helper"));
        let stops = |call: &str| check(&rules, &places, "/ws/repo", &test_payload(call));
        for call in ["write /ws/repo/src/a.rs", "git commit -m x", "git checkout main", "rm src/a.rs"] {
            assert!(stops(call).is_some_and(|b| b.message.contains("only read")), "{call}");
        }
        for call in ["read /ws/repo/src/a.rs", "git log", "write /tmp/notes.md"] {
            assert!(stops(call).is_none(), "{call}");
        }
    }

    #[test]
    fn the_summary_reads_as_a_sentence() {
        let p = Resolved { write: WriteLevel::Worktree, read: ReadLevel::Project, secrets: false, shell: ShellLevel::Test, git: GitLevel::Commit, web: false };
        assert_eq!(summary(AgentRole::Worker, &p), "The Worker can change its worktree, run reading, test and build commands, commit, read the project only; no secret files, no web.");
        let all = Resolved { write: WriteLevel::Anywhere, read: ReadLevel::Anywhere, secrets: true, shell: ShellLevel::Any, git: GitLevel::Any, web: true };
        assert_eq!(summary(AgentRole::custom("QA"), &all), "The QA can change files anywhere, run any command, use git for anything but pushing, read any folder.");
    }

    #[test]
    fn every_generated_rule_names_its_choice() {
        for role in [AgentRole::Planner, AgentRole::Worker, AgentRole::Reviewer, AgentRole::custom("Security")] {
            for write in WriteLevel::ALL {
                for shell in ShellLevel::ALL {
                    for git in GitLevel::ALL {
                        let p = Resolved { write, read: ReadLevel::Project, secrets: false, shell, git, web: false };
                        for r in generated(role, &p) {
                            assert!(choice_of(&r.name).is_some(), "{}", r.name);
                        }
                    }
                }
            }
        }
        assert_eq!(stopped_by("read-only git"), "the Git choice (only look)");
        assert_eq!(stopped_by("my rule"), "\"my rule\"");
    }

    #[test]
    fn a_fetch_of_the_tasks_own_app_passes_no_web() {
        use crate::rules::{check, Places};
        let places = Places { curl: false, worktree: "/ws/task".into(), apps: vec!["localhost:20221".into(), "app.test:20221".into()], ..Default::default() };
        let p = Resolved { write: WriteLevel::Anywhere, read: ReadLevel::Anywhere, secrets: true, shell: ShellLevel::Any, git: GitLevel::Merge, web: false };
        let rules = generated(AgentRole::Reviewer, &p);
        let fetch = |url: &str| serde_json::json!({ "tool_name": "WebFetch", "tool_input": { "url": url, "prompt": "x" } });
        let stops = |url: &str| check(&rules, &places, "/ws/task", &fetch(url)).map(|b| b.rule);
        assert_eq!(stops("http://localhost:20221/orders"), None);
        assert_eq!(stops("http://APP.test:20221"), None);
        assert_eq!(stops("http://localhost:20222/").as_deref(), Some("no web"), "another port");
        assert_eq!(stops("https://example.com/").as_deref(), Some("no web"));
        let search = serde_json::json!({ "tool_name": "WebSearch", "tool_input": { "query": "localhost:20221" } });
        assert_eq!(check(&rules, &places, "/ws/task", &search).map(|b| b.rule).as_deref(), Some("no web"));
        // `tasktrail dev url` runs with the other tasktrail commands, whatever the shell rules.
        let shell = Resolved { shell: ShellLevel::Read, ..p };
        let rules = generated(AgentRole::Reviewer, &shell);
        let dev = serde_json::json!({ "tool_name": "Bash", "tool_input": { "command": "tasktrail dev url --json" } });
        assert_eq!(check(&rules, &places, "/ws/task", &dev), None);
    }

    #[test]
    fn every_generated_rule_is_recognized_back() {
        let roles = [AgentRole::Planner, AgentRole::Worker, AgentRole::Reviewer, AgentRole::custom("Security")];
        for role in roles {
            for write in WriteLevel::ALL {
                for shell in ShellLevel::ALL {
                    for git in GitLevel::ALL {
                        for read in ReadLevel::ALL {
                            let p = Resolved { write, read, secrets: false, shell, git, web: false };
                            let mut rules = generated(role, &p);
                            let mut got = Permissions::default();
                            recognize(role, &mut got, &mut rules);
                            assert!(rules.is_empty(), "{role:?} {p:?}: left {rules:?}");
                            assert_eq!(got.over(&Permissions::default()).resolve(), p, "{role:?}");
                        }
                    }
                }
            }
        }
        // A hand-written rule stays.
        let mut rules = vec![rule("no installs", RuleKind::Shell, strings(&["npm install *"]), vec![], String::new())];
        let mut got = Permissions::default();
        recognize(AgentRole::Worker, &mut got, &mut rules);
        assert_eq!((rules.len(), got.is_empty()), (1, true));
    }
}

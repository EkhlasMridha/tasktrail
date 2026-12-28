//! Small one-shot commands: `hook`, `daemon status`, `daemon stop`, `rules`.

use std::io::Read;
use std::time::Duration;

use anyhow::{Context, Result};
use tasktrail_client::conn::{self, Connected};
use tasktrail_proto::{ClientKind, ClientMsg, DaemonMsg};

const TOOL_TIMEOUT: Duration = Duration::from_secs(3);

/// Forwards an agent's hook event to the daemon (Claude Code, Codex, and the opencode
/// plugin). For an agent working under rules (`TASKTRAIL_GUARD`), a `PreToolUse` is first
/// checked against the rules, and a call that breaks one is refused with the rule's message
/// (PLAN.md, 23.3). The check fails closed: if the rules can't be read, the call is refused.
/// A CLI that still asks for a permission (`PermissionRequest`) gets its answer here too, so
/// no agent waits at a prompt; only its questions to the user stay the user's.
/// Everything else never fails loudly: a hook that errors would show up in the agent's
/// session, so problems are only reported on stderr and the exit code stays 0.
pub fn hook() -> Result<()> {
    let Ok(session) = std::env::var("TASKTRAIL_SESSION") else {
        return Ok(()); // Not one of TaskTrail's sessions.
    };
    // When this hook started: its place among the agent's other hooks and commands, however
    // they arrive (PLAN-34 34.3.5).
    let stamp = tasktrail_core::model::stamp();
    let mut raw = String::new();
    let _ = std::io::stdin().take(4 * 1024 * 1024).read_to_string(&mut raw);
    let mut payload: serde_json::Value = serde_json::from_str(&raw).unwrap_or(serde_json::Value::Null);
    if payload.is_object() {
        payload["tasktrail_stamp"] = serde_json::Value::from(stamp);
    }
    let event = payload["hook_event_name"].as_str().unwrap_or("Unknown").to_string();

    if event == "PreToolUse" && std::env::var_os("TASKTRAIL_GUARD").is_some() {
        if let Some((reason, short)) = guard(&session, &payload) {
            let out = serde_json::json!({
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "permissionDecision": "deny",
                    "permissionDecisionReason": reason,
                }
            });
            println!("{out}");
            use std::io::Write;
            let _ = std::io::stdout().flush();
            if payload.is_object() {
                payload["tasktrail_blocked"] = serde_json::Value::String(short);
            }
        }
    }
    if event == "PermissionRequest" && std::env::var_os("TASKTRAIL_ANSWERS").is_some() {
        if tasktrail_core::rules::is_users_question(&payload) {
            return Ok(()); // Its Notification tells the daemon.
        }
        let refused = answer(&session, &payload);
        let decision = match &refused {
            Some((reason, _)) => serde_json::json!({"behavior": "deny", "message": reason}),
            None => serde_json::json!({"behavior": "allow"}),
        };
        println!("{}", serde_json::json!({"hookSpecificOutput": {"hookEventName": "PermissionRequest", "decision": decision}}));
        use std::io::Write;
        let _ = std::io::stdout().flush();
        if payload.is_object() {
            payload["tasktrail_answered"] = serde_json::Value::Bool(true);
            if let Some((_, short)) = refused {
                payload["tasktrail_blocked"] = serde_json::Value::String(short);
            }
        }
    }
    if event == "SessionStart" {
        let text = match payload["source"].as_str() {
            Some("compact") => about_card(&session, |exe, guard, card, dir| Some(tasktrail_core::team::after_compaction(exe, guard.role, card, dir))),
            Some("resume") => about_card(&session, |_, guard, card, dir| guard.back_on.then(|| tasktrail_core::team::back_on(guard.role, card, dir))),
            _ => None,
        };
        if let Some(text) = text {
            println!("{}", serde_json::json!({"hookSpecificOutput": {"hookEventName": "SessionStart", "additionalContext": text}}));
        }
    }
    // The opencode plugin checks its subagents' calls too, but only the agent's own are news.
    if payload["tasktrail_forward"] == serde_json::Value::Bool(false) {
        return Ok(());
    }

    let rt = crate::runtime()?;
    let result = rt.block_on(async {
        tokio::time::timeout(TOOL_TIMEOUT, async {
            let mut c = conn::connect(ClientKind::Tool, "hook", false).await?;
            c.link.send(ClientMsg::HookEvent { session, event, payload });
            round_trip(&mut c).await
        })
        .await
        .context("the daemon did not answer")?
    });
    if let Err(e) = result {
        eprintln!("tasktrail hook: {e:#}");
    }
    Ok(())
}

/// What a card's agent is told about where it is, after its conversation was compacted or
/// resumed. Read from the data folder, so it doesn't wait for the daemon.
fn about_card(session: &str, say: impl Fn(&str, &tasktrail_core::rules::GuardSession, &tasktrail_core::model::CardMeta, &std::path::Path) -> Option<String>) -> Option<String> {
    let guard = tasktrail_core::rules::GuardSession::read(&tasktrail_core::paths::daemon_dir(), session).ok()??;
    let state = tasktrail_core::store::Store::open_default().load(&guard.project).ok()?;
    let card = state.cards.get(&guard.card)?;
    let exe = guard.places.tasktrail.replace('\\', "/");
    say(&exe, &guard, card, std::path::Path::new(&guard.places.card))
}

/// Checks a tool call against the agent's rules: `None` when it may run, else what the
/// agent is told and a short line for the card's timeline.
fn guard(session: &str, payload: &serde_json::Value) -> Option<(String, String)> {
    checked(session, |guard| guard.check(payload))
}

/// Decides a permission request: `None` allows it. Commit & log works under no rules, so
/// there only an unclear removal is refused.
fn answer(session: &str, payload: &serde_json::Value) -> Option<(String, String)> {
    if std::env::var_os("TASKTRAIL_GUARD").is_some() {
        return checked(session, |guard| guard.answer(payload));
    }
    if payload["tool_name"].as_str().is_none_or(str::is_empty) {
        return Some(("Stopped by TaskTrail: it couldn't read what this step does. Tell the user.".into(), "a permission request it couldn't read".into()));
    }
    let places = tasktrail_core::rules::Places::default().with_machine();
    tasktrail_core::rules::unclear_removal(&places, payload).map(|b| (format!("Stopped by TaskTrail: `{}`. {}", b.subject, b.message), b.short()))
}

fn checked(
    session: &str,
    check: impl Fn(&tasktrail_core::rules::GuardSession) -> Result<Option<tasktrail_core::rules::Block>> + std::panic::RefUnwindSafe,
) -> Option<(String, String)> {
    use tasktrail_core::rules::GuardSession;
    let checked = std::panic::catch_unwind(|| -> Result<Option<(String, String)>> {
        let guard = GuardSession::read(&tasktrail_core::paths::daemon_dir(), session)?
            .context("TaskTrail has no rules for this session")?;
        note_start(session, &guard);
        Ok(check(&guard)?.map(|b| (b.reason(guard.role), b.short())))
    });
    match checked {
        Ok(Ok(verdict)) => verdict,
        Ok(Err(e)) => Some((
            format!(
                "Stopped by TaskTrail: it couldn't check this step against the user's rules ({e:#}). \
                 Nothing runs until the rules can be read again; tell the user."
            ),
            format!("rules unreadable: {e:#}"),
        )),
        Err(_) => Some((
            "Stopped by TaskTrail: checking this step against the user's rules failed. Tell the user.".into(),
            "the rule check failed".into(),
        )),
    }
}

/// Before the first step of an agent with an access list: how its worktree is, for the look
/// at what it changed when it is done. One that can't be noted stops nothing.
fn note_start(session: &str, guard: &tasktrail_core::rules::GuardSession) {
    use tasktrail_core::access::{Access, Start};
    let daemon = tasktrail_core::paths::daemon_dir();
    if Start::path(&daemon, session).exists() || !guard.places.reads_only && guard.rules().is_ok_and(|r| r.access.as_ref().is_none_or(Access::is_plain)) {
        return;
    }
    if let Err(e) = Start::note(&daemon, session, std::path::Path::new(&guard.places.worktree)) {
        eprintln!("tasktrail hook: the worktree's state wasn't noted: {e:#}");
    }
}

/// Refuses `agent done` when files changed that the agent's access list doesn't allow: a
/// program it ran can change what no check of a command sees (PLAN.md, 41.2). Not in a
/// folder others work in too, where the changes may be theirs.
fn check_done() -> Result<()> {
    use tasktrail_core::access::{self, Access, Start};
    use tasktrail_core::rules::GuardSession;
    let Ok(session) = std::env::var("TASKTRAIL_SESSION") else { return Ok(()) };
    let daemon = tasktrail_core::paths::daemon_dir();
    let Some(guard) = GuardSession::read(&daemon, &session)? else { return Ok(()) };
    let list = guard.rules()?.access.filter(|a| !Access::is_plain(a));
    if list.is_none() && !guard.places.reads_only {
        return Ok(());
    }
    let Some(start) = Start::read(&daemon, &session) else { return Ok(()) };
    let same = |a: &str, b: &str| a.replace('\\', "/").eq_ignore_ascii_case(&b.replace('\\', "/"));
    let tree = &guard.places.worktree;
    let state = tasktrail_core::store::Store::open_default().load(&guard.project)?;
    let shared = state.cards.values().any(|c| c.id != guard.card && c.workspace.as_ref().is_some_and(|w| same(&w.worktree, tree)));
    if shared || same(tree, &guard.places.repo) {
        return Ok(());
    }
    let top = tasktrail_core::proc::git(std::path::Path::new(tree), &["rev-parse", "--show-toplevel"])?;
    let top = std::path::Path::new(top.trim());
    let changes = start.changes(top).context("TaskTrail couldn't compare your changes with the user's access list")?;
    let stray = match list {
        // Where the code is only read, any change is one too many.
        _ if guard.places.reads_only => access::stray(&Access { mode: access::Mode::Listed, ..Default::default() }, &guard.places, top, &changes),
        Some(list) => access::stray(&list, &guard.places, top, &changes),
        None => vec![],
    };
    if stray.is_empty() {
        return Ok(());
    }
    let more = stray.len().saturating_sub(20);
    let more = if more > 0 { format!("\n- and {more} more") } else { String::new() };
    anyhow::bail!(
        "Not done yet: files changed that the user's access list doesn't let you change:\n- {}{more}\n\
         Undo the changes you or a command you ran made there, then run done again. If you can't, or they aren't yours, \
         run `tasktrail agent stay --reason \"<which files, and why>\"`.",
        stray.iter().take(20).cloned().collect::<Vec<_>>().join("\n- ")
    );
}

/// git's `prepare-commit-msg` hook: puts the task id in front of the message
/// (PLAN.md, Step 11). Reads the data folder only, so it works without the daemon, and
/// never stops a commit.
pub fn prepare_commit_msg(args: &[String]) -> Result<()> {
    if let Err(e) = tag_commit(args) {
        eprintln!("tasktrail: commit not tagged: {e:#}");
    }
    Ok(())
}

fn tag_commit(args: &[String]) -> Result<()> {
    use tasktrail_setup::commit_hook;
    let Some(file) = args.first() else { return Ok(()) };
    let source = args.get(1).map(String::as_str);
    let here = std::env::current_dir()?;
    let repo = tasktrail_core::repo::discover(&here)?;
    let store = tasktrail_core::store::Store::open_default();
    if !store.exists(&repo.id) {
        return Ok(());
    }
    let state = store.load(&repo.id)?;
    let branch = tasktrail_core::proc::git(&repo.checkout, &["branch", "--show-current"]).ok();
    let branch = branch.as_deref().map(str::trim).filter(|b| !b.is_empty());
    let checkout = repo.checkout.display().to_string();
    let hint = std::env::var("TASKTRAIL_CARD").ok();
    let Some(id) = commit_hook::task_for(state.cards.values(), hint.as_deref(), branch, &checkout) else { return Ok(()) };
    let tag = state.meta.settings.commit.tag.replace("{id}", &id);
    let message = std::fs::read_to_string(file)?;
    if let Some(tagged) = commit_hook::tag_message(&message, source, &tag) {
        std::fs::write(file, tagged)?;
    }
    Ok(())
}

// --- agent rules (PLAN.md, section 23) -----------------------------------------------------

/// The rules files: all projects', and the current folder's project's.
fn rules_files() -> Result<(std::path::PathBuf, Option<(String, std::path::PathBuf)>)> {
    use tasktrail_core::rules;
    let store = tasktrail_core::store::Store::open_default();
    let data = store.data_dir().to_path_buf();
    let project = std::env::current_dir()
        .ok()
        .and_then(|here| tasktrail_core::repo::discover(&here).ok())
        .filter(|r| store.exists(&r.id))
        .map(|r| (r.id.clone(), rules::project_path(&data, &r.id)));
    Ok((rules::global_path(&data), project))
}

/// `tasktrail team`: the agent directory for a card (PLAN.md, 23.5).
/// `tasktrail agents`: the folder of the agents' instruction files, and what is in it.
pub fn agents() -> Result<()> {
    use tasktrail_core::agent_files;
    use tasktrail_core::model::AgentRole;
    let data = tasktrail_core::paths::data_dir();
    let dir = agent_files::ensure(&data)?;
    println!("{}", dir.display());
    for role in [AgentRole::Planner, AgentRole::Worker, AgentRole::Reviewer] {
        let state = if agent_files::read(&data, role).is_some() { "yours" } else { "TaskTrail's own (no file, or empty)" };
        println!("  {:<14}{}", agent_files::file_name(role), state);
    }
    println!("Your own agents: <name>.md. README.md there explains the placeholders.");
    Ok(())
}

pub fn team(card: Option<String>, project: Option<String>) -> Result<()> {
    let store = tasktrail_core::store::Store::open_default();
    let (project, card) = agent_card(&store, card, project, "team")?;
    print!("{}", tasktrail_core::team::directory(&store, &project, &card)?);
    Ok(())
}

/// `tasktrail channel`: what the card's agents handed to each other.
pub fn channel(card: Option<String>, only: Option<&str>, all: bool, project: Option<String>) -> Result<()> {
    let store = tasktrail_core::store::Store::open_default();
    let (project, card) = agent_card(&store, card, project, "channel")?;
    print!("{}", tasktrail_core::channel::print(&store, &project, &card, only, all)?);
    Ok(())
}

/// The text an agent gives a command: a file, or `-` for standard input.
pub fn text_from(from: &std::path::Path) -> Result<String> {
    if from.as_os_str() != "-" {
        return std::fs::read_to_string(from).with_context(|| format!("reading {}", from.display()));
    }
    let mut bytes = Vec::new();
    std::io::stdin().read_to_end(&mut bytes).context("reading standard input")?;
    // PowerShell puts a mark before what it pipes, and ends its lines its own way.
    let text = String::from_utf8(bytes).context("the text isn't UTF-8")?;
    Ok(text.trim_start_matches('\u{feff}').replace("\r\n", "\n"))
}

/// `tasktrail context`: the card's session context files (PLAN-30.md, 30.15a).
pub fn context(card: Option<String>, role: Option<String>, session: Option<u32>, project: Option<String>) -> Result<()> {
    let store = tasktrail_core::store::Store::open_default();
    let (project, card) = agent_card(&store, card, project, "context")?;
    let role = role.map(|r| tasktrail_core::model::AgentRole::custom(&r));
    print!("{}", tasktrail_core::context::print(&store, &project, &card, role, session)?);
    Ok(())
}

/// `tasktrail context <card> --kept`: a deleted card's kept session history (PLAN-32
/// 32.3.5): each kept run's context file, else where its log is.
pub fn context_kept(card: Option<String>, role: Option<String>, session: Option<u32>, project: Option<String>) -> Result<()> {
    let store = tasktrail_core::store::Store::open_default();
    let (project, card) = agent_card(&store, card, project, "context --kept")?;
    let kept = store.kept_of(&project, &card);
    if kept.is_empty() {
        anyhow::bail!("no kept session history for {card}");
    }
    let role = role.map(|r| tasktrail_core::model::AgentRole::custom(&r));
    for (dir, k) in kept {
        println!("# {} \"{}\": kept in {}\n", k.id, k.title, dir.display());
        for r in k.sessions.iter().filter(|r| role.as_ref().is_none_or(|x| *x == r.role) && session.is_none_or(|n| n == r.n)) {
            let sessions = dir.join("sessions");
            println!("## Session {} · {}", r.n, r.role.name());
            match std::fs::read_to_string(sessions.join(format!("{}.context.md", r.n))) {
                Ok(text) => println!("{text}"),
                Err(_) => println!("(no context file; its output is in {})\n", sessions.join(format!("{}.log", r.n)).display()),
            }
        }
    }
    Ok(())
}

/// `tasktrail usage`: the tokens of a task's agents, or of all the project's.
pub fn usage(card: Option<String>, by: &str, compare: bool, project: Option<String>, json: bool) -> Result<()> {
    use tasktrail_core::usage;
    let store = tasktrail_core::store::Store::open_default();
    let by = usage::By::from_key(by).with_context(|| format!("no --by {by}: {}", usage::By::KEYS.join(", ")))?;
    // Only the project is worked out here: no card means all of them.
    let (project, _) = agent_card(&store, Some(String::new()), project, "usage")?;
    let state = store.load(&project).with_context(|| format!("reading project {project}"))?;
    let cards: Vec<&tasktrail_core::model::CardMeta> = match &card {
        None => state.cards.values().collect(),
        Some(input) => {
            let number = |id: &str| id.rsplit('-').next().and_then(|n| n.parse::<u32>().ok());
            let exact: Vec<_> = state.cards.values().filter(|c| c.id.eq_ignore_ascii_case(input)).collect();
            let found = if exact.is_empty() {
                let wanted = input.parse::<u32>().ok();
                state.cards.values().filter(|c| wanted.is_some() && number(&c.id) == wanted).collect()
            } else {
                exact
            };
            match found.len() {
                0 => anyhow::bail!("no card {input} in project {project}"),
                1 => found,
                _ => anyhow::bail!("{input} is more than one card: {}", found.iter().map(|c| c.id.as_str()).collect::<Vec<_>>().join(", ")),
            }
        }
    };
    if compare {
        let groups = usage::compare(&cards);
        if json {
            println!("{}", serde_json::to_string_pretty(&groups)?);
        } else {
            print!("{}", usage::print_compare(&state.meta.name, &groups));
        }
        return Ok(());
    }
    let rows: Vec<usage::Row> = cards.iter().flat_map(|c| usage::rows(c, true)).collect();
    if json {
        println!("{}", serde_json::to_string_pretty(&rows)?);
    } else {
        let title = match (&card, cards.first()) {
            (Some(_), Some(c)) => c.id.clone(),
            _ => format!("{project} · {} task(s)", cards.iter().filter(|c| !c.sessions.is_empty()).count()),
        };
        print!("{}", usage::print(&title, &rows, by));
    }
    Ok(())
}

/// The project and card a command run by an agent is about: given, else the agent's own
/// (`TASKTRAIL_PROJECT`, `TASKTRAIL_CARD`), else the current folder's project.
fn agent_card(store: &tasktrail_core::store::Store, card: Option<String>, project: Option<String>, cmd: &str) -> Result<(String, String)> {
    let from_env = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
    let project = match project.or_else(|| from_env("TASKTRAIL_PROJECT")) {
        Some(p) => p,
        None => std::env::current_dir()
            .ok()
            .and_then(|here| tasktrail_core::repo::discover(&here).ok())
            .filter(|r| store.exists(&r.id))
            .map(|r| r.id)
            .context("no project: run it in a TaskTrail project's folder, or give --project")?,
    };
    let card = card.or_else(|| from_env("TASKTRAIL_CARD")).with_context(|| format!("which card? give its id, as in `tasktrail {cmd} TT-0001`"))?;
    Ok((project, card))
}

/// `tasktrail dev url`: where the task's app runs, checked now (PLAN-29, 29.10).
pub fn dev_url(card: Option<String>, project: Option<String>, json: bool) -> Result<()> {
    let store = tasktrail_core::store::Store::open_default();
    let (project, card) = agent_card(&store, card, project, "dev url")?;
    let rt = crate::runtime()?;
    let (urls, why) = rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(10), async {
            let mut c = conn::connect(ClientKind::Tool, "dev url", true).await?;
            c.link.send(ClientMsg::GetDevUrl { project: project.clone(), card: card.clone() });
            while let Some(msg) = c.inbox.recv().await {
                match msg {
                    DaemonMsg::DevUrl { urls, why, .. } => return Ok((urls, why)),
                    DaemonMsg::Error { message } => anyhow::bail!(message),
                    _ => {}
                }
            }
            anyhow::bail!("the daemon closed the connection")
        })
        .await
        .context("TaskTrail did not answer")?
    })?;
    match (urls, json) {
        (Some(u), true) => println!("{}", serde_json::to_string_pretty(&u)?),
        (Some(u), false) => println!("{}", u.lines().join("\n")),
        (None, true) => println!("{}", serde_json::json!({ "url": null, "why": why })),
        (None, false) => println!("{card} has no dev server address ({}).", why.unwrap_or_default()),
    }
    Ok(())
}

/// `tasktrail dev start`: the task's dev server, as r starts it. The Planner may not.
pub fn dev_start(card: Option<String>, project: Option<String>) -> Result<()> {
    // Only the Worker and the Reviewer, so an agent never starts a second server by hand.
    if let Ok(role) = std::env::var("TASKTRAIL_ROLE") {
        if role != "worker" && role != "reviewer" {
            anyhow::bail!("only the Worker and the Reviewer start the dev server: ask the user to press r");
        }
    }
    let store = tasktrail_core::store::Store::open_default();
    let (project, card) = agent_card(&store, card, project, "dev start")?;
    let rt = crate::runtime()?;
    let text = rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(120), async {
            let mut c = conn::connect(ClientKind::Tool, "dev start", true).await?;
            c.link.send(ClientMsg::RunDev { project: project.clone(), card: card.clone() });
            while let Some(msg) = c.inbox.recv().await {
                match msg {
                    DaemonMsg::Notice { text } if text.contains(card.as_str()) => return Ok(text),
                    DaemonMsg::Error { message } => anyhow::bail!(message),
                    _ => {}
                }
            }
            anyhow::bail!("the daemon closed the connection")
        })
        .await
        .context("the dev server did not start in time; run `tasktrail dev url` to see whether it runs")?
    })?;
    println!("{text}");
    Ok(())
}

pub fn rules_path() -> Result<()> {
    let (global, project) = rules_files()?;
    println!("All projects: {}", global.display());
    match project {
        Some((id, path)) => println!("This project ({id}): {}{}", path.display(), if path.exists() { "" } else { " (none yet)" }),
        None => println!("This folder is not in a TaskTrail project."),
    }
    Ok(())
}

pub fn rules_show() -> Result<()> {
    use tasktrail_core::rules::{self, RulesRole};
    let (global_path, project) = rules_files()?;
    let data = tasktrail_core::paths::data_dir();
    let global = rules::read_global(&data)?;
    let own = match &project {
        Some((_, path)) => rules::read(path)?,
        None => None,
    };
    let problems: Vec<String> = global.problems().into_iter().chain(own.iter().flat_map(|r| r.problems())).collect();
    println!("Rules: {}{}", global_path.display(), project.as_ref().map(|(_, p)| format!(" + {}", p.display())).unwrap_or_default());
    let mut roles = RulesRole::BUILT_IN.to_vec();
    roles.extend(rules::agents(&global, own.as_ref()).iter().map(|a| a.role()));
    for role in roles {
        let merged = rules::merge(&global, own.as_ref(), role);
        println!("\n{}", role.name());
        if !merged.job.trim().is_empty() {
            println!("  job: {}", merged.job.trim().lines().next().unwrap_or(""));
        }
        if let Some(a) = &merged.access {
            let summary = a.summary(role);
            if !summary.is_empty() {
                println!("  access: {summary}");
            }
            if !a.limits().is_empty() {
                println!("  limits: {}", a.limits());
            }
        }
        if merged.rules.is_empty() {
            println!("  (no rules)");
        }
        for r in &merged.rules {
            let mut what = vec![];
            if !r.only.is_empty() {
                what.push(format!("only {}", r.only.join(", ")));
            }
            if !r.deny.is_empty() {
                what.push(format!("deny {}", r.deny.join(", ")));
            }
            let what: String = what.join("; ").chars().take(160).collect();
            println!("  {} [{}]: {what}", r.label(), r.kind.key());
        }
    }
    if !problems.is_empty() {
        println!("\nProblems (agents don't start until they are fixed):");
        for p in problems {
            println!("  {p}");
        }
        std::process::exit(1);
    }
    Ok(())
}

pub fn rules_test(role: &str, call: &str) -> Result<()> {
    use tasktrail_core::rules::{self, RulesRole};
    let (global, project) = rules_files()?;
    let role = {
        let own = project.as_ref().map(|(_, p)| rules::read(p)).transpose()?.flatten();
        let agents = rules::agents(&rules::read_global(&tasktrail_core::paths::data_dir())?, own.as_ref());
        let known: Vec<RulesRole> = RulesRole::BUILT_IN.into_iter().chain(agents.iter().map(|a| a.role())).collect();
        let names = known.iter().map(|r| r.key()).collect::<Vec<_>>().join(", ");
        known.into_iter().find(|r| r.key().eq_ignore_ascii_case(role.trim())).with_context(|| format!("no agent {role}: {names}"))?
    };
    let mut merged = rules::load(&global, project.as_ref().map(|(_, p)| p.as_path()), role)?;
    let here = std::env::current_dir()?.display().to_string();
    let store = tasktrail_core::store::Store::open_default();
    let own = project.as_ref().map(|(_, p)| rules::read(p)).transpose()?.flatten();
    merged.rules.extend(rules::always_on(store.data_dir(), &tasktrail_core::paths::daemon_dir(), &rules::read_global(store.data_dir())?, own.as_ref(), role));
    let card = match &project {
        Some((id, _)) => store.card_dir(id, "CARD").display().to_string(),
        None => "CARD".into(),
    };
    let places = rules::Places { worktree: here.clone(), repo: here.clone(), card, ..Default::default() }.with_machine();
    match rules::check_role(&merged, role, &places, &here, &rules::test_payload(call)) {
        None => println!("Allowed: the {}'s rules let it run this.", role.name()),
        Some(block) => {
            println!("Stopped by {}. The agent is told:\n{}", tasktrail_core::permissions::stopped_by(&block.rule), block.reason(role));
            std::process::exit(2);
        }
    }
    Ok(())
}

/// Codex runs hooks only once the user trusts them (with /hooks). This opens Codex with
/// exactly the hooks TaskTrail gives its Codex agents, so they can be trusted once.
pub fn codex_hooks() -> Result<()> {
    use tasktrail_core::agent_cli;
    let mut argv = agent_cli::argv(tasktrail_core::model::Provider::Codex);
    for c in agent_cli::codex_hooks(&agent_cli::hook_command()) {
        argv.push("-c".into());
        argv.push(c.into());
    }
    println!("Codex opens with TaskTrail's hooks. Type /hooks, trust TaskTrail's hooks, then quit Codex (Ctrl+C twice).");
    println!("Once is enough: Codex agents on the board are then checked against your rules.\n");
    let status = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .env_remove("TASKTRAIL_SESSION")
        .env_remove("TASKTRAIL_GUARD")
        .status()
        .with_context(|| format!("starting {}", argv[0].to_string_lossy()))?;
    if !status.success() {
        anyhow::bail!("codex ended with {status}");
    }
    Ok(())
}

/// `tasktrail agent …` from an agent's session: TaskTrail answers what it will do with the
/// card, or why it won't. A refusal exits with 1 so the agent's tool shows it as one.
pub fn agent(action: tasktrail_proto::AgentAction) -> Result<()> {
    if matches!(action, tasktrail_proto::AgentAction::Done) {
        check_done()?;
    }
    println!("{}", ask(action)?);
    Ok(())
}

/// A request that goes ahead of another one: only a refusal of it is said.
pub fn agent_first(action: tasktrail_proto::AgentAction) -> Result<()> {
    ask(action).map(|_| ())
}

/// The daemon's answer; a refusal ends the command.
fn ask(action: tasktrail_proto::AgentAction) -> Result<String> {
    let session = std::env::var("TASKTRAIL_SESSION")
        .ok()
        .filter(|s| !s.is_empty())
        .context("only an agent TaskTrail started can run this (TASKTRAIL_SESSION isn't set)")?;
    // When this command started: a verdict that arrives after the turn's end still counts
    // when the agent ran it before (PLAN-34 34.3.5).
    let stamp = Some(tasktrail_core::model::stamp());
    let asks = matches!(action, tasktrail_proto::AgentAction::Ask { .. });
    // An answer takes longer, but the CLIs end a command after two minutes.
    let limit = Duration::from_secs(if asks { 100 } else { 60 });
    let rt = crate::runtime()?;
    let received = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let got = received.clone();
    let answer = rt.block_on(async {
        // TaskTrail says at once that it has the message, and answers when it has handled
        // it: under load that can take a while, so the wait is long (34.3.5 item 5).
        tokio::time::timeout(limit, async {
            let mut c = conn::connect(ClientKind::Tool, "agent", false).await?;
            c.link.send(ClientMsg::AgentEvent { session, action, stamp });
            while let Some(msg) = c.inbox.recv().await {
                match msg {
                    DaemonMsg::Received => got.store(true, std::sync::atomic::Ordering::Relaxed),
                    DaemonMsg::AgentAnswer { ok, text } => return Ok((ok, text)),
                    DaemonMsg::Error { message } => return Ok((false, message)),
                    _ => {}
                }
            }
            anyhow::bail!("the daemon closed the connection")
        })
        .await
    });
    let (ok, text) = match answer {
        Ok(answer) => answer?,
        Err(_) if asks && received.load(std::sync::atomic::Ordering::Relaxed) => {
            return Ok("No answer yet; it is still being worked out. Go on with something else and look later with `tasktrail channel --only questions`. Don't ask again.".into());
        }
        Err(_) if received.load(std::sync::atomic::Ordering::Relaxed) => {
            return Ok("TaskTrail has your request and will act on it; it is busy right now. End your turn as you planned.".into());
        }
        Err(_) => anyhow::bail!("TaskTrail did not answer; tell the user"),
    };
    if !ok {
        println!("{text}");
        std::process::exit(1);
    }
    Ok(text)
}

pub fn daemon_status() -> Result<()> {
    let rt = crate::runtime()?;
    rt.block_on(async {
        let mut c = match conn::connect(ClientKind::Tool, "status", false).await {
            Ok(c) => c,
            Err(_) => {
                println!("The TaskTrail daemon is not running.");
                return Ok(());
            }
        };
        c.link.send(ClientMsg::Status);
        let status = tokio::time::timeout(TOOL_TIMEOUT, async {
            while let Some(msg) = c.inbox.recv().await {
                if let DaemonMsg::Status(s) = msg {
                    return Some(s);
                }
            }
            None
        })
        .await
        .ok()
        .flatten()
        .context("the daemon did not answer")?;
        println!("TaskTrail daemon: running (pid {})", status.pid);
        println!("  up for:           {} s", status.uptime_secs);
        println!("  open windows:     {}", status.ui_clients);
        println!("  running sessions: {}", status.sessions);
        println!("  memory:           {:.1} MB", status.memory_bytes as f64 / 1_048_576.0);
        println!();
        print!("{}", running_table(&status.running));
        Ok(())
    })
}

/// What the daemon is doing now, as a table for `daemon status`. Finished work isn't in it.
fn running_table(ops: &[tasktrail_proto::RunningOp]) -> String {
    if ops.is_empty() {
        return "Nothing is running.\n".to_string();
    }
    let rows: Vec<[String; 5]> = ops
        .iter()
        .map(|o| {
            let time = match o.secs {
                Some(s) if s < 60 => format!("{s}s"),
                Some(s) => tasktrail_proto::duration_text(s),
                None => String::new(),
            };
            let dash = || "-".to_string();
            [o.project.clone().unwrap_or_else(dash), o.card.clone().unwrap_or_else(dash), o.what.clone(), o.state.clone(), time]
        })
        .collect();
    let head = ["PROJECT", "CARD", "WHAT", "STATE", "FOR"];
    let width = |i: usize| rows.iter().map(|r| tasktrail_client::width::width(&r[i])).chain([head[i].len()]).max().unwrap_or(0);
    let widths: Vec<usize> = (0..5).map(width).collect();
    let line = |cells: [&str; 5]| {
        let text: Vec<String> = cells.iter().zip(&widths).map(|(c, w)| tasktrail_client::width::pad(c, *w)).collect();
        format!("{}\n", text.join("  ").trim_end())
    };
    let mut out = format!("Running now ({}):\n", ops.len());
    out.push_str(&line(head));
    for r in &rows {
        out.push_str(&line([&r[0], &r[1], &r[2], &r[3], &r[4]]));
    }
    out
}

pub fn daemon_stop() -> Result<()> {
    let rt = crate::runtime()?;
    rt.block_on(async {
        let mut c = match conn::connect(ClientKind::Tool, "stop", false).await {
            Ok(c) => c,
            Err(_) => {
                println!("The TaskTrail daemon is not running.");
                return Ok(());
            }
        };
        c.link.send(ClientMsg::Shutdown);
        // The daemon closes the connection when it exits.
        let _ = tokio::time::timeout(TOOL_TIMEOUT, async { while c.inbox.recv().await.is_some() {} }).await;
        println!("TaskTrail daemon stopped.");
        Ok(())
    })
}

/// Waits until the daemon has handled everything sent so far.
pub async fn round_trip(c: &mut Connected) -> Result<()> {
    let id = 0x5eed;
    c.link.send(ClientMsg::Ping { id });
    while let Some(msg) = c.inbox.recv().await {
        if matches!(msg, DaemonMsg::Pong { id: got } if got == id) {
            return Ok(());
        }
    }
    anyhow::bail!("connection closed")
}

#[cfg(test)]
mod tests {
    use super::running_table;
    use tasktrail_proto::RunningOp;

    #[test]
    fn the_running_table_lines_up_and_says_when_nothing_runs() {
        assert_eq!(running_table(&[]), "Nothing is running.\n");
        let op = |project: Option<&str>, card: Option<&str>, what: &str, state: &str, secs| RunningOp {
            project: project.map(str::to_string),
            card: card.map(str::to_string),
            what: what.into(),
            state: state.into(),
            secs,
        };
        let table = running_table(&[
            op(Some("invoice"), Some("TT-12"), "Worker", "working", Some(130)),
            op(Some("invoice"), Some("TT-3"), "checks", "running", None),
            op(None, None, "agent CLI check", "running", Some(5)),
        ]);
        assert_eq!(
            table,
            "Running now (3):\n\
             PROJECT  CARD   WHAT             STATE    FOR\n\
             invoice  TT-12  Worker           working  3m\n\
             invoice  TT-3   checks           running\n\
             -        -      agent CLI check  running  5s\n"
        );
    }
}

/// Opens a folder in Explorer, Finder or the file manager (PLAN-32: `o` on a job).
pub fn open_folder(path: &str) -> Result<()> {
    if std::env::var_os("TASKTRAIL_NO_OPEN").is_some() {
        return Ok(());
    }
    if !std::path::Path::new(path).exists() {
        anyhow::bail!("it isn't there any more");
    }
    let program = if cfg!(windows) {
        "explorer.exe"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    // explorer.exe exits with 1 even when it worked.
    tasktrail_core::proc::command(program).arg(path).spawn().with_context(|| format!("starting {program}"))?;
    Ok(())
}

/// Runs `tasktrail <args>` in a new terminal window (PLAN-32: `w` on the Background jobs
/// screen): Windows Terminal, else a new console; on Linux `$TERMINAL`, else the usual
/// terminals; on macOS Terminal.
pub fn new_window(args: &[String]) -> Result<()> {
    let exe = tasktrail_core::paths::sibling_exe("tasktrail");
    if cfg!(windows) {
        let wt = std::process::Command::new("wt.exe").args(["-w", "new", "--"]).arg(&exe).args(args).spawn();
        if wt.is_ok() {
            return Ok(());
        }
        std::process::Command::new("cmd.exe").args(["/c", "start", "TaskTrail"]).arg(&exe).args(args).spawn().context("starting a console")?;
        return Ok(());
    }
    if cfg!(target_os = "macos") {
        // Terminal runs a command line given as a script.
        let line = std::iter::once(exe.display().to_string()).chain(args.iter().cloned()).map(|a| format!("'{}'", a.replace('\'', "'\\''"))).collect::<Vec<_>>().join(" ");
        std::process::Command::new("osascript").args(["-e", &format!("tell application \"Terminal\" to do script \"{}\"", line.replace('"', "\\\""))]).spawn().context("starting Terminal")?;
        return Ok(());
    }
    let mut tried = Vec::new();
    let mut terminals: Vec<String> = std::env::var("TERMINAL").ok().filter(|t| !t.trim().is_empty()).into_iter().collect();
    terminals.extend(["x-terminal-emulator", "gnome-terminal", "konsole", "xterm"].map(String::from));
    for t in terminals {
        let mut c = std::process::Command::new(&t);
        if t.ends_with("gnome-terminal") {
            c.arg("--");
        } else {
            c.arg("-e");
        }
        c.arg(&exe).args(args);
        match c.spawn() {
            Ok(_) => return Ok(()),
            Err(e) => tried.push(format!("{t}: {e}")),
        }
    }
    anyhow::bail!("no terminal found ({})", tried.join("; "))
}

/// Asks the daemon for its background jobs.
fn jobs_from_daemon(c: &mut Connected) -> impl std::future::Future<Output = Result<Vec<tasktrail_proto::Job>>> + '_ {
    async move {
        c.link.send(ClientMsg::GetJobs);
        while let Some(msg) = c.inbox.recv().await {
            match msg {
                DaemonMsg::Jobs { jobs } => return Ok(jobs),
                DaemonMsg::Error { message } => anyhow::bail!(message),
                _ => {}
            }
        }
        anyhow::bail!("the daemon closed the connection")
    }
}

/// `tasktrail jobs --json`: the list once.
pub fn jobs_json() -> Result<()> {
    let jobs = crate::runtime()?.block_on(async {
        tokio::time::timeout(Duration::from_secs(10), async {
            let mut c = conn::connect(ClientKind::Tool, "jobs", true).await?;
            jobs_from_daemon(&mut c).await
        })
        .await
        .context("TaskTrail did not answer")?
    })?;
    println!("{}", serde_json::to_string_pretty(&jobs)?);
    Ok(())
}

/// `tasktrail jobs retry|dismiss <id>` (an id's first characters are enough).
pub fn job_action(id: &str, action: tasktrail_proto::JobAction) -> Result<()> {
    crate::runtime()?.block_on(async {
        tokio::time::timeout(Duration::from_secs(10), async {
            let mut c = conn::connect(ClientKind::Tool, "jobs", true).await?;
            let jobs = jobs_from_daemon(&mut c).await?;
            let found: Vec<_> = jobs.iter().filter(|j| j.id.starts_with(id)).collect();
            let job = match found.as_slice() {
                [j] => (*j).clone(),
                [] => anyhow::bail!("no background job {id} (`tasktrail jobs --json` lists them)"),
                _ => anyhow::bail!("{id} names more than one job: give more of its id"),
            };
            c.link.send(ClientMsg::JobAction { job: job.id.clone(), action });
            // The new list confirms it.
            while let Some(msg) = c.inbox.recv().await {
                match msg {
                    DaemonMsg::Jobs { .. } | DaemonMsg::Notice { .. } => break,
                    DaemonMsg::Error { message } => anyhow::bail!(message),
                    _ => {}
                }
            }
            println!("{}: {}", job.what, if action == tasktrail_proto::JobAction::Retry { "retrying" } else { "dismissed" });
            Ok(())
        })
        .await
        .context("TaskTrail did not answer")?
    })
}

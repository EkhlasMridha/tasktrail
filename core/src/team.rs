//! `tasktrail team`: the agent directory (PLAN.md, 23.5). An agent asks for it when it
//! wants to know who else works on its card and what they did; none of this goes into
//! prompts.

use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Context, Result};

use crate::channel::{self, Topic};
use crate::model::{utc_time, AgentRole, CardMeta, SessionRecord};
use crate::project::ProjectState;
use crate::rules::{self, RulesFile, RulesRole};
use crate::store::Store;

/// Commits listed before "and N more".
const COMMITS_SHOWN: usize = 15;

/// The lines an agent is told at the start of its session: how it says it is done or
/// needs the user (PLAN.md, 23.4), and the directory. Where the card may go is not said:
/// TaskTrail answers that when the agent asks to move it.
pub fn prompt_line(exe: &str, role: AgentRole) -> String {
    let finished = match role {
        AgentRole::Custom(_) => format!(
            "When your work on this card is finished: if it is right, run `{exe} agent done`; if the Worker has to change \
             something, run `{exe} agent send-back --to wip --findings -` with your findings as its input: {}. Then end your turn.",
            channel::on_stdin()
        ),
        AgentRole::Reviewer => format!(
            "When you have tested the work, and before you read its code, run `{exe} agent tested --result passed` (or `--result failed`, or \
             `--result blocked --why \"<what stops you>\"`); the answer says what comes next. To finish, run `{exe} agent approve --review -` if the work is right, or \
             `{exe} agent send-back --to wip --findings -` if it needs changes, with your review as its input: {}. Then end your turn.",
            channel::on_stdin()
        ),
        _ => format!("When your work on this card is finished, run `{exe} agent done`, then end your turn."),
    };
    format!(
        "{finished} \
         If you need the user instead (a question, or something blocks you), run `{exe} agent stay --reason \"<why>\"`, then end your turn.\n\
         When you finish a large part of the work, you can record where you are with `{exe} agent state \"<what is done, what you are doing now, what comes next>\"`; \
         TaskTrail also keeps a note of your last steps. If TaskTrail has to start you again (after a crash or a restart), it gives you both back so you can carry on.\n\
         This card's agents (the Planner, the Worker, the Reviewer and any the user added) hand over through the card's channel, not through files. TaskTrail gives you \
         what the others sent; `{exe} channel` shows it again, and `{exe} team` shows who they are and what they did."
    )
}

/// As [`prompt_line`], for an agent the user gave the card on a board without one: the card
/// stays there.
pub fn guest_line(exe: &str) -> String {
    format!(
        "When you are finished: send what you found or did as your report, `{exe} agent send` ({}), then run `{exe} agent done` and end your turn. \
         The user reads the report on the card, and so do the agents that work on it later. The card stays on its board.\n\
         If you need the user first (a question, or something blocks you), run `{exe} agent stay --reason \"<why>\"`, then end your turn.\n\
         `{exe} channel` shows what the card's other agents sent, and `{exe} team` who they are and what they did.",
        channel::on_stdin()
    )
}

/// The line that tells an agent whom it may ask, when the user's settings let it ask anyone.
pub fn ask_line(exe: &str, targets: &[AgentRole]) -> Option<String> {
    let first = targets.first()?;
    let names = targets.iter().map(|r| format!("the {} (`{}`)", r.name(), ask_name(*r))).collect::<Vec<_>>().join(" or ");
    Some(format!(
        "If something in another agent's work isn't clear and you can't find it out from the plan, the review or the code, you may ask {names}: \
         `{exe} agent ask {} \"<question>\"` waits and prints the answer. Each question costs tokens, so ask only what you need to go on.",
        ask_name(*first)
    ))
}

/// An agent as `tasktrail agent ask` takes it: in quotes when its name has spaces.
pub fn ask_name(role: AgentRole) -> String {
    let key = role.key();
    if key.contains(char::is_whitespace) {
        format!("\"{key}\"")
    } else {
        key.to_string()
    }
}

/// Where an agent's whole first prompt is kept, as of its last start: `worker.prompt.md` in
/// the card's folder.
pub fn prompt_path(card_dir: &Path, role: AgentRole) -> std::path::PathBuf {
    card_dir.join(crate::agent_files::file_name(role).replace(".md", ".prompt.md"))
}

/// What an agent is told when it is back on a card, in a conversation that was about other
/// cards of the group since.
pub fn back_on(role: AgentRole, card: &CardMeta, dir: &Path) -> String {
    format!(
        "From TaskTrail: you are back on {} \"{}\" as its {}; what came after your work on it in this conversation was about other cards. \
         Read {} again first: it is this card's task, as you were told it. Don't start over.",
        card.code(),
        card.title.replace('"', "'"),
        role.name(),
        prompt_path(dir, role).display().to_string().replace('\\', "/")
    )
}

/// What an agent is told after its CLI compacted the conversation: who it is, where its
/// instructions are, how far it is and how it finishes. Short: the rest is in the file.
pub fn after_compaction(exe: &str, role: AgentRole, card: &CardMeta, dir: &Path) -> String {
    use crate::review::Phase;
    let slash = |p: &Path| p.display().to_string().replace('\\', "/");
    let mut out = format!(
        "From TaskTrail: this conversation was compacted. You are still the {} for {} \"{}\", whatever the summary says. ",
        role.name(),
        card.code(),
        card.title.replace('"', "'")
    );
    let file = prompt_path(dir, role);
    if file.exists() {
        let _ = write!(out, "Read {} again before you go on: it is what you were told at the start. Then carry on where you were; don't start over. ", slash(&file));
    }
    let state = dir.join(crate::agent_files::file_name(role).replace(".md", ".state.md"));
    if state.exists() {
        let _ = write!(out, "Your last progress note is in {}. ", slash(&state));
    }
    match (role, card.review.as_ref()) {
        (AgentRole::Reviewer, review) => out.push_str(match review.map_or(Phase::Testing, |r| r.phase) {
            Phase::Testing => "You haven't recorded a test result in this round yet: testing comes first. ",
            Phase::Blocked => "You recorded your testing as blocked: test the rest once that is solved. ",
            Phase::Failed => "You recorded your testing as failed: write the review and send the card back, without reviewing the code. ",
            Phase::CodeReview => "You recorded your testing as passed: don't record it again, review the code next. ",
            Phase::Approved => "You have approved this card. ",
        }),
        (AgentRole::Worker, _) if crate::findings::Ledger::read(dir, false).is_ok_and(|l| l.open().next().is_some()) => {
            let _ = write!(out, "To see the open findings, run `{}`. ", channel::show(exe, "findings"));
        }
        _ => {}
    }
    out.push('\n');
    match card.guest_here().filter(|g| g.role == role) {
        Some(_) => out.push_str(&guest_line(exe)),
        None => out.push_str(&prompt_line(exe, role)),
    }
    out
}

/// The directory for one card, from what the store holds.
pub fn directory(store: &Store, project: &str, card: &str) -> Result<String> {
    let state = store.load(project).with_context(|| format!("reading project {project}"))?;
    let meta = state.cards.get(card).with_context(|| format!("no card {card} in project {project}"))?;
    let data = store.data_dir();
    let global = rules::read_global(data)?;
    let own = rules::read(&rules::project_path(data, project))?;
    Ok(render(store, &state, meta, &global, own.as_ref()))
}

/// The directory as text.
pub fn render(store: &Store, state: &ProjectState, card: &CardMeta, global: &RulesFile, own: Option<&RulesFile>) -> String {
    let mut out = String::new();
    let here = state.board(&card.home_board).map(|b| b.name.as_str()).unwrap_or(&card.home_board);
    let _ = writeln!(out, "TaskTrail team for {} \"{}\" (now on {here})", card.code(), card.title);
    let dir = store.card_dir(&state.meta.id, &card.id);
    let mut roles = AgentRole::BUILT_IN.to_vec();
    roles.extend(rules::agents(global, own).iter().map(|a| a.role()));
    for role in roles {
        let merged = rules::merge(global, own, role);
        let board = board_of(state, role).unwrap_or(if role.is_custom() { "none: the user gives it cards" } else { "(no such board)" });
        let _ = writeln!(out, "\n{} · board {board}", role.name());
        let job = merged.job.trim();
        if job.is_empty() {
            let _ = writeln!(out, "  Job: (none written)");
        } else {
            let mut lines = job.lines();
            let _ = writeln!(out, "  Job: {}", lines.next().unwrap_or(""));
            for l in lines {
                let _ = writeln!(out, "       {l}");
            }
        }
        let moves = merged.moves(role);
        let back: Vec<String> = moves.back.iter().map(|b| state.board(b).map(|x| x.name.clone()).unwrap_or_else(|| b.clone())).collect();
        let next = next_board_of(state, role).unwrap_or("the next board");
        let own_board = board_of(state, role).is_some();
        if own_board {
            let _ = writeln!(
            out,
            "  Moves: {} · {} · {}",
            if moves.next { format!("moves the card on to {next} when done") } else { "may not move the card on: it waits for the user".into() },
            if back.is_empty() { "sends it back nowhere".to_string() } else { format!("may send it back to {}", back.join(", ")) },
            match moves.on_arrival {
                rules::Arrival::Start => "starts by itself when a card arrives",
                rules::Arrival::Wait => "the user starts it",
            }
            );
        }
        let rules: Vec<String> = merged.rules.iter().map(|r| r.label()).collect();
        if !rules.is_empty() {
            let _ = writeln!(out, "  Rules: {}", rules.join(", "));
        }
        // What it did on this card.
        let agent = Some(role);
        if role == RulesRole::Planner {
            if channel::latest(&dir, Topic::Plan).is_some() {
                let _ = writeln!(out, "  Plan: `tasktrail channel {} --only plan`", card.id);
            }
        }
        if role == RulesRole::Reviewer {
            if channel::latest(&dir, Topic::Review).is_some() {
                let _ = writeln!(out, "  Review: `tasktrail channel {} --only review`", card.id);
            }
            if !card.open_findings.is_empty() {
                let _ = writeln!(out, "  Open findings: {} (`tasktrail channel {} --only findings`)", card.open_findings.join(", "), card.id);
            }
            if card.review_rounds > 0 {
                let _ = writeln!(out, "  Sent back {} time(s) since the last approval.", card.review_rounds);
            }
        }
        if role.is_custom() && channel::reports(&dir).iter().any(|m| m.from == role.name()) {
            let _ = writeln!(out, "  Report: `tasktrail channel {} --only report`", card.id);
        }
        let runs: Vec<&SessionRecord> = card.sessions.iter().filter(|s| Some(s.role) == agent).collect();
        if runs.is_empty() {
            let _ = writeln!(out, "  Sessions: none on this card yet.");
        } else {
            let _ = writeln!(out, "  Sessions:");
            for s in runs {
                let _ = writeln!(out, "    {}", session_line(s, &dir));
            }
        }
        if role == RulesRole::Worker {
            commits_part(&mut out, card);
        }
    }
    out
}

/// The board an agent works on: the first of its kind.
fn board_of(state: &ProjectState, role: RulesRole) -> Option<&str> {
    state.board(role.board()).map(|b| b.name.as_str())
}

/// The board after an agent's own (where `done` sends the card).
fn next_board_of(state: &ProjectState, role: RulesRole) -> Option<&str> {
    let next = state.next_in_flow(role.board())?;
    state.board(&next).map(|b| b.name.as_str())
}

/// "#3 2026-12-14 12:30–12:52 · Claude opus · done · 2 steps stopped · context …".
pub fn session_line(s: &SessionRecord, card_dir: &Path) -> String {
    let end = match s.ended_at {
        Some(e) => format!("–{}", &utc_time(e)[11..]),
        None => String::new(),
    };
    let model = if s.model.is_empty() { String::new() } else { format!(" {}", s.model) };
    let mut parts = vec![format!("#{} {}{end} UTC", s.n, utc_time(s.started_at)), format!("{}{model}", s.provider.name()), s.outcome_text().to_string()];
    if s.resumed {
        parts.push("resumed".into());
    }
    if s.blocked > 0 {
        parts.push(format!("{} step(s) stopped by rules", s.blocked));
    }
    if !s.moves.is_empty() {
        parts.push(format!("moved to {}", s.moves.join(", ")));
    }
    if let Some(u) = s.usage.filter(|u| !u.is_empty()) {
        parts.push(u.text());
    }
    // Its context file (PLAN-30.md, 30.15a), else its terminal output.
    let sessions = card_dir.join("sessions");
    let context = crate::context::file(&sessions, s.n);
    let log = sessions.join(s.log_name());
    if context.is_file() {
        parts.push(format!("context {}", context.display()));
    } else if log.is_file() {
        parts.push(format!("log {}", log.display()));
    }
    parts.join(" · ")
}

fn commits_part(out: &mut String, card: &CardMeta) {
    let live: Vec<_> = card.live_commits().collect();
    let gone = card.commits.len() - live.len();
    if live.is_empty() && gone == 0 {
        let _ = writeln!(out, "  Commits: none yet.");
        return;
    }
    let branch = card.workspace.as_ref().map(|w| format!(" on {}", w.branch)).unwrap_or_default();
    let _ = writeln!(out, "  Commits{branch} ({}):", live.len());
    let skip = live.len().saturating_sub(COMMITS_SHOWN);
    if skip > 0 {
        let _ = writeln!(out, "    … {skip} older");
    }
    for c in live.iter().skip(skip) {
        let _ = writeln!(out, "    {} {}", &c.hash[..c.hash.len().min(10)], c.subject);
    }
    if gone > 0 {
        let _ = writeln!(out, "    ({gone} earlier commit(s) are no longer on the branch)");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{now, AgentStatus, CommitRecord, Provider};

    #[test]
    fn lists_each_agent_with_its_board_job_and_work() {
        let root = std::env::temp_dir().join(format!("tt-team-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let store = Store::new(&root);
        let mut state = ProjectState::new(crate::model::ProjectMeta {
            id: "p".into(),
            name: "p".into(),
            repo_path: "/r".into(),
            origin: None,
            created_at: 0,
            settings: Default::default(),
            last_prefix: None,
            last_source: None,
            last_env: None, worktree_tags: Default::default(),
        });
        let mut card = state.create_card_with_id("TT-1", "the task", 1, None).unwrap();
        card.sessions.push(SessionRecord {
            n: 1,
            guest: None,
            role: AgentRole::Planner,
            provider: Provider::Claude,
            model: "opus".into(),
            session_id: "abc".into(),
            started_at: 1_765_700_000,
            ended_at: Some(1_765_701_200),
            outcome: Some(AgentStatus::Done),
            last: None,
            resumed: false,
            blocked: 2,
            moves: vec![],
            transcript: None,
            usage: Some(crate::transcript::TokenUsage { input: 40_000, output: 3_000, cache_read: 1_200_000, cache_write: 600 }),
            stats: None,
            start: None,
            round: None,
            instructions: None,
            start_reason: None,
            capabilities: None,
        });
        card.commits.push(CommitRecord { hash: "0123456789abcdef".into(), subject: "#TT-1: first".into(), at: now(), gone: false });
        card.commits.push(CommitRecord { hash: "fedcba9876543210".into(), subject: "#TT-1: amended away".into(), at: now(), gone: true });
        state.cards.insert(card.id.clone(), card.clone());
        // The session's context file is named in place of its log (PLAN-30.md, 30.15a).
        let sessions = store.sessions_dir("p", &card.id);
        std::fs::create_dir_all(&sessions).unwrap();
        std::fs::write(sessions.join("1.log"), "output").unwrap();
        std::fs::write(sessions.join("1.context.md"), "# context").unwrap();
        let text = render(&store, &state, &card, &RulesFile::defaults(), None);
        assert!(text.contains("· context ") && text.contains("1.context.md") && !text.contains("1.log"), "{text}");
        assert!(text.contains("Planner · board Planning"), "{text}");
        assert!(text.contains("Worker · board Work in Progress"), "{text}");
        assert!(text.contains("Reviewer · board"), "{text}");
        assert!(text.contains("#1 2025-12-14"), "{text}");
        assert!(text.contains("Claude opus · done · 2 step(s) stopped by rules · 41k in · 3k out · 1.2M cached"), "{text}");
        assert!(text.contains("0123456789 #TT-1: first"), "{text}");
        assert!(text.contains("1 earlier commit(s) are no longer on the branch"), "{text}");
        assert!(text.contains("plan only"), "the Planner's rules are named: {text}");
        assert!(text.contains("moves the card on to Work in Progress when done"), "{text}");
        assert!(text.contains("the user starts it"), "{text}");
        assert!(text.contains("moves the card on to Review when done · sends it back nowhere · starts by itself"), "{text}");
        assert!(text.contains("moves the card on to Ready to merge when done · may send it back to Work in Progress"), "{text}");
        assert!(text.contains("review only"), "the Reviewer's rules are named: {text}");
        let line = prompt_line("tasktrail", AgentRole::Reviewer);
        assert!(line.contains("tasktrail agent approve") && line.contains("send-back --to wip"), "{line}");
        assert!(prompt_line("tasktrail", AgentRole::Worker).contains("tasktrail agent done"));

        // After a compaction: who it is, how far, and how it finishes.
        let dir = root.join("card");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(prompt_path(&dir, AgentRole::Reviewer), "all of it").unwrap();
        let mut card: CardMeta = serde_json::from_str(r#"{"id":"TK-1","title":"Export","stage":"work_in_progress","home_board":"review","created_at":1,"updated_at":1}"#).unwrap();
        let told = |card: &CardMeta, role| after_compaction("tasktrail", role, card, &dir);
        let text = told(&card, AgentRole::Reviewer);
        assert!(text.contains("still the Reviewer for TK-1") && text.contains("reviewer.prompt.md") && text.contains("testing comes first") && text.contains("agent approve"), "{text}");
        card.review = Some(crate::review::ReviewState { phase: crate::review::Phase::CodeReview, ..Default::default() });
        assert!(told(&card, AgentRole::Reviewer).contains("review the code next"));
        let text = told(&card, AgentRole::Worker);
        assert!(text.contains("still the Worker") && !text.contains("prompt.md") && !text.contains("open findings") && text.contains("agent done"), "{text}");
        let mut ledger = crate::findings::Ledger::default();
        ledger.add_text("Reviewer", "It crashes", 1);
        ledger.write(&dir).unwrap();
        assert!(told(&card, AgentRole::Worker).contains("tasktrail channel --only findings"));
        assert!(text.len() < 5000, "the CLIs cap what a hook may say");
        let _ = std::fs::remove_dir_all(&root);
    }
}

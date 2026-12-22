//! What a card's agents spent: tokens, model calls and context size for each run, and their
//! totals by agent, model, review round or how the run started. Read from the card's
//! records, or from the CLI's transcript when a record has none yet. What isn't known is
//! `None`, never 0.

use std::fmt::Write as _;
use std::path::Path;

use serde::Serialize;

use crate::model::{AgentRole, AgentStatus, CardMeta, CommitRun, Provider, RunStart, SessionRecord};
use crate::transcript::{claude_run, short, RunStats, RunUsage, TokenUsage};

/// The name Commit & log's runs go under.
pub const COMMIT_LOG: &str = "Commit & log";

/// One run of an agent CLI for a card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Row {
    pub card: String,
    /// Its session number on the card; none for Commit & log.
    pub session: Option<u32>,
    pub role: String,
    pub provider: Provider,
    pub model: String,
    pub start: Option<RunStart>,
    /// Why a Worker's first start was that.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_reason: Option<String>,
    pub started_at: u64,
    /// The review round it started in.
    pub round: Option<u32>,
    pub secs: Option<u64>,
    pub tokens: Option<TokenUsage>,
    pub stats: Option<RunStats>,
}

/// What the rows are added up by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum By {
    Role,
    Model,
    Round,
    Strategy,
}

impl By {
    pub const KEYS: [&'static str; 4] = ["role", "model", "round", "strategy"];

    pub fn from_key(key: &str) -> Option<By> {
        [By::Role, By::Model, By::Round, By::Strategy].into_iter().zip(By::KEYS).find(|(_, k)| *k == key).map(|(b, _)| b)
    }

    fn of(self, r: &Row) -> String {
        match self {
            By::Role => r.role.clone(),
            By::Model if r.model.is_empty() => format!("{} default", r.provider.name()),
            By::Model => format!("{} {}", r.provider.name(), r.model),
            By::Round => r.round.map(|n| format!("round {n}")).unwrap_or_else(|| "not known".into()),
            By::Strategy => r.start.map(|s| s.label().to_string()).unwrap_or_else(|| "not known".into()),
        }
    }
}

/// Several rows added up.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Sum {
    pub name: String,
    pub runs: usize,
    /// Runs whose tokens aren't known: they aren't in the totals.
    pub unknown: usize,
    pub secs: u64,
    pub tokens: TokenUsage,
    pub calls: u64,
    pub tool_calls: u64,
    pub compactions: u64,
    /// The middle run's context at its first call, and at its largest.
    pub median_first_context: Option<u64>,
    pub median_peak_context: Option<u64>,
}

/// What an ended run spent, from its transcript: Claude's only, for now. A resumed run
/// whose hooks didn't tell its transcript has the file of the conversation's other runs.
pub fn read_session(card: &CardMeta, r: &SessionRecord) -> Option<RunUsage> {
    if r.provider != Provider::Claude {
        return None;
    }
    let path = r.transcript.as_ref().or_else(|| {
        let same = |s: &&SessionRecord| !r.session_id.is_empty() && s.session_id == r.session_id && s.provider == r.provider;
        card.sessions.iter().filter(same).find_map(|s| s.transcript.as_ref())
    })?;
    claude_run(Path::new(path), r.started_at, until(card, r))
}

/// The last second that is the run's in its conversation's transcript. An interrupted
/// run's end is only an estimate, which can be before its last calls: it goes up to the
/// conversation's next run.
fn until(card: &CardMeta, r: &SessionRecord) -> Option<u64> {
    if r.outcome != Some(AgentStatus::Interrupted) {
        return r.ended_at;
    }
    let next = card.sessions.iter().filter(|s| s.n > r.n && s.provider == r.provider && s.session_id == r.session_id).map(|s| s.started_at).min();
    next.map(|t| t.saturating_sub(1).max(r.ended_at.unwrap_or(0)))
}

/// What a Commit & log run spent.
pub fn read_commit_run(r: &CommitRun) -> Option<RunUsage> {
    claude_run(Path::new(r.transcript.as_ref()?), r.started_at, r.ended_at)
}

/// How a run started: as recorded, else worked out from the card (runs from before it was).
fn start_of(card: &CardMeta, r: &SessionRecord) -> RunStart {
    if let Some(s) = r.start {
        return s;
    }
    if !r.resumed {
        return RunStart::Fresh;
    }
    let mut earlier = card.sessions.iter().filter(|s| s.n < r.n);
    let planners = r.role == AgentRole::Worker && !r.session_id.is_empty() && !earlier.clone().any(|s| s.role == AgentRole::Worker) && earlier.any(|s| s.role == AgentRole::Planner && s.session_id == r.session_id);
    if planners {
        RunStart::ContinuedPlanner
    } else {
        RunStart::Resumed
    }
}

/// The card's runs. `read`: runs without figures are read from their transcripts (slow:
/// not while drawing).
pub fn rows(card: &CardMeta, read: bool) -> Vec<Row> {
    let secs = |from: u64, to: Option<u64>| to.map(|t| t.saturating_sub(from));
    let fill = |tokens: Option<TokenUsage>, stats: Option<RunStats>, found: &dyn Fn() -> Option<RunUsage>| match (stats, read) {
        (None, true) => found().map(|u| (Some(u.tokens), Some(u.stats))).unwrap_or((tokens, None)),
        _ => (tokens, stats),
    };
    let mut out: Vec<Row> = card
        .sessions
        .iter()
        .map(|r| {
            let (tokens, stats) = fill(r.usage, r.stats, &|| read_session(card, r));
            Row {
                card: card.id.clone(),
                session: Some(r.n),
                role: r.role.name().to_string(),
                provider: r.provider,
                model: r.model.clone(),
                start: Some(start_of(card, r)),
                start_reason: r.start_reason.clone(),
                started_at: r.started_at,
                round: r.round,
                secs: secs(r.started_at, r.ended_at),
                tokens,
                stats,
            }
        })
        .collect();
    out.extend(card.commit_log.iter().map(|r| {
        let (tokens, stats) = fill(r.usage, r.stats, &|| read_commit_run(r));
        Row {
            card: card.id.clone(),
            session: None,
            role: COMMIT_LOG.to_string(),
            provider: Provider::Claude,
            model: r.model.clone(),
            start: Some(RunStart::Fresh),
            start_reason: None,
            started_at: r.started_at,
            round: r.round,
            secs: secs(r.started_at, r.ended_at),
            tokens,
            stats,
        }
    }));
    out
}

fn median(mut v: Vec<u64>) -> Option<u64> {
    v.sort_unstable();
    let mid = v.len() / 2;
    match v.len() {
        0 => None,
        n if n % 2 == 1 => Some(v[mid]),
        _ => Some((v[mid - 1] + v[mid]) / 2),
    }
}

/// All the rows as one.
pub fn sum<'a>(name: &str, rows: impl IntoIterator<Item = &'a Row>) -> Sum {
    let mut s = Sum { name: name.to_string(), ..Default::default() };
    let (mut first, mut peak) = (vec![], vec![]);
    for r in rows {
        s.runs += 1;
        s.secs += r.secs.unwrap_or(0);
        match &r.tokens {
            Some(t) => s.tokens.add(t),
            None => s.unknown += 1,
        }
        if let Some(t) = &r.stats {
            s.calls += t.calls;
            s.tool_calls += t.tool_calls;
            s.compactions += t.compactions;
            if t.calls > 0 {
                first.push(t.first_context);
                peak.push(t.peak_context);
            }
        }
    }
    s.median_first_context = median(first);
    s.median_peak_context = median(peak);
    s
}

/// The rows added up by role, model, round or start, in the order they first come.
pub fn group(rows: &[Row], by: By) -> Vec<Sum> {
    let mut names: Vec<String> = vec![];
    for r in rows {
        let name = by.of(r);
        if !names.contains(&name) {
            names.push(name);
        }
    }
    if by == By::Round {
        names.sort();
    }
    names.iter().map(|n| sum(n, rows.iter().filter(|r| by.of(r) == *n))).collect()
}

/// "1.6k new · 3.2M cache writes · 174M cache reads · 580k out · 2 runs not known"; `None`
/// when nothing is known.
pub fn line(s: &Sum) -> Option<String> {
    if s.runs == s.unknown {
        return None;
    }
    let t = &s.tokens;
    let mut out = format!("{} new · {} cache writes · {} cache reads · {} out", short(t.input), short(t.cache_write), short(t.cache_read), short(t.output));
    if s.unknown > 0 {
        let _ = write!(out, " · {} run(s) not known", s.unknown);
    }
    Some(out)
}

/// "1h05m", "12m", "40s".
fn time(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m", secs / 60),
        _ => format!("{}h{:02}m", secs / 3600, secs % 3600 / 60),
    }
}

/// The groups and their total, as `tasktrail usage` prints them.
pub fn print(title: &str, rows: &[Row], by: By) -> String {
    let mut out = format!("Tokens · {title}\n");
    if rows.is_empty() {
        out.push_str("No agent has run yet.\n");
        return out;
    }
    let known = |s: &Sum, v: u64| if s.runs == s.unknown { "—".to_string() } else { short(v) };
    let context = |v: Option<u64>| v.map(short).unwrap_or_else(|| "—".into());
    let mut table = vec![["", "runs", "not known", "new input", "cache writes", "cache reads", "output", "calls", "tools", "compacted", "start ctx", "peak ctx", "time"].map(String::from)];
    let mut sums = group(rows, by);
    if sums.len() > 1 {
        sums.push(sum("total", rows));
    }
    for s in &sums {
        // Calls, tools and compactions come with the contexts: older records have none.
        let counted = |v: u64| if s.median_first_context.is_some() { v.to_string() } else { "—".into() };
        table.push([
            s.name.clone(),
            s.runs.to_string(),
            s.unknown.to_string(),
            known(s, s.tokens.input),
            known(s, s.tokens.cache_write),
            known(s, s.tokens.cache_read),
            known(s, s.tokens.output),
            counted(s.calls),
            counted(s.tool_calls),
            counted(s.compactions),
            context(s.median_first_context),
            context(s.median_peak_context),
            time(s.secs),
        ]);
    }
    let width = |i: usize| table.iter().map(|r| r[i].chars().count()).max().unwrap_or(0);
    let widths: Vec<usize> = (0..table[0].len()).map(width).collect();
    for r in &table {
        let cells: Vec<String> = r.iter().zip(&widths).enumerate().map(|(i, (c, w))| if i == 0 { format!("{c:<w$}") } else { format!("{c:>w$}") }).collect();
        let _ = writeln!(out, "{}", cells.join("  ").trim_end());
    }
    out.push_str("Start and peak ctx are the middle run's context, in tokens. Runs not known aren't in the totals.\n");
    out
}

/// The middle of some figures, with the smallest and largest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Spread {
    pub median: u64,
    pub min: u64,
    pub max: u64,
}

fn spread(v: Vec<u64>) -> Option<Spread> {
    Some(Spread { min: *v.iter().min()?, max: *v.iter().max()?, median: median(v)? })
}

/// Cards whose Worker first started the same way, on the same models: what each cost
/// until it was ready to merge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Group {
    pub start: String,
    pub planner_model: String,
    pub worker_model: String,
    pub cards: Vec<String>,
    /// Cards with a run whose tokens aren't known: they aren't in the token figures.
    pub unknown: usize,
    pub input: Option<Spread>,
    pub cache_write: Option<Spread>,
    pub cache_read: Option<Spread>,
    pub output: Option<Spread>,
    pub calls: Option<Spread>,
    pub agent_secs: Option<Spread>,
    pub review_rounds: Option<Spread>,
}

/// Cards a group needs before its figures say much.
pub const ENOUGH: usize = 10;

/// The cards that were planned, worked on and got to Ready to merge, by how their Worker
/// first started. Reads transcripts where the card has no figures.
pub fn compare(cards: &[&CardMeta]) -> Vec<Group> {
    type Found<'a> = ((String, String, String), Vec<(&'a CardMeta, Vec<Row>)>);
    let mut found: Vec<Found> = vec![];
    for card in cards {
        let Some(ready) = card.ended_at else { continue };
        let Some(worker) = card.sessions.iter().find(|s| s.role == AgentRole::Worker) else { continue };
        let Some(planner) = card.sessions.iter().rev().find(|s| s.role == AgentRole::Planner && s.n < worker.n) else { continue };
        let model = |s: &SessionRecord| if s.model.is_empty() { format!("{} default", s.provider.name()) } else { s.model.clone() };
        let key = (start_of(card, worker).label().to_string(), model(planner), model(worker));
        let mine: Vec<Row> = rows(card, true).into_iter().filter(|r| r.started_at <= ready).collect();
        match found.iter_mut().find(|(k, _)| *k == key) {
            Some((_, list)) => list.push((card, mine)),
            None => found.push((key, vec![(card, mine)])),
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found
        .into_iter()
        .map(|((start, planner_model, worker_model), list)| {
            let sums: Vec<Sum> = list.iter().map(|(c, r)| sum(&c.id, r)).collect();
            let known: Vec<&Sum> = sums.iter().filter(|s| s.unknown == 0).collect();
            let of = |f: fn(&Sum) -> u64| spread(known.iter().map(|s| f(s)).collect());
            // A card with a run from before rounds were kept has none to tell.
            let rounds = list.iter().filter_map(|(_, r)| r.iter().filter(|r| r.session.is_some()).map(|r| r.round.map(u64::from)).collect::<Option<Vec<u64>>>()?.into_iter().max());
            Group {
                start,
                planner_model,
                worker_model,
                cards: list.iter().map(|(c, _)| c.id.clone()).collect(),
                unknown: sums.len() - known.len(),
                input: of(|s| s.tokens.input),
                cache_write: of(|s| s.tokens.cache_write),
                cache_read: of(|s| s.tokens.cache_read),
                output: of(|s| s.tokens.output),
                calls: spread(list.iter().filter(|(_, r)| r.iter().all(|r| r.stats.is_some())).map(|(_, r)| r.iter().filter_map(|r| r.stats).map(|s| s.calls).sum()).collect()),
                agent_secs: spread(sums.iter().map(|s| s.secs).collect()),
                review_rounds: spread(rounds.collect()),
            }
        })
        .collect()
}

/// `compare` as `tasktrail usage --compare` prints it.
pub fn print_compare(title: &str, groups: &[Group]) -> String {
    let mut out = format!("How the Worker first started · {title}\n");
    if groups.is_empty() {
        out.push_str("No planned task has reached Ready to merge yet.\n");
        return out;
    }
    let say = |v: Option<Spread>, f: fn(u64) -> String| v.map(|s| format!("{} ({}–{})", f(s.median), f(s.min), f(s.max))).unwrap_or_else(|| "—".into());
    for g in groups {
        let unknown = if g.unknown > 0 { format!(", {} without all their tokens", g.unknown) } else { String::new() };
        let _ = writeln!(out, "\n{} · Planner {} → Worker {}: {} task(s){unknown}", g.start, g.planner_model, g.worker_model, g.cards.len());
        for (name, value) in [
            ("new input", say(g.input, short)),
            ("cache writes", say(g.cache_write, short)),
            ("cache reads", say(g.cache_read, short)),
            ("output", say(g.output, short)),
            ("model calls", say(g.calls, |n| n.to_string())),
            ("agents' time", say(g.agent_secs, time)),
            ("review rounds", say(g.review_rounds, |n| n.to_string())),
        ] {
            let _ = writeln!(out, "  {name:<14} {value}");
        }
    }
    out.push_str("\nPer task, all its agents, until it was ready to merge: the middle task (smallest–largest).\n");
    if groups.len() < 2 || groups.iter().any(|g| g.cards.len() - g.unknown < ENOUGH) {
        let _ = writeln!(out, "Too few to decide on: {ENOUGH} comparable tasks of each kind are needed.");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(role: &str, tokens: Option<u64>, first: Option<u64>) -> Row {
        Row {
            card: "TT-1".into(),
            session: Some(1),
            role: role.into(),
            provider: Provider::Claude,
            model: "opus".into(),
            start: Some(RunStart::Fresh),
            start_reason: None,
            started_at: 0,
            round: None,
            secs: Some(60),
            tokens: tokens.map(|n| TokenUsage { input: n, output: 1, cache_read: 0, cache_write: 0 }),
            stats: first.map(|c| RunStats { calls: 2, tool_calls: 3, first_context: c, peak_context: c * 2, last_context: c, compactions: 0 }),
        }
    }

    #[test]
    fn unknown_runs_are_counted_apart() {
        let rows = [row("Worker", Some(1000), Some(40_000)), row("Worker", None, None), row("Reviewer", None, None)];
        let g = group(&rows, By::Role);
        assert_eq!((g[0].name.as_str(), g[0].runs, g[0].unknown, g[0].tokens.input), ("Worker", 2, 1, 1000));
        assert_eq!(line(&g[0]).unwrap(), "1k new · 0 cache writes · 0 cache reads · 1 out · 1 run(s) not known");
        // Nothing known: no line, and dashes, not zeros.
        assert_eq!(line(&g[1]), None);
        let text = print("TT-1", &rows, By::Role);
        let reviewer = text.lines().find(|l| l.starts_with("Reviewer")).unwrap();
        assert_eq!(reviewer.matches('—').count(), 9, "{text}");
        assert!(text.lines().any(|l| l.starts_with("total")), "{text}");
    }

    #[test]
    fn finished_cards_are_compared_by_how_their_worker_started() {
        let card = |id: &str, start: &str, calls: u64, known: bool| -> CardMeta {
            let run = |n: u32, role: &str, start: &str, at: u64, round: u32, known: bool| {
                let mut r = serde_json::json!({"n": n, "role": role, "model": "opus", "session_id": n.to_string(), "started_at": at, "ended_at": at + 60, "start": start, "round": round});
                if known {
                    r["usage"] = serde_json::json!({"input": calls, "output": 1, "cache_read": 0, "cache_write": 0});
                    r["stats"] = serde_json::json!({"calls": calls});
                }
                r
            };
            let sessions = serde_json::json!([run(1, "planner", "fresh", 100, 1, true), run(2, "worker", start, 200, 1, known), run(3, "worker", "resumed", 300, 2, true), run(4, "worker", "resumed", 900, 1, true)]);
            CardMeta { id: id.into(), ended_at: Some(500), sessions: serde_json::from_value(sessions).unwrap(), ..Default::default() }
        };
        let mut cards = vec![card("A", "continued_planner", 10, true), card("B", "continued_planner", 30, true), card("C", "continued_planner", 90, false), card("D", "fresh", 5, true)];
        cards.push(CardMeta { ended_at: None, ..card("E", "fresh", 5, true) });
        let mut unplanned = card("F", "fresh", 5, true);
        unplanned.sessions.remove(0);
        cards.push(unplanned);
        let g = compare(&cards.iter().collect::<Vec<_>>());
        assert_eq!(g.iter().map(|g| (g.start.as_str(), g.cards.join(","), g.unknown)).collect::<Vec<_>>(), [("continued planner", "A,B,C".to_string(), 1), ("fresh", "D".to_string(), 0)]);
        // Three runs each: the one after Ready to merge doesn't count.
        assert_eq!(g[0].input, Some(Spread { median: 60, min: 30, max: 90 }));
        assert_eq!((g[1].calls.unwrap().median, g[1].agent_secs.unwrap().median, g[1].review_rounds.unwrap().max), (15, 180, 2));
        let text = print_compare("app", &g);
        assert!(text.contains("continued planner · Planner opus → Worker opus: 3 task(s), 1 without all their tokens") && text.contains("Too few to decide on"), "{text}");
        assert!(print_compare("app", &[]).contains("No planned task"));
    }

    #[test]
    fn an_interrupted_run_goes_up_to_the_next_of_its_conversation() {
        let run = |n: u32, at: u64, end: u64, outcome: &str| -> SessionRecord {
            serde_json::from_value(serde_json::json!({"n": n, "role": "worker", "session_id": "a", "started_at": at, "ended_at": end, "outcome": {"s": outcome}})).unwrap()
        };
        let mut card = CardMeta { sessions: vec![run(1, 10, 11, "interrupted")], ..Default::default() };
        assert_eq!(until(&card, &card.sessions[0]), None);
        card.sessions.push(run(2, 50, 60, "done"));
        assert_eq!(until(&card, &card.sessions[0]), Some(49));
        assert_eq!(until(&card, &card.sessions[1]), Some(60));
    }

    #[test]
    fn the_median_is_the_middle_run() {
        assert_eq!(median(vec![]), None);
        assert_eq!(median(vec![9, 1, 5]), Some(5));
        assert_eq!(median(vec![4, 2]), Some(3));
    }

    #[test]
    fn keys_match_their_group() {
        assert_eq!(By::KEYS.map(|k| By::from_key(k).unwrap()), [By::Role, By::Model, By::Round, By::Strategy]);
        assert_eq!(By::from_key("board"), None);
    }
}

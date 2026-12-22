//! The review gate: where a card's review stands, the block the Reviewer ends `review.md`
//! with, and what is kept of each round. The Reviewer tests first; TaskTrail records the
//! code it tested, and only that code, with nothing left open, may move on.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::findings::{short, Ledger};
use crate::model::{AgentRole, CardMeta, READY, REVIEW, WIP};
use crate::settings::ReviewGate;

/// The fence of the Reviewer's block in `review.md`.
pub const FENCE: &str = "tasktrail-review";

/// How testing went (`tasktrail agent tested --result …`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TestResult {
    Passed,
    Failed,
    /// Something keeps it from testing (no login, the app doesn't start).
    Blocked,
}

/// Where a round stands.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Testing,
    Failed,
    Blocked,
    /// Testing passed: the code is read next.
    CodeReview,
    Approved,
}

/// A card's review, from its arrival on Review.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewState {
    #[serde(default)]
    pub phase: Phase,
    /// The code that was tested (and then approved), by its content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// The commit that was tested, when nothing was uncommitted then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    /// Results from earlier rounds that still held for the tested code.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub carried: Vec<String>,
    /// When testing passed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tested_at: Option<u64>,
    /// What keeps it from testing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocker: Option<String>,
    /// Approvals that couldn't be carried out in a row and went back to the Reviewer.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub again: u32,
    /// The code when the Reviewer's turn began, by its content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub began: Option<String>,
    /// A turn of the Reviewer ended with other code than it began with.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub touched: bool,
    /// The code isn't the approved one any more.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub changed: bool,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// Where a piece of evidence comes from, best first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// TaskTrail ran it on this code and saw it pass.
    Verified,
    /// TaskTrail saw the agent run it, not how it ended.
    Observed,
    /// Only the agent says so.
    Reported,
}

/// One thing the task must do, and what testing showed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Criterion {
    pub text: String,
    /// `passed`, `failed` or `not applicable`.
    pub result: String,
    pub evidence: String,
    /// The command or tool that shows it.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub command: String,
    /// The files that make it work: the result holds until one of them changes.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// The earlier round the result is from. TaskTrail's, like the source.
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub carried_from: Option<u32>,
    /// Filled in by TaskTrail, whatever the block says.
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
}

/// One problem.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Finding {
    /// TaskTrail's id for it (`F3`); a new one has none yet.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub id: String,
    /// `blocking` or `minor`.
    pub severity: String,
    pub file: String,
    #[serde(skip_serializing_if = "Value::is_null")]
    pub line: Value,
    pub problem: String,
    pub fix: String,
    /// The criterion that fails because of it, if one does.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub criterion: String,
}

/// What became of a finding from an earlier round.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Answer {
    pub id: String,
    /// `fixed`, `open` or `not tested`.
    pub result: String,
    pub evidence: String,
}

/// The block at the end of `review.md`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Block {
    pub criteria: Vec<Criterion>,
    /// One for each finding that is still open.
    pub earlier: Vec<Answer>,
    /// New ones.
    pub findings: Vec<Finding>,
    pub verdict: String,
}

/// One round as kept in the card's `reviews/<n>.json`. Everything but the criteria and
/// findings is TaskTrail's own.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Record {
    pub round: u32,
    pub at: u64,
    pub verdict: String,
    pub testing: Phase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tested_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    #[serde(default)]
    pub criteria: Vec<Criterion>,
    /// The Reviewer's results for earlier findings.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub earlier: Vec<Answer>,
    /// What is open after the round, with its ids.
    #[serde(default)]
    pub findings: Vec<Finding>,
    /// What the gate would have refused, when it is set to warn only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

pub(crate) fn plain(s: &str) -> String {
    s.trim().to_lowercase().replace(['_', '-'], " ")
}

impl Criterion {
    pub(crate) fn passed(&self) -> bool {
        matches!(plain(&self.result).as_str(), "passed" | "pass")
    }
    pub(crate) fn failed(&self) -> bool {
        matches!(plain(&self.result).as_str(), "failed" | "fail")
    }
    fn not_applicable(&self) -> bool {
        matches!(plain(&self.result).as_str(), "not applicable" | "n/a" | "na")
    }
}

impl Finding {
    /// Anything but `minor`: a severity TaskTrail doesn't know isn't taken lightly.
    pub fn blocking(&self) -> bool {
        plain(&self.severity) != "minor"
    }
    /// A finding that is only text: a review without a block that reads.
    pub fn text(text: &str) -> Finding {
        Finding { severity: "blocking".into(), problem: text.trim().to_string(), ..Default::default() }
    }
}

/// The last block of a review. `Ok(None)`: it has none; `Err`: it doesn't read, and why.
pub fn parse(review: &str) -> Result<Option<Block>, String> {
    let mut found: Option<String> = None;
    let mut open: Option<String> = None;
    for line in review.lines() {
        let t = line.trim();
        match &mut open {
            Some(_) if t.starts_with("```") => found = open.take(),
            Some(text) => {
                text.push_str(line);
                text.push('\n');
            }
            None if t.starts_with("```") && t.trim_start_matches('`').trim() == FENCE => open = Some(String::new()),
            None => {}
        }
    }
    if open.is_some() {
        return Err("it has no closing ```".into());
    }
    let Some(text) = found else { return Ok(None) };
    serde_json::from_str(&text).map(Some).map_err(|e| e.to_string())
}

/// What in a review's block keeps the work from being approved, one line each. `ledger`:
/// the card's findings and results so far; `carried`: earlier results that still hold.
pub fn block_problems(review: &str, ledger: &Ledger, carried: &[String]) -> Vec<String> {
    let block = match parse(review) {
        Ok(Some(b)) => b,
        Ok(None) => return vec![format!("the review has no ```{FENCE}``` block at its end: add it (its form is below)")],
        Err(e) => return vec![format!("the review's ```{FENCE}``` block doesn't read as JSON: {e}")],
    };
    let mut out = Vec::new();
    if !matches!(plain(&block.verdict).as_str(), "approve" | "approved") {
        out.push(format!("the block's verdict is \"{}\", not \"approve\"", block.verdict));
    }
    if block.criteria.is_empty() && carried.is_empty() {
        out.push("the block lists no criteria: name each thing the story asks for, with its result".into());
    }
    for c in &block.criteria {
        if c.not_applicable() {
            if c.evidence.trim().is_empty() {
                out.push(format!("\"{}\" is not applicable, but its evidence doesn't say why", c.text));
            }
        } else if !c.passed() {
            out.push(format!("\"{}\" is \"{}\", not passed", c.text, c.result));
        }
    }
    let said = |text: &str| block.criteria.iter().any(|c| crate::findings::same_text(&c.text, text)) || carried.iter().any(|c| crate::findings::same_text(c, text));
    for p in ledger.criteria.iter().filter(|p| !said(&p.criterion.text)) {
        out.push(format!("\"{}\" has no result in this round: test it again, and list it with the same text", p.criterion.text));
    }
    for f in &block.findings {
        if !matches!(plain(&f.severity).as_str(), "blocking" | "minor") {
            out.push(format!("the finding \"{}\" has the severity \"{}\": blocking or minor", short(&f.problem), f.severity));
        }
    }
    let unanswered = ledger.unanswered(&block);
    if !unanswered.is_empty() {
        out.push(unanswered_line(&unanswered));
    }
    let mut after = ledger.clone();
    after.apply(&block, 0, None);
    for t in after.for_reviewer().filter(|t| t.finding.blocking() && !unanswered.contains(&t.finding.id)) {
        // An id that is given only now means nothing to the Reviewer yet.
        let id = if ledger.get(&t.finding.id).is_some() { format!(" {}", t.finding.id) } else { String::new() };
        out.push(format!("a blocking finding is open:{id} {}", short(&t.finding.problem)));
    }
    out
}

/// Open findings the Reviewer said nothing about.
pub fn unanswered_line(ids: &[String]) -> String {
    format!("the block doesn't say what became of {}: give each a result in \"earlier\" (fixed, open or not tested)", ids.join(", "))
}

/// The form of the block, for the Reviewer. `open`: the ids of its findings that are open.
pub fn form(open: &[String]) -> String {
    let (earlier, about) = if open.is_empty() {
        (String::new(), "")
    } else {
        let rows: Vec<String> = open.iter().map(|id| format!("{{\"id\": \"{id}\", \"result\": \"fixed\", \"evidence\": \"<what you saw>\"}}")).collect();
        (format!("\"earlier\": [{}],\n  ", rows.join(", ")), " earlier has your open findings: fixed, open or not tested; findings is only for new ones.")
    };
    format!(
        "```{FENCE}\n{{\n  \"criteria\": [{{\"text\": \"<what the story asks for>\", \"result\": \"passed\", \"evidence\": \"<what you saw>\", \"command\": \"<the command or tool that shows it, if any>\", \"files\": [\"src/a.ts\"]}}],\n  \
         {earlier}\"findings\": [{{\"severity\": \"blocking\", \"file\": \"src/a.ts\", \"line\": 12, \"problem\": \"<what is wrong>\", \"fix\": \"<what to do>\", \"criterion\": \"<the criterion it breaks, if any>\"}}],\n  \"verdict\": \"approve\"\n}}\n```\n\
         One entry per acceptance criterion; result is passed, failed or not applicable (say why in evidence); files are all the files that make it work, so that the result can be kept while none of them changes.{about} severity is blocking or minor, and findings may be empty. verdict is approve or changes."
    )
}

/// How TaskTrail knows a criterion's command: `check`: the project's check command, when it
/// passed on this code; `seen`: the commands and tools the agent used in this session.
pub fn source_of(command: &str, check: Option<&str>, seen: &[String]) -> Source {
    let norm = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let c = norm(command);
    if c.is_empty() {
        return Source::Reported;
    }
    if check.is_some_and(|k| norm(k) == c) {
        return Source::Verified;
    }
    if seen.iter().any(|s| norm(s).contains(&c)) {
        return Source::Observed;
    }
    Source::Reported
}

/// What an approval of this card that misses something does: its own choice, else the
/// project's.
pub fn gate_of(card: &CardMeta, project: ReviewGate) -> ReviewGate {
    card.review_gate.unwrap_or(project)
}

/// The next choice for a card: the project's, enforce, warn, and round again.
pub fn next_gate(own: Option<ReviewGate>) -> Option<ReviewGate> {
    match own {
        None => Some(ReviewGate::Enforce),
        Some(ReviewGate::Enforce) => Some(ReviewGate::Warn),
        Some(ReviewGate::Warn) => None,
    }
}

/// `warn (this task's)`, `enforce (the project's)`.
pub fn gate_label(own: Option<ReviewGate>, project: ReviewGate) -> String {
    match own {
        Some(g) => format!("{} (this task's)", g.label()),
        None => format!("{} (the project's)", project.label()),
    }
}

/// The code on a board past Review isn't known to be reviewed: what the card says.
pub fn warning(card: &CardMeta) -> Option<&'static str> {
    if card.home_board != READY {
        return None;
    }
    match &card.review {
        Some(r) if r.phase == Phase::Approved => r.changed.then_some("changed since review"),
        Some(_) => Some("not reviewed"),
        // From before reviews were kept: only a card no Reviewer saw is known.
        None => (!card.sessions.iter().any(|s| s.role == AgentRole::Reviewer)).then_some("not reviewed"),
    }
}

/// Where the card's review stands, for the card view.
pub fn status_line(card: &CardMeta) -> Option<String> {
    if let Some(w) = warning(card) {
        return Some(w.to_string());
    }
    let r = card.review.as_ref()?;
    if card.home_board == WIP {
        return None;
    }
    let here = card.home_board == REVIEW;
    match r.phase {
        Phase::Testing if here => Some("testing".into()),
        Phase::Failed if here => Some("testing failed".into()),
        Phase::Blocked if here => Some(format!("can't test: {}", r.blocker.as_deref().unwrap_or("it didn't say why"))),
        Phase::CodeReview if here => Some("tests passed · reading the code".into()),
        Phase::Approved => Some(if r.changed { "approved · changed since review" } else { "tested and approved" }.into()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn review(json: &str) -> String {
        format!("Verdict: approve\n\nFine.\n\n```{FENCE}\n{json}\n```\n")
    }

    #[test]
    fn the_form_it_shows_reads_and_a_finished_one_approves() {
        let block_problems = |r: &str| block_problems(r, &Ledger::default(), &[]);
        assert!(parse(&form(&[])).unwrap().is_some());
        assert_eq!(block_problems(&form(&[])).len(), 1, "only its example finding is in the way");
        let later = parse(&form(&["F1".into(), "F4".into()])).unwrap().unwrap();
        assert_eq!(later.earlier.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(), ["F1", "F4"]);
        let ok = review(r#"{"criteria":[{"text":"Exports","result":"Passed","evidence":"saw it"},{"text":"Prints","result":"n/a","evidence":"no printer"}],"findings":[{"severity":"minor","problem":"a name","line":"3-5"}],"verdict":"approve"}"#);
        assert!(block_problems(&ok).is_empty(), "{:?}", block_problems(&ok));
    }

    #[test]
    fn each_thing_in_the_way_is_named() {
        let block_problems = |r: &str| block_problems(r, &Ledger::default(), &[]);
        let why = |json: &str| block_problems(&review(json)).join("\n");
        assert!(block_problems("Verdict: approve").join("").contains("no ```tasktrail-review``` block"));
        assert!(why("{oops").contains("doesn't read as JSON"));
        assert!(block_problems("```tasktrail-review\n{}").join("").contains("closing"));
        assert!(why(r#"{"criteria":[],"verdict":"approve"}"#).contains("lists no criteria"));
        assert!(why(r#"{"criteria":[{"text":"A","result":"passed"}],"verdict":"changes"}"#).contains("verdict is \"changes\""));
        assert!(why(r#"{"criteria":[{"text":"A","result":"failed"}],"verdict":"approve"}"#).contains("\"A\" is \"failed\""));
        assert!(why(r#"{"criteria":[{"text":"A","result":"not_applicable"}],"verdict":"approve"}"#).contains("doesn't say why"));
        assert!(why(r#"{"criteria":[{"text":"A","result":"passed"}],"findings":[{"severity":"blocking","problem":"crash"}],"verdict":"approve"}"#).contains("open: crash"));
        assert!(why(r#"{"criteria":[{"text":"A","result":"passed"}],"findings":[{"severity":"high","problem":"x"}],"verdict":"approve"}"#).contains("severity"));
        // The last block counts, and an agent can't say where its evidence comes from.
        let two = format!("{}{}", review("{oops"), review(r#"{"criteria":[{"text":"A","result":"passed","source":"verified"}],"verdict":"approve"}"#));
        assert_eq!(parse(&two).unwrap().unwrap().criteria[0].source, None);
    }

    #[test]
    fn a_later_round_answers_for_what_is_open() {
        let mut l = Ledger::default();
        l.apply(&parse(&review(r#"{"criteria":[{"text":"A","result":"passed"},{"text":"B","result":"failed"}],"findings":[{"severity":"blocking","problem":"crash"},{"severity":"minor","problem":"a name"}]}"#)).unwrap().unwrap(), 1, None);
        let why = |json: &str, carried: &[String]| block_problems(&review(json), &l, carried).join("\n");
        let all = why(r#"{"criteria":[{"text":"b","result":"passed"}],"verdict":"approve"}"#, &[]);
        assert!(all.contains("\"A\" has no result") && !all.contains("\"B\"") && all.contains("became of F1, F2"), "{all}");
        assert_eq!(why(r#"{"criteria":[{"text":"B","result":"passed"}],"earlier":[{"id":"F1","result":"fixed"},{"id":"F2","result":"open"}],"verdict":"approve"}"#, &["A".into()]), "", "a minor one may stay open");
        for not in ["open", "not tested"] {
            let open = why(&format!(r#"{{"criteria":[{{"text":"B","result":"passed"}}],"earlier":[{{"id":"F1","result":"{not}"}},{{"id":"F2","result":"fixed"}}],"verdict":"approve"}}"#), &["A".into()]);
            assert_eq!(open, "a blocking finding is open: F1 crash");
        }
    }

    #[test]
    fn evidence_has_a_source() {
        let seen = vec!["cd web && npm  test".to_string(), "mcp__claude-in-chrome__navigate".to_string()];
        assert_eq!(source_of("cargo test", Some("cargo  test"), &seen), Source::Verified);
        assert_eq!(source_of("npm test", None, &seen), Source::Observed);
        assert_eq!(source_of("mcp__claude-in-chrome__navigate", None, &seen), Source::Observed);
        assert_eq!(source_of("cargo test", None, &seen), Source::Reported);
        assert_eq!(source_of(" ", Some(""), &seen), Source::Reported);
    }

    #[test]
    fn a_cards_own_gate_wins() {
        let mut c = CardMeta::default();
        assert_eq!(gate_of(&c, ReviewGate::Warn), ReviewGate::Warn);
        assert_eq!(gate_label(None, ReviewGate::Warn), "warn (the project's)");
        c.review_gate = next_gate(c.review_gate);
        assert_eq!(gate_of(&c, ReviewGate::Warn), ReviewGate::Enforce);
        c.review_gate = next_gate(c.review_gate);
        assert_eq!(gate_label(c.review_gate, ReviewGate::Enforce), "warn (this task's)");
        assert_eq!(next_gate(c.review_gate), None);
    }

    #[test]
    fn a_card_says_where_its_review_stands() {
        let mut c = CardMeta { home_board: REVIEW.into(), review: Some(ReviewState::default()), ..Default::default() };
        assert_eq!(status_line(&c).as_deref(), Some("testing"));
        c.home_board = READY.into();
        assert_eq!(status_line(&c).as_deref(), Some("not reviewed"), "moved past it by hand");
        c.review = Some(ReviewState { phase: Phase::Approved, ..Default::default() });
        assert_eq!((warning(&c), status_line(&c).as_deref()), (None, Some("tested and approved")));
        c.review.as_mut().unwrap().changed = true;
        assert_eq!(warning(&c), Some("changed since review"));
        c.home_board = WIP.into();
        assert_eq!(status_line(&c), None);
    }
}

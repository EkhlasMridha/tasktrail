//! A card's findings and test results over its review rounds: each finding has an id that
//! is never reused, the Reviewer says of each open one whether it is fixed, and a test
//! result stays good while none of the files it covers change. Kept by TaskTrail in the
//! card's `findings.json`; `findings.md` lists what is open, for the Worker.

use std::fmt::Write;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::review::{plain, Block, Criterion, Finding, Source};

/// The ledger's file in the card's folder, and the list made from it.
pub const FILE: &str = "findings.json";
pub const LIST: &str = "findings.md";
/// Who a finding is from, beside the user's own agents (by their name).
pub const REVIEWER: &str = "Reviewer";
pub const CHECKS: &str = "checks";
/// The Worker's tries at a blocking finding before the card waits for the user.
pub const FIX_TRIES: u32 = 2;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingState {
    #[default]
    Open,
    Fixed,
    /// The user takes it as it is.
    Accepted,
    /// A review that is only text came after it and stands in its place.
    Replaced,
}

impl FindingState {
    pub fn label(self) -> &'static str {
        match self {
            FindingState::Open => "open",
            FindingState::Fixed => "fixed",
            FindingState::Accepted => "accepted by you",
            FindingState::Replaced => "replaced",
        }
    }
}

/// One finding and what became of it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tracked {
    /// With its id.
    pub finding: Finding,
    pub by: String,
    /// The round it was found in.
    pub round: u32,
    pub state: FindingState,
    /// Times the Worker got it to fix, since the rounds began.
    pub sent: u32,
    /// The round it was closed in; 0 once the rounds began again.
    pub closed: u32,
    /// What the Reviewer said of it last.
    pub said: String,
    /// The whole review, as text.
    pub text: bool,
}

impl Tracked {
    pub fn open(&self) -> bool {
        self.state == FindingState::Open
    }
    fn is(&self, id: &str) -> bool {
        self.finding.id.eq_ignore_ascii_case(id.trim())
    }
}

/// What testing showed for one criterion, and on which commit.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Proof {
    pub criterion: Criterion,
    pub source: Option<Source>,
    pub round: u32,
    /// `None`: not known, or tested with uncommitted changes; the result isn't used again.
    pub head: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ledger {
    /// The number of the last id given.
    pub last: u32,
    pub findings: Vec<Tracked>,
    /// Since the rounds began.
    pub criteria: Vec<Proof>,
}

/// The same words, whatever the spaces and case.
pub fn same_text(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    let (a, b) = (norm(a), norm(b));
    !a.is_empty() && a == b
}

/// A path as git writes it, in lower case (Windows doesn't tell the case apart).
fn path_key(p: &str) -> String {
    p.trim().replace('\\', "/").trim_start_matches("./").trim_end_matches('/').to_lowercase()
}

/// None of the files (or folders) is among the changed ones. Files that aren't named are
/// not known to be untouched.
pub fn untouched(files: &[String], changed: &[String]) -> bool {
    let changed: Vec<String> = changed.iter().map(|c| path_key(c)).collect();
    !files.is_empty()
        && files.iter().map(|f| path_key(f)).all(|f| !f.is_empty() && !changed.iter().any(|c| *c == f || c.strip_prefix(&f).is_some_and(|rest| rest.starts_with('/'))))
}

/// The first line of a problem, short.
pub fn short(problem: &str) -> String {
    let line = problem.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('#') && !l.to_lowercase().starts_with("verdict")).unwrap_or("");
    let line = line.trim_start_matches(['-', '*', ' ']);
    let mut out: String = line.chars().take(100).collect();
    if line.chars().count() > 100 {
        out.push('…');
    }
    out
}

impl Ledger {
    /// The card's ledger. `sent_back`: the card is in its later rounds; findings from
    /// before there were ids then count as one.
    pub fn read(dir: &Path, sent_back: bool) -> Result<Ledger> {
        let path = dir.join(FILE);
        if path.is_file() {
            let bytes = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
            return serde_json::from_slice(&bytes).with_context(|| format!("{} doesn't read", path.display()));
        }
        let mut out = Ledger::default();
        if let Some(text) = std::fs::read_to_string(dir.join(LIST)).ok().filter(|t| sent_back && !t.trim().is_empty()) {
            out.add_text(REVIEWER, &text, 1);
            out.sent(REVIEWER);
        }
        Ok(out)
    }

    /// Writes the ledger, and the list of what is open (none: the list goes).
    pub fn write(&self, dir: &Path, code: &str) -> Result<()> {
        crate::store::write_atomic(&dir.join(FILE), &serde_json::to_vec_pretty(self)?)?;
        let list = dir.join(LIST);
        match self.list(code) {
            Some(text) => crate::store::write_atomic(&list, text.as_bytes()),
            None if list.exists() => std::fs::remove_file(&list).with_context(|| format!("removing {}", list.display())),
            None => Ok(()),
        }
    }

    pub fn open(&self) -> impl Iterator<Item = &Tracked> {
        self.findings.iter().filter(|t| t.open())
    }

    pub fn open_ids(&self) -> Vec<String> {
        self.open().map(|t| t.finding.id.clone()).collect()
    }

    /// The open ones the Reviewer answers for: its own.
    pub fn for_reviewer(&self) -> impl Iterator<Item = &Tracked> {
        self.open().filter(|t| t.by == REVIEWER)
    }

    pub fn get(&self, id: &str) -> Option<&Tracked> {
        self.findings.iter().find(|t| t.is(id))
    }

    fn add(&mut self, mut finding: Finding, by: &str, round: u32, text: bool) {
        self.last += 1;
        finding.id = format!("F{}", self.last);
        self.findings.push(Tracked { finding, by: by.into(), round, text, ..Default::default() });
    }

    /// Findings that are only text: they stand in the place of the last ones like it.
    pub fn add_text(&mut self, by: &str, text: &str, round: u32) {
        if self.repeats(by, text) {
            return;
        }
        for t in self.findings.iter_mut().filter(|t| t.text && t.by == by && t.open()) {
            t.state = FindingState::Replaced;
            t.closed = round;
        }
        self.add(Finding::text(text), by, round, true);
    }

    /// The same text is open already.
    pub fn repeats(&self, by: &str, text: &str) -> bool {
        self.open().any(|t| t.text && t.by == by && same_text(&t.finding.problem, text))
    }

    /// Which of the Reviewer's findings a finding of its block is, if it isn't new.
    fn known(&self, f: &Finding) -> Option<usize> {
        let id = self.findings.iter().position(|t| t.by == REVIEWER && !f.id.trim().is_empty() && t.is(&f.id));
        id.or_else(|| self.findings.iter().position(|t| t.by == REVIEWER && t.state != FindingState::Replaced && path_key(&t.finding.file) == path_key(&f.file) && same_text(&t.finding.problem, &f.problem)))
    }

    /// The open findings the Reviewer's block says nothing about.
    pub fn unanswered(&self, block: &Block) -> Vec<String> {
        let named = |t: &Tracked| block.earlier.iter().any(|a| t.is(&a.id) && !a.result.trim().is_empty()) || block.findings.iter().any(|f| self.known(f).is_some_and(|i| self.findings[i].finding.id == t.finding.id));
        self.for_reviewer().filter(|t| !named(t)).map(|t| t.finding.id.clone()).collect()
    }

    /// The Reviewer's block of a round: its answers, its new findings (which get ids) and
    /// its test results. Returns the ids it found still open.
    pub fn apply(&mut self, block: &Block, round: u32, head: Option<&str>) -> Vec<String> {
        let mut still = Vec::new();
        for a in &block.earlier {
            let Some(t) = self.findings.iter_mut().find(|t| t.by == REVIEWER && t.is(&a.id)) else { continue };
            if matches!(t.state, FindingState::Accepted | FindingState::Replaced) {
                continue;
            }
            match plain(&a.result).as_str() {
                "fixed" | "passed" | "resolved" => {
                    t.state = FindingState::Fixed;
                    t.closed = round;
                }
                "open" | "still open" | "not fixed" | "failed" => {
                    t.state = FindingState::Open;
                    still.push(t.finding.id.clone());
                }
                // Not tested, or a word TaskTrail doesn't know: it stays as it was.
                _ => {}
            }
            t.said = a.evidence.trim().to_string();
        }
        for f in &block.findings {
            match self.known(f) {
                Some(i) => {
                    let t = &mut self.findings[i];
                    if t.state == FindingState::Accepted || t.state == FindingState::Replaced {
                        continue;
                    }
                    t.state = FindingState::Open;
                    if !f.problem.trim().is_empty() {
                        t.finding = Finding { id: t.finding.id.clone(), ..f.clone() };
                    }
                    if !still.contains(&t.finding.id) {
                        still.push(t.finding.id.clone());
                    }
                }
                None => self.add(f.clone(), REVIEWER, round, false),
            }
        }
        for c in &block.criteria {
            let proof = Proof { criterion: c.clone(), source: c.source, round, head: head.map(str::to_string) };
            match self.criteria.iter_mut().find(|p| same_text(&p.criterion.text, &c.text)) {
                Some(p) => *p = proof,
                None => self.criteria.push(proof),
            }
        }
        still
    }

    /// A review that sends the card back leaves something open: failed criteria nobody
    /// made a finding of, else the review's own words.
    pub fn leave_open(&mut self, block: &Block, review: &str, round: u32) {
        if self.for_reviewer().any(|t| t.finding.blocking()) {
            return;
        }
        for c in block.criteria.iter().filter(|c| c.failed()) {
            let why = if c.evidence.trim().is_empty() { String::new() } else { format!(": {}", c.evidence.trim()) };
            self.add(Finding { severity: "blocking".into(), problem: format!("\"{}\" fails{why}", c.text.trim()), criterion: c.text.clone(), ..Default::default() }, REVIEWER, round, false);
        }
        if self.for_reviewer().next().is_none() {
            self.add_text(REVIEWER, review, round);
        }
    }

    /// Blocking findings among `still` that the Worker had its tries at.
    pub fn stuck(&self, still: &[String]) -> Vec<String> {
        self.for_reviewer().filter(|t| t.finding.blocking() && t.sent >= FIX_TRIES && still.contains(&t.finding.id)).map(|t| t.finding.id.clone()).collect()
    }

    /// The Worker gets what `by` found.
    pub fn sent(&mut self, by: &str) {
        self.findings.iter_mut().filter(|t| t.open() && t.by == by).for_each(|t| t.sent += 1);
    }

    /// Everything `by` found is dealt with.
    pub fn close(&mut self, by: &str, round: u32) {
        for t in self.findings.iter_mut().filter(|t| t.open() && t.by == by) {
            t.state = FindingState::Fixed;
            t.closed = round;
        }
    }

    /// The user takes an open finding as it is. False: there is no such open one.
    pub fn accept(&mut self, id: &str) -> bool {
        match self.findings.iter_mut().find(|t| t.open() && t.is(id)) {
            Some(t) => {
                t.state = FindingState::Accepted;
                true
            }
            None => false,
        }
    }

    /// The rounds begin again: findings stay, test results don't.
    pub fn new_rounds(&mut self) {
        self.criteria.clear();
        for t in &mut self.findings {
            t.sent = 0;
            t.closed = 0;
        }
    }

    pub fn proof(&self, text: &str) -> Option<&Proof> {
        self.criteria.iter().find(|p| same_text(&p.criterion.text, text))
    }

    /// Passed results that may count again, if none of their files changed since `head`:
    /// not the ones a finding was about that is open, or was fixed after them.
    pub fn may_carry(&self) -> Vec<&Proof> {
        let tied = |p: &Proof| {
            self.findings.iter().filter(|t| t.by == REVIEWER && (t.open() || (t.state == FindingState::Fixed && t.closed > p.round))).any(|t| {
                let file = path_key(&t.finding.file);
                same_text(&t.finding.criterion, &p.criterion.text) || (!file.is_empty() && !untouched(&p.criterion.files, &[file]))
            })
        };
        self.criteria.iter().filter(|p| p.criterion.passed() && p.head.is_some() && !tied(p)).collect()
    }

    /// `findings.md`: what is open.
    fn list(&self, code: &str) -> Option<String> {
        self.open().next()?;
        let mut out = format!("# Open findings of {code}\n");
        for t in self.open() {
            let f = &t.finding;
            let _ = write!(out, "\n## {}", f.id);
            if t.text {
                let _ = write!(out, " · from the {}\n\n{}\n", t.by, f.problem.trim());
                continue;
            }
            let _ = write!(out, " · {}", if f.blocking() { "blocking" } else { "minor" });
            if !f.file.trim().is_empty() {
                let line = match &f.line {
                    serde_json::Value::Null => String::new(),
                    serde_json::Value::String(s) => format!(":{s}"),
                    v => format!(":{v}"),
                };
                let _ = write!(out, " · {}{line}", f.file.trim());
            }
            let _ = write!(out, "\n\n{}\n", f.problem.trim());
            if !f.fix.trim().is_empty() {
                let _ = write!(out, "\nWhat to do: {}\n", f.fix.trim());
            }
            if t.sent > 0 {
                let said = if t.said.is_empty() { String::new() } else { format!(": {}", t.said) };
                let _ = write!(out, "\nFound in round {}, and still open{said}\n", t.round);
            }
        }
        let failed: Vec<&Criterion> = self.criteria.iter().map(|p| &p.criterion).filter(|c| c.failed()).collect();
        if !failed.is_empty() {
            out.push_str("\n## Failed when tested\n\n");
            for c in failed {
                let _ = writeln!(out, "- {}{}", c.text.trim(), if c.evidence.trim().is_empty() { String::new() } else { format!(": {}", c.evidence.trim()) });
            }
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(json: &str) -> Block {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn ids_stay_over_the_rounds_and_only_open_ones_are_listed() {
        let mut l = Ledger::default();
        l.apply(&block(r#"{"findings":[{"severity":"blocking","file":"a.ts","line":3,"problem":"No header","fix":"Add it"},{"severity":"minor","problem":"A name"}]}"#), 1, None);
        assert_eq!(l.open_ids(), ["F1", "F2"]);
        l.sent(REVIEWER);
        let two = block(r#"{"earlier":[{"id":"f1","result":"Fixed"}],"findings":[{"severity":"blocking","problem":"Crash"}]}"#);
        assert_eq!(l.unanswered(&two), ["F2"]);
        assert!(l.apply(&two, 2, None).is_empty());
        assert_eq!(l.open_ids(), ["F2", "F3"]);
        let list = l.list("TT-1").unwrap();
        assert!(list.contains("## F2 · minor") && list.contains("## F3 · blocking") && !list.contains("No header"), "{list}");
        // Back again: the same finding, by its id or its words.
        assert_eq!(l.apply(&block(r#"{"earlier":[{"id":"F1","result":"open","evidence":"gone again"}],"findings":[{"severity":"blocking","problem":"crash"}]}"#), 3, None), ["F1", "F3"]);
        assert_eq!((l.last, l.findings.len()), (3, 3));
        assert!(l.list("TT-1").unwrap().contains("a.ts:3"));
        l.apply(&block(r#"{"earlier":[{"id":"F1","result":"fixed"},{"id":"F2","result":"fixed"},{"id":"F3","result":"fixed"}],"findings":[{"severity":"minor","problem":"New"}]}"#), 4, None);
        assert_eq!(l.open_ids(), ["F4"], "an id is never reused");
    }

    #[test]
    fn a_blocking_finding_is_stuck_after_two_tries() {
        let mut l = Ledger::default();
        l.apply(&block(r#"{"findings":[{"severity":"blocking","problem":"Crash"},{"severity":"minor","problem":"A name"}]}"#), 1, None);
        let again = block(r#"{"earlier":[{"id":"F1","result":"open"},{"id":"F2","result":"open"}]}"#);
        l.sent(REVIEWER);
        let still = l.apply(&again, 2, None);
        assert!(l.stuck(&still).is_empty(), "one try");
        l.sent(REVIEWER);
        let still = l.apply(&again, 3, None);
        assert_eq!(l.stuck(&still), ["F1"], "a minor one never stops the rounds");
        let untested = l.apply(&block(r#"{"earlier":[{"id":"F1","result":"not tested"}]}"#), 3, None);
        assert!(l.stuck(&untested).is_empty() && l.get("F1").unwrap().open());
        // The user takes it: it is no finding any more, said again or not.
        assert!(l.accept("f1") && !l.accept("F1") && !l.accept("F9"));
        l.apply(&block(r#"{"findings":[{"severity":"blocking","problem":"crash"}]}"#), 3, None);
        assert_eq!(l.open_ids(), ["F2"]);
    }

    #[test]
    fn a_text_stands_in_for_the_last_text() {
        let mut l = Ledger::default();
        l.add_text("Docs", "- Fix  the TEST", 1);
        assert!(l.repeats("Docs", "- fix the test\n") && !l.repeats(REVIEWER, "- fix the test") && !l.repeats("Docs", " "));
        l.add_text("Docs", "- fix the other", 2);
        assert_eq!((l.open_ids(), l.get("F1").unwrap().state), (vec!["F2".to_string()], FindingState::Replaced));
        assert_eq!(l.for_reviewer().count(), 0, "the Reviewer doesn't answer for it");
        l.close("Docs", 2);
        assert_eq!(l.list("TT-1"), None);
    }

    #[test]
    fn a_send_back_always_leaves_something_open() {
        let mut l = Ledger::default();
        let failed = block(r#"{"criteria":[{"text":"Exports","result":"failed","evidence":"empty file"}],"verdict":"changes"}"#);
        l.apply(&failed, 1, None);
        l.leave_open(&failed, "Verdict: changes", 1);
        assert_eq!(l.get("F1").unwrap().finding.problem, "\"Exports\" fails: empty file");
        assert!(l.list("TT-1").unwrap().contains("- Exports: empty file"));
        let mut l = Ledger::default();
        l.leave_open(&block(r#"{"verdict":"changes"}"#), "Rename it all.", 1);
        assert_eq!(l.get("F1").unwrap().finding.problem, "Rename it all.");
    }

    #[test]
    fn a_result_is_kept_only_for_untouched_files_and_no_finding() {
        let files = |f: &[&str]| f.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(untouched(&files(&["src/a.ts", "web"]), &files(&["src/ab.ts", "website/x"])));
        assert!(!untouched(&files(&["./src\\A.ts"]), &files(&["src/a.ts"])));
        assert!(!untouched(&files(&["src/"]), &files(&["src/deep/a.ts"])), "a folder has its files");
        assert!(!untouched(&[], &[]) && !untouched(&files(&[" "]), &[]), "no files named");

        let mut l = Ledger::default();
        let one = r#"{"criteria":[{"text":"A","result":"passed","files":["a.ts"]},{"text":"B","result":"failed","files":["b.ts"]},{"text":"C","result":"passed","files":["c.ts"]},{"text":"D","result":"passed","files":["d.ts"]}],
            "findings":[{"severity":"blocking","problem":"x","file":"c.ts"},{"severity":"blocking","problem":"y","criterion":"d"}]}"#;
        l.apply(&block(one), 1, Some("abc"));
        let may = |l: &Ledger| l.may_carry().iter().map(|p| p.criterion.text.clone()).collect::<Vec<_>>();
        assert_eq!(may(&l), ["A"], "not the failed one, nor what a finding is about");
        // Fixed, but not tested again yet; then it was.
        l.apply(&block(r#"{"earlier":[{"id":"F1","result":"fixed"},{"id":"F2","result":"fixed"}]}"#), 2, Some("def"));
        assert_eq!(may(&l), ["A"]);
        l.apply(&block(r#"{"criteria":[{"text":"c","result":"passed","files":["c.ts"]}]}"#), 2, Some("def"));
        assert_eq!(may(&l), ["A", "c"]);
        l.apply(&block(r#"{"criteria":[{"text":"A","result":"passed","files":["a.ts"]}]}"#), 3, None);
        assert_eq!(may(&l), ["c"], "tested on code that isn't a commit");
        l.new_rounds();
        assert!(may(&l).is_empty() && l.last == 2);
    }

    #[test]
    fn it_is_kept_in_the_cards_folder_and_old_findings_count_as_one() {
        let dir = std::env::temp_dir().join(format!("tt-findings-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(Ledger::read(&dir, true).unwrap(), Ledger::default());
        std::fs::write(dir.join(LIST), "Verdict: changes needed\n- the header").unwrap();
        assert_eq!(Ledger::read(&dir, false).unwrap(), Ledger::default(), "from a review that is over");
        let mut l = Ledger::read(&dir, true).unwrap();
        assert_eq!((l.open_ids(), l.findings[0].sent), (vec!["F1".to_string()], 1));
        assert_eq!(short(&l.findings[0].finding.problem), "the header");
        l.write(&dir, "TT-1").unwrap();
        assert_eq!(Ledger::read(&dir, true).unwrap(), l);
        l.close(REVIEWER, 2);
        l.write(&dir, "TT-1").unwrap();
        assert!(!dir.join(LIST).exists());
        std::fs::write(dir.join(FILE), "{oops").unwrap();
        assert!(Ledger::read(&dir, true).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

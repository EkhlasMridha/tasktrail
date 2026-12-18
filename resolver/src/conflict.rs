//! Conflicted files: parsing, choices per conflict block, the merged result, and the open
//! merge in its worktree (copied from prdigger's `conflict.rs`).
//!
//! The merge worktree is detached at the destination branch with the task branch merged
//! in (`setup::merge`), so LEFT is the destination (ours, the `<<<<<<<` part) and RIGHT is
//! the task branch (theirs). Finishing only writes and stages the files; committing is the
//! daemon's merge finish, with the repository's hooks.

use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::highlight::{Highlighter, Segs};

/// What to keep for one conflict block.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Choice {
    #[default]
    None,
    Left,
    Right,
    LeftThenRight,
    RightThenLeft,
    /// Typed by hand: the block's `edited` lines.
    Edited,
    /// Picked line by line: the block's `picks`.
    Lines,
}

/// In `picks`: this row's left line is kept.
pub const PICK_LEFT: u8 = 1;
/// In `picks`: this row's right line is kept.
pub const PICK_RIGHT: u8 = 2;

impl Choice {
    pub const ALL: [Choice; 7] = [Choice::None, Choice::Left, Choice::Right, Choice::LeftThenRight, Choice::RightThenLeft, Choice::Edited, Choice::Lines];

    pub fn keeps_left(self) -> bool {
        matches!(self, Choice::Left | Choice::LeftThenRight | Choice::RightThenLeft)
    }
    pub fn keeps_right(self) -> bool {
        matches!(self, Choice::Right | Choice::LeftThenRight | Choice::RightThenLeft)
    }
    /// The name Claude and the saved choices use for it.
    pub fn name(self) -> &'static str {
        match self {
            Choice::None => "none yet",
            Choice::Left => "left",
            Choice::Right => "right",
            Choice::LeftThenRight => "left_then_right",
            Choice::RightThenLeft => "right_then_left",
            Choice::Edited => "custom",
            Choice::Lines => "picked_lines",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Seg {
    Same(Vec<String>),
    /// `picks[k]`: which lines of row k (the k-th line of each side) are kept, with
    /// `Choice::Lines`: PICK_LEFT, PICK_RIGHT, both, or 0.
    Conflict { left: Vec<String>, right: Vec<String>, choice: Choice, edited: Vec<String>, picks: Vec<u8> },
}

/// A file that conflicts as a whole: deleted on one side, or binary.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Whole {
    pub left_exists: bool,
    pub right_exists: bool,
    pub binary: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CFile {
    pub path: String,
    pub segs: Vec<Seg>,
    pub whole: Option<Whole>,
    pub crlf: bool,
    pub final_newline: bool,
}

/// One line of a side panel.
#[derive(Clone, Debug, Default)]
pub struct Line {
    pub no: usize,
    pub text: String,
    pub segs: Segs,
}

/// One row of the side-by-side panels: rows line up across the two panels.
#[derive(Clone, Debug)]
pub enum RRow {
    Same(Line, Line),
    /// The title row above conflict block `ci` (index among the file's conflicts).
    Head(usize),
    /// Row `k` of conflict `ci`: the k-th line of each side (either may be missing).
    Pair { ci: usize, k: usize, left: Option<Line>, right: Option<Line> },
}

/// One line of the result panel.
#[derive(Clone, Debug)]
pub enum ResLine {
    Text { no: usize, text: String, from: From, ci: Option<usize> },
    /// A conflict with no choice yet.
    Pending(usize),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum From {
    Both,
    Left,
    Right,
    Edited,
}

/// Whether two sides differ only in trailing spaces and line endings (PLAN-30, 30.11).
pub fn only_spaces(left: &[String], right: &[String]) -> bool {
    left.len() == right.len() && left.iter().zip(right).all(|(l, r)| l.trim_end() == r.trim_end())
}

impl CFile {
    /// Whether conflict `ci` isn't a real one: its sides differ only in trailing spaces or
    /// line endings. Never for a whole-file conflict.
    pub fn only_spaces(&self, ci: usize) -> bool {
        self.whole.is_none() && matches!(self.block(ci), Some(Seg::Conflict { left, right, .. }) if only_spaces(left, right))
    }

    pub fn conflicts(&self) -> usize {
        self.segs.iter().filter(|s| matches!(s, Seg::Conflict { .. })).count()
    }

    pub fn unresolved(&self) -> usize {
        self.segs.iter().filter(|s| matches!(s, Seg::Conflict { choice: Choice::None, .. })).count()
    }

    fn block(&self, ci: usize) -> Option<&Seg> {
        self.segs.iter().filter(|s| matches!(s, Seg::Conflict { .. })).nth(ci)
    }

    fn block_mut(&mut self, ci: usize) -> Option<&mut Seg> {
        self.segs.iter_mut().filter(|s| matches!(s, Seg::Conflict { .. })).nth(ci)
    }

    pub fn conflict_mut(&mut self, ci: usize) -> Option<&mut Choice> {
        match self.block_mut(ci)? {
            Seg::Conflict { choice, .. } => Some(choice),
            Seg::Same(_) => None,
        }
    }

    pub fn choice(&self, ci: usize) -> Choice {
        match self.block(ci) {
            Some(Seg::Conflict { choice, .. }) => *choice,
            _ => Choice::None,
        }
    }

    /// The lines conflict `ci` puts in the file now: the edited text, the chosen
    /// sides, or (with no choice yet) both sides as a starting point for editing.
    pub fn block_lines(&self, ci: usize) -> Vec<String> {
        let Some(Seg::Conflict { left, right, choice, edited, picks }) = self.block(ci) else {
            return Vec::new();
        };
        match choice {
            Choice::Edited => edited.clone(),
            Choice::Lines => picked(left, right, picks).into_iter().map(|(t, _)| t.clone()).collect(),
            Choice::Left => left.clone(),
            Choice::Right => right.clone(),
            Choice::RightThenLeft => right.iter().chain(left).cloned().collect(),
            Choice::None | Choice::LeftThenRight => left.iter().chain(right).cloned().collect(),
        }
    }

    /// Resolve conflict `ci` with lines typed by hand.
    pub fn set_edited(&mut self, ci: usize, lines: Vec<String>) {
        if let Some(Seg::Conflict { choice, edited, .. }) = self.block_mut(ci) {
            *choice = Choice::Edited;
            *edited = lines;
        }
    }

    /// Whether single lines can be picked here (not a deleted or binary file).
    pub fn can_pick_lines(&self) -> bool {
        self.whole.is_none()
    }

    /// Whether line `k` of conflict `ci` (left or right side) is in the result now.
    /// None while the conflict has no choice.
    pub fn line_kept(&self, ci: usize, k: usize, left: bool) -> Option<bool> {
        let Some(Seg::Conflict { choice, picks, .. }) = self.block(ci) else {
            return None;
        };
        let bit = if left { PICK_LEFT } else { PICK_RIGHT };
        match choice {
            Choice::None => None,
            Choice::Edited => Some(false),
            Choice::Lines => Some(picks.get(k).is_some_and(|p| p & bit != 0)),
            c => Some(if left { c.keeps_left() } else { c.keeps_right() }),
        }
    }

    /// Keep or drop one line of conflict `ci`. Starts from what is chosen now (a whole
    /// side, both sides, or nothing), so one key changes one line. Picks that add up to
    /// a whole side (or both) become that plain choice again.
    pub fn toggle_line(&mut self, ci: usize, k: usize, left: bool) {
        if !self.can_pick_lines() {
            return;
        }
        let Some(Seg::Conflict { left: l, right: r, choice, picks, .. }) = self.block_mut(ci) else {
            return;
        };
        let rows = l.len().max(r.len());
        let side = if left { l.len() } else { r.len() };
        if k >= side {
            return; // no line there on this side
        }
        let all = |bits: u8| (0..rows).map(|i| (if i < l.len() { bits & PICK_LEFT } else { 0 }) | (if i < r.len() { bits & PICK_RIGHT } else { 0 })).collect::<Vec<u8>>();
        if *choice != Choice::Lines {
            *picks = match *choice {
                Choice::Left => all(PICK_LEFT),
                Choice::Right => all(PICK_RIGHT),
                Choice::LeftThenRight | Choice::RightThenLeft => all(PICK_LEFT | PICK_RIGHT),
                Choice::None | Choice::Edited | Choice::Lines => vec![0; rows],
            };
        }
        picks.resize(rows, 0);
        picks[k] ^= if left { PICK_LEFT } else { PICK_RIGHT };
        *choice = if *picks == all(PICK_LEFT) && !l.is_empty() {
            Choice::Left
        } else if *picks == all(PICK_RIGHT) && !r.is_empty() {
            Choice::Right
        } else if *picks == all(PICK_LEFT | PICK_RIGHT) && !l.is_empty() && !r.is_empty() {
            Choice::LeftThenRight
        } else {
            Choice::Lines
        };
    }

    /// Whether the block can be edited as text (not a binary file).
    pub fn can_edit(&self) -> bool {
        !self.is_binary()
    }

    /// Whether "keep both" makes sense here.
    pub fn can_keep_both(&self) -> bool {
        self.whole.as_ref().is_none_or(|w| w.left_exists && w.right_exists && !w.binary)
    }

    /// Side-by-side rows, syntax highlighted (plain without a highlighter).
    pub fn rows(&self, hl: Option<&Highlighter>) -> Vec<RRow> {
        let left_lines: Vec<&str> = self.side_lines(true);
        let right_lines: Vec<&str> = self.side_lines(false);
        let colors = |lines: &[&str]| match hl {
            Some(hl) if !self.is_binary() => hl.highlight(&self.path, lines.iter().copied()),
            _ => Vec::new(),
        };
        let (lseg, rseg) = (colors(&left_lines), colors(&right_lines));
        let mk = |i: usize, left: bool| {
            let (lines, segs) = if left { (&left_lines, &lseg) } else { (&right_lines, &rseg) };
            Line { no: i + 1, text: lines[i].to_string(), segs: segs.get(i).cloned().unwrap_or_default() }
        };
        let (mut li, mut ri, mut ci) = (0usize, 0usize, 0usize);
        let mut rows = Vec::new();
        for s in &self.segs {
            match s {
                Seg::Same(v) => {
                    for _ in v {
                        rows.push(RRow::Same(mk(li, true), mk(ri, false)));
                        li += 1;
                        ri += 1;
                    }
                }
                Seg::Conflict { left, right, .. } => {
                    rows.push(RRow::Head(ci));
                    for k in 0..left.len().max(right.len()).max(1) {
                        let l = (k < left.len()).then(|| mk(li + k, true));
                        let r = (k < right.len()).then(|| mk(ri + k, false));
                        rows.push(RRow::Pair { ci, k, left: l, right: r });
                    }
                    li += left.len();
                    ri += right.len();
                    ci += 1;
                }
            }
        }
        rows
    }

    fn is_binary(&self) -> bool {
        self.whole.as_ref().is_some_and(|w| w.binary)
    }

    fn side_lines(&self, left: bool) -> Vec<&str> {
        let mut out = Vec::new();
        for s in &self.segs {
            match s {
                Seg::Same(v) => out.extend(v.iter().map(String::as_str)),
                Seg::Conflict { left: l, right: r, .. } => out.extend(if left { l } else { r }.iter().map(String::as_str)),
            }
        }
        out
    }

    /// The merged file as it stands with the current choices.
    pub fn result(&self) -> Vec<ResLine> {
        let mut out = Vec::new();
        let mut no = 0;
        let mut ci = 0;
        let mut push = |out: &mut Vec<ResLine>, lines: &[String], from: From, c: Option<usize>| {
            for t in lines {
                no += 1;
                out.push(ResLine::Text { no, text: t.clone(), from, ci: c });
            }
        };
        for s in &self.segs {
            match s {
                Seg::Same(v) => push(&mut out, v, From::Both, None),
                Seg::Conflict { left, right, choice, edited, picks } => {
                    match choice {
                        Choice::None => out.push(ResLine::Pending(ci)),
                        Choice::Edited => push(&mut out, edited, From::Edited, Some(ci)),
                        Choice::Lines => {
                            for (t, from) in picked(left, right, picks) {
                                push(&mut out, std::slice::from_ref(t), from, Some(ci));
                            }
                        }
                        Choice::Left => push(&mut out, left, From::Left, Some(ci)),
                        Choice::Right => push(&mut out, right, From::Right, Some(ci)),
                        Choice::LeftThenRight => {
                            push(&mut out, left, From::Left, Some(ci));
                            push(&mut out, right, From::Right, Some(ci));
                        }
                        Choice::RightThenLeft => {
                            push(&mut out, right, From::Right, Some(ci));
                            push(&mut out, left, From::Left, Some(ci));
                        }
                    }
                    ci += 1;
                }
            }
        }
        out
    }

    /// File contents to write, once every conflict has a choice.
    pub fn merged_text(&self) -> Option<String> {
        let mut lines: Vec<&str> = Vec::new();
        for s in &self.segs {
            match s {
                Seg::Same(v) => lines.extend(v.iter().map(String::as_str)),
                Seg::Conflict { left, right, choice, edited, picks } => {
                    let (a, b): (&[String], &[String]) = match choice {
                        Choice::None => return None,
                        Choice::Lines => {
                            lines.extend(picked(left, right, picks).into_iter().map(|(t, _)| t.as_str()));
                            continue;
                        }
                        Choice::Edited => (edited, &[]),
                        Choice::Left => (left, &[]),
                        Choice::Right => (right, &[]),
                        Choice::LeftThenRight => (left, right),
                        Choice::RightThenLeft => (right, left),
                    };
                    lines.extend(a.iter().chain(b).map(String::as_str));
                }
            }
        }
        let nl = if self.crlf { "\r\n" } else { "\n" };
        let mut text = lines.join(nl);
        if self.final_newline && !lines.is_empty() {
            text.push_str(nl);
        }
        Some(text)
    }
}

/// The lines picked one by one, in row order (a row's left line before its right line).
fn picked<'a>(left: &'a [String], right: &'a [String], picks: &[u8]) -> Vec<(&'a String, From)> {
    let mut out = Vec::new();
    for (k, p) in picks.iter().enumerate() {
        if p & PICK_LEFT != 0 {
            if let Some(t) = left.get(k) {
                out.push((t, From::Left));
            }
        }
        if p & PICK_RIGHT != 0 {
            if let Some(t) = right.get(k) {
                out.push((t, From::Right));
            }
        }
    }
    out
}

/// Split a conflicted file into shared parts and conflict blocks.
pub fn parse(path: &str, text: &str) -> Result<CFile> {
    let crlf = text.contains("\r\n");
    let final_newline = text.ends_with('\n');
    let body = text.strip_suffix('\n').unwrap_or(text);
    let mut segs = Vec::new();
    let mut same: Vec<String> = Vec::new();
    // 0 = outside, 1 = left part, 2 = base part (diff3 style, dropped), 3 = right part
    let mut state = 0u8;
    let (mut left, mut right) = (Vec::new(), Vec::new());
    let marker = |l: &str, m: &str| l.starts_with(m) && (l.len() == 7 || l.as_bytes()[7] == b' ');
    for raw in body.split('\n') {
        let l = raw.strip_suffix('\r').unwrap_or(raw);
        match state {
            0 if marker(l, "<<<<<<<") => {
                if !same.is_empty() {
                    segs.push(Seg::Same(std::mem::take(&mut same)));
                }
                state = 1;
            }
            0 => same.push(l.to_string()),
            1 | 2 if marker(l, "=======") => state = 3,
            1 if marker(l, "|||||||") => state = 2,
            1 => left.push(l.to_string()),
            2 => {}
            3 if marker(l, ">>>>>>>") => {
                segs.push(Seg::Conflict { left: std::mem::take(&mut left), right: std::mem::take(&mut right), choice: Choice::None, edited: Vec::new(), picks: Vec::new() });
                state = 0;
            }
            3 => right.push(l.to_string()),
            _ => unreachable!(),
        }
    }
    if state != 0 {
        bail!("{path}: a conflict block is not closed");
    }
    if !same.is_empty() {
        segs.push(Seg::Same(same));
    }
    if !segs.iter().any(|s| matches!(s, Seg::Conflict { .. })) {
        bail!("{path}: no conflict markers");
    }
    Ok(CFile { path: path.to_string(), segs, whole: None, crlf, final_newline })
}

// ---------- the open merge ----------

fn git_out(dir: &Path, args: &[&str]) -> Result<std::process::Output> {
    tasktrail_core::proc::command("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_EDITOR", "true")
        .output()
        .with_context(|| format!("could not run git {}", args.first().unwrap_or(&"")))
}

fn git_ok(dir: &Path, args: &[&str]) -> Result<String> {
    let out = git_out(dir, args)?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let msg = err.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string();
        bail!("git {} failed: {}", args.first().unwrap_or(&""), if msg.is_empty() { format!("{}", out.status) } else { msg });
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// A merge with conflicts, open in its worktree: `task` merged into `into`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub dir: PathBuf,
    /// The task branch (RIGHT).
    pub task: String,
    /// The destination branch (LEFT).
    pub into: String,
    pub files: Vec<CFile>,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Session({} into {}, {} files)", self.task, self.into, self.files.len())
    }
}

/// At most this many lines of each side go into Claude's prompt (it can read the rest).
const DESCRIBE_LINES: usize = 150;

impl Session {
    /// Load the conflicted files of the merge open in `dir`. Fails when none are left.
    pub fn load(dir: &Path, task: &str, into: &str) -> Result<Session> {
        let names = git_ok(dir, &["diff", "--name-only", "--diff-filter=U", "-z"])?;
        let paths: Vec<&str> = names.split('\0').filter(|s| !s.is_empty()).collect();
        if paths.is_empty() {
            bail!("no conflicted files are left in {}", dir.display());
        }
        let files = paths.into_iter().map(|p| load_file(dir, p)).collect::<Result<Vec<_>>>()?;
        Ok(Session { dir: dir.to_path_buf(), task: task.into(), into: into.into(), files })
    }

    pub fn unresolved(&self) -> usize {
        self.files.iter().map(CFile::unresolved).sum()
    }

    pub fn total(&self) -> usize {
        self.files.iter().map(CFile::conflicts).sum()
    }

    /// Picks LEFT for every open conflict whose sides differ only in trailing spaces or
    /// line endings, as a choice the user can still change; nothing is written. The
    /// (file, conflict) pairs picked.
    pub fn pick_spaces(&mut self) -> Vec<(usize, usize)> {
        let mut picked = Vec::new();
        for (fi, f) in self.files.iter_mut().enumerate() {
            for ci in 0..f.conflicts() {
                if f.choice(ci) == Choice::None && f.only_spaces(ci) {
                    if let Some(c) = f.conflict_mut(ci) {
                        *c = Choice::Left;
                        picked.push((fi, ci));
                    }
                }
            }
        }
        picked
    }

    /// How many conflicts go to Claude: those that aren't only spaces and line endings.
    pub fn for_claude(&self) -> usize {
        self.files.iter().map(|f| (0..f.conflicts()).filter(|ci| !f.only_spaces(*ci)).count()).sum()
    }

    /// Write every file with its choices and stage it. Nothing is committed.
    pub fn write_all(&self) -> Result<()> {
        if self.unresolved() > 0 {
            bail!("{} conflict(s) still need a choice", self.unresolved());
        }
        for f in &self.files {
            self.apply(f).with_context(|| format!("could not save {}", f.path))?;
        }
        Ok(())
    }

    fn apply(&self, f: &CFile) -> Result<()> {
        let choice = f.choice(0);
        if let Some(w) = f.whole.as_ref().filter(|_| choice != Choice::Edited) {
            let keep_left = choice == Choice::Left;
            let exists = if keep_left { w.left_exists } else { w.right_exists };
            if matches!(choice, Choice::Left | Choice::Right) {
                if exists {
                    git_ok(&self.dir, &["checkout", if keep_left { "--ours" } else { "--theirs" }, "--", &f.path])?;
                    git_ok(&self.dir, &["add", "--", &f.path])?;
                } else {
                    git_ok(&self.dir, &["rm", "--quiet", "--force", "--", &f.path])?;
                }
                return Ok(());
            }
        }
        let text = f.merged_text().ok_or_else(|| anyhow!("unresolved conflicts left"))?;
        std::fs::write(self.dir.join(&f.path), text)?;
        git_ok(&self.dir, &["add", "--", &f.path])?;
        Ok(())
    }

    /// The conflicts as text for Claude: each block's two sides and its current choice.
    /// Blocks that differ only in spaces and line endings are left out (their numbers stay).
    pub fn describe(&self) -> String {
        let block = |lines: &[String]| {
            let mut t: Vec<&str> = lines.iter().take(DESCRIBE_LINES).map(String::as_str).collect();
            let more = lines.len().saturating_sub(DESCRIBE_LINES);
            let note = format!("… {more} more lines (read the file)");
            if more > 0 {
                t.push(&note);
            }
            format!("````\n{}\n````", t.join("\n"))
        };
        let mut out = String::new();
        for f in &self.files {
            if (0..f.conflicts()).all(|ci| f.only_spaces(ci)) {
                continue;
            }
            out.push_str(&format!("\n## {}\n", f.path));
            if let Some(w) = &f.whole {
                let what = match (w.left_exists, w.right_exists) {
                    (false, _) => format!("deleted on {}", self.into),
                    (_, false) => format!("deleted on {}", self.task),
                    _ => "a binary file".to_string(),
                };
                out.push_str(&format!("Whole-file conflict ({what}): only left or right can be chosen.\n"));
            }
            let mut ci = 0;
            for seg in &f.segs {
                let Seg::Conflict { left, right, choice, .. } = seg else { continue };
                ci += 1;
                if f.only_spaces(ci - 1) {
                    continue;
                }
                out.push_str(&format!(
                    "\n### conflict {ci} (current choice: {})\nLEFT ({}):\n{}\nRIGHT ({}):\n{}\n",
                    choice.name(),
                    self.into,
                    block(left),
                    self.task,
                    block(right)
                ));
                if matches!(choice, Choice::Edited | Choice::Lines) {
                    out.push_str(&format!("Current custom text:\n{}\n", block(&f.block_lines(ci - 1))));
                }
            }
        }
        out
    }
}

fn load_file(dir: &Path, path: &str) -> Result<CFile> {
    let on_disk = std::fs::read(dir.join(path)).ok();
    if let Some(bytes) = &on_disk {
        if !bytes.contains(&0) {
            if let Ok(f) = parse(path, &String::from_utf8_lossy(bytes)) {
                return Ok(f);
            }
        }
    }
    // Deleted on one side, or binary: offer each side's whole version.
    let stage = |n: u8| git_out(dir, &["show", &format!(":{n}:{path}")]).ok().filter(|o| o.status.success()).map(|o| o.stdout);
    let (l, r) = (stage(2), stage(3));
    let binary = [&l, &r].iter().any(|s| s.as_ref().is_some_and(|b| b.contains(&0)));
    let lines = |s: &Option<Vec<u8>>, what: &str| -> Vec<String> {
        match s {
            None => vec![format!("(file deleted on {what})")],
            Some(_) if binary => vec!["(binary file)".to_string()],
            Some(b) => String::from_utf8_lossy(b).lines().map(|l| l.trim_end_matches('\r').to_string()).collect(),
        }
    };
    let crlf = [&l, &r].iter().any(|s| s.as_ref().is_some_and(|b| b.windows(2).any(|w| w == b"\r\n")));
    Ok(CFile {
        path: path.to_string(),
        segs: vec![Seg::Conflict { left: lines(&l, "the destination"), right: lines(&r, "the task branch"), choice: Choice::None, edited: Vec::new(), picks: Vec::new() }],
        whole: Some(Whole { left_exists: l.is_some(), right_exists: r.is_some(), binary }),
        crlf,
        final_newline: true,
    })
}

// ---------- saved choices ----------

/// The choices made so far, saved so the user can stop and continue later.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct MergeProgress {
    pub files: Vec<FileProgress>,
    /// Where the resolver was: file path and conflict number.
    #[serde(default)]
    pub at: Option<(String, usize)>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct FileProgress {
    pub path: String,
    pub blocks: Vec<BlockProgress>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct BlockProgress {
    /// Hash of the block's two sides: the choice only applies to the same conflict.
    pub sides: u64,
    pub choice: Choice,
    #[serde(default)]
    pub edited: Vec<String>,
    #[serde(default)]
    pub picks: Vec<u8>,
}

/// FNV-1a: stable across builds, unlike the standard hasher.
fn sides_hash(left: &[String], right: &[String]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for part in left.iter().map(String::as_str).chain(["\u{1}--"]).chain(right.iter().map(String::as_str)) {
        for b in part.bytes().chain([0u8]) {
            h ^= b as u64;
            h = h.wrapping_mul(0x100_0000_01b3);
        }
    }
    h
}

impl MergeProgress {
    /// The choices made so far (None when nothing is chosen yet).
    pub fn of(s: &Session, at: Option<(String, usize)>) -> Option<Self> {
        let mut any = false;
        let files = s
            .files
            .iter()
            .map(|f| FileProgress {
                path: f.path.clone(),
                blocks: f
                    .segs
                    .iter()
                    .filter_map(|seg| match seg {
                        Seg::Conflict { left, right, choice, edited, picks } => {
                            any |= *choice != Choice::None;
                            Some(BlockProgress { sides: sides_hash(left, right), choice: *choice, edited: edited.clone(), picks: picks.clone() })
                        }
                        Seg::Same(_) => None,
                    })
                    .collect(),
            })
            .collect();
        any.then_some(Self { files, at })
    }

    /// Put the saved choices back. Returns (restored, skipped): skipped conflicts changed since.
    pub fn apply(&self, s: &mut Session) -> (usize, usize) {
        let (mut restored, mut skipped) = (0, 0);
        for fp in &self.files {
            let Some(f) = s.files.iter_mut().find(|f| f.path == fp.path) else {
                skipped += fp.blocks.iter().filter(|b| b.choice != Choice::None).count();
                continue;
            };
            let mut saved = fp.blocks.iter();
            for seg in f.segs.iter_mut() {
                let Seg::Conflict { left, right, choice, edited, picks } = seg else { continue };
                let Some(b) = saved.next() else { break };
                if b.choice == Choice::None {
                    continue;
                }
                if b.sides != sides_hash(left, right) {
                    skipped += 1;
                    continue;
                }
                *choice = b.choice;
                *edited = b.edited.clone();
                *picks = b.picks.clone();
                restored += 1;
            }
        }
        (restored, skipped)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "a\n<<<<<<< HEAD\nmine 1\nmine 2\n=======\ntheirs\n>>>>>>> origin/main\nb\n";

    #[test]
    fn parses_and_merges_blocks() {
        let mut f = parse("x.txt", TEXT).unwrap();
        assert_eq!(f.conflicts(), 1);
        assert!(f.merged_text().is_none());
        *f.conflict_mut(0).unwrap() = Choice::Right;
        assert_eq!(f.merged_text().unwrap(), "a\ntheirs\nb\n");
        *f.conflict_mut(0).unwrap() = Choice::LeftThenRight;
        assert_eq!(f.merged_text().unwrap(), "a\nmine 1\nmine 2\ntheirs\nb\n");
        let hl = Highlighter::new();
        let rows = f.rows(Some(&hl));
        // a, head, 2 paired rows, b
        assert_eq!(rows.len(), 5);
        assert!(matches!(&rows[3], RRow::Pair { left: Some(l), right: None, .. } if l.text == "mine 2" && l.no == 3));
        assert!(matches!(&rows[4], RRow::Same(l, r) if l.no == 4 && r.no == 3));
    }

    #[test]
    fn edited_block_replaces_both_sides() {
        let mut f = parse("x.txt", TEXT).unwrap();
        assert_eq!(f.block_lines(0), ["mine 1", "mine 2", "theirs"]);
        f.set_edited(0, vec!["mine 1".into(), "theirs, fixed".into()]);
        assert_eq!(f.unresolved(), 0);
        assert_eq!(f.merged_text().unwrap(), "a\nmine 1\ntheirs, fixed\nb\n");
        assert!(matches!(&f.result()[2], ResLine::Text { from: From::Edited, ci: Some(0), text, .. } if text == "theirs, fixed"));
        f.set_edited(0, Vec::new());
        assert_eq!(f.merged_text().unwrap(), "a\nb\n");
        *f.conflict_mut(0).unwrap() = Choice::Left;
        assert_eq!(f.block_lines(0), ["mine 1", "mine 2"]);
    }

    fn session(files: Vec<CFile>) -> Session {
        Session { dir: PathBuf::new(), task: "feat".into(), into: "main".into(), files }
    }

    #[test]
    fn describes_conflicts_for_claude() {
        let mut f = parse("x.txt", TEXT).unwrap();
        f.set_edited(0, vec!["mine 1, fixed".into()]);
        let d = session(vec![f]).describe();
        assert!(d.contains("## x.txt") && d.contains("### conflict 1 (current choice: custom)"), "{d}");
        assert!(d.contains("LEFT (main):\n````\nmine 1\nmine 2\n````") && d.contains("RIGHT (feat):\n````\ntheirs\n````"), "{d}");
        assert!(d.contains("Current custom text:\n````\nmine 1, fixed\n````"), "{d}");
    }

    #[test]
    fn conflicts_of_spaces_only_are_picked_and_not_sent() {
        let t = "a\n<<<<<<< HEAD\nx = 1;  \ny\r\n=======\nx = 1;\ny\n>>>>>>> t\nb\n<<<<<<< HEAD\nmine\n=======\ntheirs\n>>>>>>> t\n";
        let spaces = "<<<<<<< HEAD\nz \n=======\nz\n>>>>>>> t\n";
        let mut s = session(vec![parse("x.txt", t).unwrap(), parse("y.txt", spaces).unwrap()]);
        assert!(s.files[0].only_spaces(0) && !s.files[0].only_spaces(1));
        assert_eq!(s.for_claude(), 1);
        let d = s.describe();
        assert!(d.contains("### conflict 2") && !d.contains("### conflict 1") && !d.contains("y.txt"), "{d}");
        assert_eq!(s.pick_spaces(), vec![(0, 0), (1, 0)]);
        assert_eq!((s.files[0].choice(0), s.files[0].choice(1), s.files[1].choice(0)), (Choice::Left, Choice::None, Choice::Left));
        assert_eq!(s.unresolved(), 1, "a suggestion only: the real conflict still waits");
        assert!(s.pick_spaces().is_empty(), "picked once");
        // When every block is only spaces, nothing is left for Claude.
        let all = session(vec![parse("y.txt", spaces).unwrap()]);
        assert_eq!(all.for_claude(), 0);
        assert!(!all.describe().contains("###"));
        // A different number of lines is a real conflict.
        assert!(!only_spaces(&["a".into()], &["a".into(), "".into()]));
    }

    #[test]
    fn keeps_crlf_and_drops_diff3_base() {
        let t = "x\r\n<<<<<<< HEAD\r\nL\r\n||||||| base\r\nB\r\n=======\r\nR\r\n>>>>>>> t\r\n";
        let mut f = parse("y", t).unwrap();
        *f.conflict_mut(0).unwrap() = Choice::Left;
        assert_eq!(f.merged_text().unwrap(), "x\r\nL\r\n");
    }

    #[test]
    fn rejects_files_without_markers() {
        assert!(parse("z", "plain\n").is_err());
        assert!(parse("z", "<<<<<<< a\nx\n").is_err());
    }

    #[test]
    fn picks_single_lines() {
        let text = "top\n<<<<<<< HEAD\nL1\nL2\nL3\n=======\nR1\nR2\n>>>>>>> main\nend\n";
        let mut f = parse("a.txt", text).unwrap();
        assert_eq!(f.line_kept(0, 0, true), None, "no choice yet");
        f.toggle_line(0, 0, true);
        f.toggle_line(0, 1, false);
        assert_eq!(f.choice(0), Choice::Lines);
        assert_eq!(f.merged_text().unwrap(), "top\nL1\nR2\nend\n");
        assert_eq!((f.line_kept(0, 0, true), f.line_kept(0, 0, false)), (Some(true), Some(false)));
        f.toggle_line(0, 1, true);
        assert_eq!(f.block_lines(0), ["L1", "L2", "R2"]);
        f.toggle_line(0, 2, false); // no line there: ignored
        assert_eq!(f.block_lines(0), ["L1", "L2", "R2"]);
        f.toggle_line(0, 1, false);
        f.toggle_line(0, 2, true);
        assert_eq!(f.choice(0), Choice::Left, "picks that make up a whole side become that choice");
        f.toggle_line(0, 0, false);
        assert_eq!((f.choice(0), f.block_lines(0)), (Choice::Lines, vec!["L1".to_string(), "R1".into(), "L2".into(), "L3".into()]));
        let from: Vec<From> = f.result().iter().filter_map(|l| match l { ResLine::Text { from, ci: Some(0), .. } => Some(*from), _ => None }).collect();
        assert_eq!(from, [From::Left, From::Right, From::Left, From::Left]);
        let mut g = parse("b.txt", "<<<<<<< HEAD\nx\n=======\ny\n>>>>>>> main\n").unwrap();
        g.toggle_line(0, 0, true);
        g.toggle_line(0, 0, true);
        assert_eq!((g.choice(0), g.merged_text().unwrap()), (Choice::Lines, String::new()));
    }

    #[test]
    fn saved_choices_come_back_unless_the_conflict_changed() {
        let two = "a\n<<<<<<< HEAD\nL1\n=======\nR1\n>>>>>>> m\nb\n<<<<<<< HEAD\nL2\n=======\nR2\n>>>>>>> m\n";
        let mut s = session(vec![parse("x.txt", TEXT).unwrap(), parse("y.txt", two).unwrap()]);
        assert!(MergeProgress::of(&s, None).is_none(), "nothing chosen yet");
        *s.files[0].conflict_mut(0).unwrap() = Choice::Right;
        s.files[1].set_edited(1, vec!["L2 + R2".into()]);
        let p = MergeProgress::of(&s, Some(("y.txt".into(), 1))).unwrap();
        let json = serde_json::to_string(&p).unwrap();
        let p: MergeProgress = serde_json::from_str(&json).unwrap();

        let mut fresh = session(vec![parse("x.txt", TEXT).unwrap(), parse("y.txt", &two.replace("R2", "R2 changed")).unwrap()]);
        assert_eq!(p.apply(&mut fresh), (1, 1), "the changed conflict is skipped");
        assert_eq!(fresh.files[0].merged_text().unwrap(), "a\ntheirs\nb\n");
        assert_eq!(fresh.files[1].choice(1), Choice::None);
        assert_eq!(p.at, Some(("y.txt".into(), 1)));
    }

    fn run(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    /// A real merge with conflicts, a deleted file and an edit: loaded, resolved, staged.
    #[test]
    fn loads_and_writes_a_real_merge() {
        let base = std::env::temp_dir().join(format!("tt-resolver-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        run(&base, &["init", "--quiet", "-b", "main"]);
        for (k, v) in [("user.name", "T"), ("user.email", "t@example.invalid"), ("commit.gpgsign", "false"), ("core.autocrlf", "false")] {
            run(&base, &["config", k, v]);
        }
        std::fs::write(base.join("f.txt"), "one\ntwo\nthree\n").unwrap();
        std::fs::write(base.join("gone.txt"), "x\n").unwrap();
        run(&base, &["add", "."]);
        run(&base, &["commit", "--quiet", "-m", "base"]);
        run(&base, &["checkout", "--quiet", "-b", "feat"]);
        std::fs::write(base.join("f.txt"), "one\nTWO feat\nthree\n").unwrap();
        std::fs::write(base.join("gone.txt"), "x changed\n").unwrap();
        run(&base, &["commit", "--quiet", "-am", "feat"]);
        run(&base, &["checkout", "--quiet", "main"]);
        std::fs::write(base.join("f.txt"), "one\nTWO main\nthree\n").unwrap();
        run(&base, &["rm", "--quiet", "gone.txt"]);
        run(&base, &["commit", "--quiet", "-am", "main"]);
        let out = std::process::Command::new("git").arg("-C").arg(&base).args(["merge", "--no-ff", "--no-edit", "feat"]).output().unwrap();
        assert!(!out.status.success(), "should conflict");

        let mut s = Session::load(&base, "feat", "main").unwrap();
        assert_eq!(s.files.len(), 2);
        assert!(s.write_all().is_err(), "nothing chosen yet");
        let f = s.files.iter_mut().find(|f| f.path == "f.txt").unwrap();
        assert_eq!(f.block_lines(0), ["TWO main", "TWO feat"], "left is the destination");
        *f.conflict_mut(0).unwrap() = Choice::RightThenLeft;
        let g = s.files.iter_mut().find(|f| f.path == "gone.txt").unwrap();
        assert!(g.whole.as_ref().is_some_and(|w| !w.left_exists && w.right_exists));
        assert!(!g.can_keep_both());
        *g.conflict_mut(0).unwrap() = Choice::Left; // stays deleted, as on main
        s.write_all().unwrap();
        assert!(Session::load(&base, "feat", "main").is_err(), "no conflicts left");
        assert_eq!(std::fs::read_to_string(base.join("f.txt")).unwrap(), "one\nTWO feat\nTWO main\nthree\n");
        assert!(!base.join("gone.txt").exists());
        let _ = std::fs::remove_dir_all(&base);
    }
}

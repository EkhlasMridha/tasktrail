//! The resolver window's state (copied from prdigger's `Resolver`): the current file and
//! conflict, scrolling, focus, line picking and Claude's notes. No UI types: the front end
//! tells it the panel sizes and draws it.

use std::collections::HashMap;

use crate::claude::FixOutcome;
use crate::conflict::{CFile, Choice, RRow, ResLine, Session};
use crate::highlight::Highlighter;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pane {
    Left,
    Right,
    Result,
}

/// Claude working on the conflicts: its session, model and notes.
#[derive(Default, Debug, Clone)]
pub struct ClaudeState {
    /// The session to continue with the next instruction.
    pub session: Option<String>,
    /// `--model` for this session (None: Claude Code's default).
    pub model: Option<String>,
    pub cost: f64,
    /// Claude's last message.
    pub reply: String,
    /// Claude's reason for each conflict it resolved, by (file, conflict).
    pub notes: HashMap<(usize, usize), String>,
    /// A run in progress: when it started (unix seconds).
    pub running: Option<u64>,
}

pub struct Resolver {
    pub session: Session,
    pub file: usize,
    pub conflict: usize,
    pub rows: Vec<RRow>,
    pub scroll: usize,
    pub res_scroll: usize,
    pub hscroll: [usize; 3],
    pub focus: Pane,
    /// Height of the side panels and the result panel, set by the front end.
    pub heights: (usize, usize),
    /// Text width available in each panel, set by the front end.
    pub widths: [usize; 3],
    pub claude: ClaudeState,
    /// The line cursor: row `line` of the current conflict (for picking single lines).
    pub line: usize,
    /// Picking single lines (true) or whole blocks (false).
    pub by_line: bool,
    /// Conflicts pre-picked because their sides differ only in spaces or line endings.
    pub spaces: std::collections::HashSet<(usize, usize)>,
}

impl std::fmt::Debug for Resolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Resolver({:?}, file {}, conflict {})", self.session, self.file, self.conflict)
    }
}

impl Resolver {
    pub fn new(session: Session, hl: Option<&Highlighter>) -> Self {
        let rows = session.files.first().map(|f| f.rows(hl)).unwrap_or_default();
        let mut r = Self {
            session,
            file: 0,
            conflict: 0,
            rows,
            scroll: 0,
            res_scroll: 0,
            hscroll: [0; 3],
            focus: Pane::Left,
            heights: (20, 8),
            widths: [60, 60, 120],
            claude: ClaudeState::default(),
            line: 0,
            by_line: false,
            spaces: Default::default(),
        };
        r.reveal();
        r
    }

    pub fn current(&self) -> &CFile {
        &self.session.files[self.file]
    }

    pub fn select_file(&mut self, i: usize, hl: Option<&Highlighter>) {
        if i < self.session.files.len() && i != self.file {
            self.file = i;
            self.rows = self.session.files[i].rows(hl);
            self.conflict = (0..self.current().conflicts()).find(|&c| self.current().choice(c) == Choice::None).unwrap_or(0);
            self.line = 0;
            self.hscroll = [0; 3];
            self.reveal();
        }
    }

    /// The current file and conflict, to come back to later.
    pub fn place(&self) -> (String, usize) {
        (self.current().path.clone(), self.conflict)
    }

    /// Go to conflict `ci` of the file at `path` (where the resolver was left).
    pub fn go_to(&mut self, path: &str, ci: usize, hl: Option<&Highlighter>) {
        if let Some(i) = self.session.files.iter().position(|f| f.path == path) {
            self.select_file(i, hl);
            self.conflict = ci.min(self.current().conflicts().saturating_sub(1));
            self.line = 0;
            self.reveal();
        }
    }

    /// Scroll both panels and the result so the current conflict is in view.
    pub fn reveal(&mut self) {
        if let Some(pos) = self.rows.iter().position(|r| matches!(r, RRow::Head(c) if *c == self.conflict)) {
            self.scroll = pos.saturating_sub(self.heights.0 / 3);
        }
        let res = self.current().result();
        if let Some(pos) = res.iter().position(|l| match l {
            ResLine::Pending(c) => *c == self.conflict,
            ResLine::Text { ci: Some(c), .. } => *c == self.conflict,
            _ => false,
        }) {
            self.res_scroll = pos.saturating_sub(self.heights.1 / 3);
        }
    }

    /// Keep a side (or both) for the current conflict; the same choice again takes it back.
    pub fn choose(&mut self, c: Choice) {
        if matches!(c, Choice::LeftThenRight | Choice::RightThenLeft) && !self.current().can_keep_both() {
            return;
        }
        let ci = self.conflict;
        let Some(slot) = self.session.files[self.file].conflict_mut(ci) else { return };
        *slot = if *slot == c { Choice::None } else { c };
        self.claude.notes.remove(&(self.file, ci));
        self.reveal();
    }

    /// Resolve conflict `ci` of the current file with lines typed by hand.
    pub fn set_edited(&mut self, ci: usize, lines: Vec<String>) {
        self.conflict = ci;
        self.session.files[self.file].set_edited(ci, lines);
        self.claude.notes.remove(&(self.file, ci));
        self.reveal();
    }

    /// Claude's note on the current conflict, if it resolved it.
    pub fn note(&self) -> Option<&str> {
        self.claude.notes.get(&(self.file, self.conflict)).map(String::as_str)
    }

    /// Picks LEFT for the conflicts that are only spaces or line endings (a suggestion the
    /// user can change). How many.
    pub fn pick_spaces(&mut self, hl: Option<&Highlighter>) -> usize {
        let picked = self.session.pick_spaces();
        let n = picked.len();
        self.spaces.extend(picked);
        if n > 0 {
            self.rows = self.session.files.get(self.file).map(|f| f.rows(hl)).unwrap_or_default();
        }
        n
    }

    /// Put Claude's resolutions in place, as choices the user can still change.
    /// Returns how many were used; ones naming no known conflict are skipped.
    pub fn apply_fixes(&mut self, out: FixOutcome, hl: Option<&Highlighter>) -> usize {
        self.claude.session = Some(out.session).filter(|s| !s.is_empty()).or(self.claude.session.take());
        self.claude.cost += out.cost;
        self.claude.reply = out.reply;
        self.claude.running = None;
        let mut used = 0;
        let mut first = None;
        for fx in out.fixes {
            let Some(fi) = self.session.files.iter().position(|f| f.path == fx.path) else { continue };
            let f = &mut self.session.files[fi];
            if fx.conflict >= f.conflicts() {
                continue;
            }
            let both = matches!(fx.choice, Choice::LeftThenRight | Choice::RightThenLeft);
            if (both && !f.can_keep_both()) || (fx.choice == Choice::Edited && (!f.can_edit() || f.whole.is_some())) {
                continue;
            }
            if fx.choice == Choice::Edited {
                f.set_edited(fx.conflict, fx.lines);
            } else if let Some(slot) = f.conflict_mut(fx.conflict) {
                *slot = fx.choice;
            }
            self.claude.notes.insert((fi, fx.conflict), fx.reason);
            first.get_or_insert((fi, fx.conflict));
            used += 1;
        }
        // Show the first conflict Claude resolved (the rows' colors may be stale otherwise).
        if let Some((fi, ci)) = first {
            if fi != self.file {
                self.select_file(fi, hl);
            }
            self.conflict = ci;
            self.reveal();
        }
        used
    }

    /// Move to the next (or previous) conflict, across files.
    pub fn step(&mut self, forward: bool, hl: Option<&Highlighter>) {
        let n = self.current().conflicts();
        if forward && self.conflict + 1 < n {
            self.conflict += 1;
        } else if !forward && self.conflict > 0 {
            self.conflict -= 1;
        } else {
            let files = self.session.files.len();
            if files < 2 {
                return;
            }
            let next = if forward { (self.file + 1) % files } else { (self.file + files - 1) % files };
            self.select_file(next, hl);
            self.conflict = if forward { 0 } else { self.current().conflicts().saturating_sub(1) };
        }
        self.line = 0;
        self.reveal();
    }

    /// Rows of conflict `ci` in the current file (the longer side's line count).
    pub fn block_rows(&self, ci: usize) -> usize {
        self.rows.iter().filter(|r| matches!(r, RRow::Pair { ci: c, .. } if *c == ci)).count()
    }

    /// Whether row `k` of conflict `ci` has a line on that side (the shorter side has gaps).
    pub fn has_line(&self, ci: usize, k: usize, left: bool) -> bool {
        self.rows.iter().any(|r| match r {
            RRow::Pair { ci: c, k: kk, left: l, right: rr } if *c == ci && *kk == k => {
                if left {
                    l.is_some()
                } else {
                    rr.is_some()
                }
            }
            _ => false,
        })
    }

    /// Keep or drop one line: row `k` of conflict `ci`, on the left or right side.
    pub fn pick(&mut self, ci: usize, k: usize, left: bool) {
        self.conflict = ci;
        self.line = k;
        self.session.files[self.file].toggle_line(ci, k, left);
        self.claude.notes.remove(&(self.file, ci));
    }

    /// Switch between picking whole blocks and single lines. Single lines are picked on a
    /// side panel, so the result panel hands the focus to the left one.
    pub fn set_by_line(&mut self, on: bool) {
        self.by_line = on;
        if on && self.focus == Pane::Result {
            self.focus = Pane::Left;
        }
    }

    /// Move the line cursor; past the end of a conflict it goes on to the next one.
    pub fn move_line(&mut self, forward: bool, hl: Option<&Highlighter>) {
        let n = self.block_rows(self.conflict);
        if forward && self.line + 1 < n {
            self.line += 1;
        } else if !forward && self.line > 0 {
            self.line -= 1;
        } else {
            let before = (self.file, self.conflict);
            self.step(forward, hl);
            if (self.file, self.conflict) != before && !forward {
                self.line = self.block_rows(self.conflict).saturating_sub(1);
            }
        }
        // keep the cursor's row on screen
        if let Some(pos) = self.rows.iter().position(|r| matches!(r, RRow::Pair { ci, k, .. } if *ci == self.conflict && *k == self.line)) {
            let h = self.heights.0.max(1);
            if pos < self.scroll {
                self.scroll = pos.saturating_sub(1);
            } else if pos >= self.scroll + h {
                self.scroll = pos + 1 - h;
            }
        }
    }

    pub fn max_width(&self, pane: Pane) -> usize {
        use unicode_width::UnicodeWidthStr;
        match pane {
            Pane::Result => self
                .current()
                .result()
                .iter()
                .map(|l| match l {
                    ResLine::Text { text, .. } => text.width(),
                    ResLine::Pending(_) => 0,
                })
                .max()
                .unwrap_or(0),
            _ => self
                .rows
                .iter()
                .filter_map(|r| match (r, pane) {
                    (RRow::Same(l, _), Pane::Left) | (RRow::Same(_, l), Pane::Right) => Some(l.text.width()),
                    (RRow::Pair { left: Some(l), .. }, Pane::Left) | (RRow::Pair { right: Some(l), .. }, Pane::Right) => Some(l.text.width()),
                    _ => None,
                })
                .max()
                .unwrap_or(0),
        }
    }

    pub fn scroll_by(&mut self, pane: Pane, dy: isize) {
        let (h, rh) = self.heights;
        let apply = |v: usize, len: usize, page: usize| (v as isize + dy).clamp(0, len.saturating_sub(page) as isize) as usize;
        if pane == Pane::Result {
            let len = self.current().result().len();
            self.res_scroll = apply(self.res_scroll, len, rh);
        } else {
            self.scroll = apply(self.scroll, self.rows.len(), h);
        }
    }

    pub fn hscroll_by(&mut self, pane: Pane, dx: isize) {
        let i = pane as usize;
        let max = self.max_width(pane).saturating_sub(self.widths[i]);
        self.hscroll[i] = (self.hscroll[i] as isize + dx).clamp(0, max as isize) as usize;
    }

    /// The panel sizes changed: keep the scroll positions inside them.
    pub fn set_sizes(&mut self, heights: (usize, usize), widths: [usize; 3]) {
        self.heights = heights;
        self.widths = widths;
        for p in [Pane::Left, Pane::Right, Pane::Result] {
            self.hscroll_by(p, 0);
        }
        self.scroll_by(Pane::Left, 0);
        self.scroll_by(Pane::Result, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude::{Fix, FixOutcome};
    use crate::conflict::parse;

    const TEXT: &str = "a\n<<<<<<< HEAD\nmine 1\nmine 2\n=======\ntheirs\n>>>>>>> origin/main\nb\n";

    fn session(files: Vec<CFile>) -> Session {
        Session { dir: Default::default(), task: "feat".into(), into: "main".into(), files }
    }

    #[test]
    fn applies_claudes_resolutions() {
        let two = "a\n<<<<<<< HEAD\nL1\n=======\nR1\n>>>>>>> m\nb\n<<<<<<< HEAD\nL2\n=======\nR2\n>>>>>>> m\n";
        let mut r = Resolver::new(session(vec![parse("x.txt", TEXT).unwrap(), parse("y.txt", two).unwrap()]), None);
        let fix = |path: &str, conflict, choice, lines: &[&str]| Fix {
            path: path.into(),
            conflict,
            choice,
            lines: lines.iter().map(|l| l.to_string()).collect(),
            reason: format!("why {path} {conflict}"),
        };
        let out = FixOutcome {
            session: "s9".into(),
            reply: "Resolved.".into(),
            fixes: vec![fix("y.txt", 1, Choice::Edited, &["L2 + R2"]), fix("y.txt", 0, Choice::Right, &[]), fix("y.txt", 5, Choice::Left, &[]), fix("nope", 0, Choice::Left, &[])],
            cost: 0.1,
        };
        assert_eq!(r.apply_fixes(out, None), 2, "unknown conflicts are skipped");
        assert_eq!((r.file, r.conflict), (1, 1), "shows the first one Claude resolved");
        assert_eq!(r.current().merged_text().unwrap(), "a\nR1\nb\nL2 + R2\n");
        assert_eq!(r.note(), Some("why y.txt 1"));
        assert_eq!(r.claude.session.as_deref(), Some("s9"));
        r.choose(Choice::Left);
        assert_eq!(r.note(), None, "the user overrides one: Claude's note goes away");
        assert_eq!(r.session.files[0].unresolved(), 1, "the other file is untouched");
    }

    #[test]
    fn steps_across_files_and_picks_lines() {
        let two = "<<<<<<< HEAD\nL1\nL2\n=======\nR1\n>>>>>>> m\n";
        let mut r = Resolver::new(session(vec![parse("x.txt", TEXT).unwrap(), parse("y.txt", two).unwrap()]), None);
        r.step(true, None);
        assert_eq!((r.file, r.conflict), (1, 0));
        r.set_by_line(true);
        r.move_line(true, None);
        assert_eq!(r.line, 1);
        assert!(r.has_line(0, 1, true) && !r.has_line(0, 1, false));
        r.pick(0, 1, true);
        assert_eq!(r.current().merged_text().unwrap(), "L2\n");
        r.choose(Choice::Right);
        r.choose(Choice::Right);
        assert_eq!(r.current().choice(0), Choice::None, "the same choice again takes it back");
        r.step(true, None);
        assert_eq!(r.file, 0, "wraps around");
    }
}

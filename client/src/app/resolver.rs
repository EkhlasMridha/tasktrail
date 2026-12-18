//! The built-in conflict resolver screen (PLAN.md, Step 6, build step 7): the state of
//! prdigger's resolver window and its keys, with no UI types. The front end draws
//! [`ResolverView`] in the areas [`layout`] gives.
//!
//! The choices live here while the screen is open and are sent to the daemon whenever
//! they change, so closing (or a crash) keeps them for later. Committing sends them once
//! more; the daemon writes the files, stages them and commits the merge with hooks.

use std::sync::OnceLock;

use tasktrail_proto::{ClientMsg, ConflictSession, DaemonMsg, MergeProgress};
use tasktrail_resolver::conflict::{Choice, RRow, ResLine};
use tasktrail_resolver::highlight::Highlighter;
use tasktrail_resolver::{Pane, Resolver};

use super::{App, Effect, Screen};
use crate::keys::{Key, KeyCode};
use crate::text::TextArea;

/// Syntax colors, loaded the first time a resolver opens (they take a moment and some memory).
pub(super) fn highlighter() -> &'static Highlighter {
    static HL: OnceLock<Highlighter> = OnceLock::new();
    HL.get_or_init(Highlighter::new)
}

/// A small window over the resolver.
#[derive(Debug, Clone)]
pub enum ResPopup {
    /// Typing conflict `ci`'s lines by hand.
    Edit { ci: usize, area: TextArea },
    /// An instruction for Claude (empty: resolve everything).
    Ask(TextArea),
    /// The model for Claude: 0 is the default, then the models Claude Code lists.
    Model { index: usize },
    ConfirmCommit,
    /// Close: keep the choices for later, or discard them.
    ConfirmClose,
}

#[derive(Debug)]
pub struct ResolverView {
    pub project: String,
    pub card: String,
    pub branch: String,
    pub r: Resolver,
    pub popup: Option<ResPopup>,
    /// The choices as last sent to the daemon.
    saved: Option<MergeProgress>,
}

/// A rectangle in the main area, in cells.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Area {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
}

/// Where each part of the resolver goes in an area of `cols` × `rows`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResLayout {
    pub title: Area,
    pub files: Area,
    pub left: Area,
    pub right: Area,
    pub result: Area,
    pub actions: Area,
    pub foot: Area,
}

pub fn layout(cols: u16, rows: u16) -> ResLayout {
    let line = |y: u16| Area { x: 0, y, w: cols, h: 1 };
    let body = rows.saturating_sub(4);
    let sides = (body * 3 / 5).max(body.min(5));
    let result = body - sides;
    let half = cols / 2;
    ResLayout {
        title: line(0),
        files: line(1),
        left: Area { x: 0, y: 2, w: half, h: sides },
        right: Area { x: half, y: 2, w: cols - half, h: sides },
        result: Area { x: 0, y: 2 + sides, w: cols, h: result },
        actions: line(2 + body),
        foot: line(3 + body),
    }
}

/// Width of the line-number gutter: a column for the ✓ (kept) mark, the number, a space.
pub fn gutter_w(r: &Resolver) -> usize {
    let n = r.rows.len().max(r.current().result().len());
    n.to_string().len().max(3) + 3
}

impl ResolverView {
    /// Tell the resolver how big its panels are (after a resize or a file change).
    fn fit(&mut self, cols: u16, rows: u16) {
        let lay = layout(cols, rows);
        let g = gutter_w(&self.r);
        let inner_w = |a: Area| (a.w as usize).saturating_sub(2 + g);
        self.r.set_sizes(
            (lay.left.h.saturating_sub(2) as usize, lay.result.h.saturating_sub(2) as usize),
            [inner_w(lay.left), inner_w(lay.right), inner_w(lay.result)],
        );
    }

    /// The choices, if they changed since they were last sent.
    fn changed(&mut self) -> Option<ClientMsg> {
        let now = MergeProgress::of(&self.r.session, Some(self.r.place()));
        if now == self.saved {
            return None;
        }
        self.saved = now.clone();
        Some(ClientMsg::SaveResolver { project: self.project.clone(), card: self.card.clone(), branch: self.branch.clone(), progress: now })
    }

    fn progress(&self) -> MergeProgress {
        MergeProgress::of(&self.r.session, Some(self.r.place())).unwrap_or(MergeProgress { files: vec![], at: None })
    }

    /// Choices made in this resolver (not counting ones restored from before).
    pub fn touched(&self) -> bool {
        self.r.session.files.iter().any(|f| f.unresolved() < f.conflicts())
    }

    /// The row under the line cursor: whether it has a left and a right line.
    pub fn cursor_row(&self) -> (bool, bool) {
        self.r
            .rows
            .iter()
            .find_map(|x| match x {
                RRow::Pair { ci, k, left, right } if *ci == self.r.conflict && *k == self.r.line => Some((left.is_some(), right.is_some())),
                _ => None,
            })
            .unwrap_or((false, false))
    }
}

impl App {
    /// R on a card with conflicts: load them into the built-in resolver.
    pub(super) fn open_resolver(&mut self, card: String) -> Vec<Effect> {
        let Some(project) = self.project_id() else { return vec![] };
        let Some(pl) = self.open_merge(&card) else {
            self.message = Some(format!("{card} has no open merge: moving it to a destination board merges it"));
            return vec![];
        };
        if !matches!(pl.state, tasktrail_proto::PlacementState::Conflicts { .. }) {
            self.message = Some(format!("{card}: the merge into {} has no conflicts to resolve ({}): C commits it", pl.branch, pl.state.label()));
            return vec![];
        }
        let branch = pl.branch.clone();
        self.message = Some(format!("{card}: loading the conflicts merging into {branch}…"));
        vec![Effect::Send(ClientMsg::OpenResolver { project, card, branch })]
    }

    pub(super) fn on_resolver_daemon(&mut self, msg: DaemonMsg) -> Vec<Effect> {
        match msg {
            DaemonMsg::ResolverOpened { project, card, branch, mut session, saved } => {
                if self.project_id().as_deref() != Some(project.as_str()) {
                    return vec![];
                }
                let restored = saved.as_ref().map(|p| p.apply(&mut session));
                self.open_resolver_view(project, card, branch, session, saved, restored);
            }
            DaemonMsg::ResolverFixes { card, branch, result, .. } => {
                let Some(v) = self.resolver.as_mut().filter(|v| v.card == card && v.branch == branch) else { return vec![] };
                v.r.claude.running = None;
                self.message = Some(match result {
                    Ok(out) => {
                        let reply = out.reply.clone();
                        let used = v.r.apply_fixes(out, Some(highlighter()));
                        let left = v.r.session.unresolved();
                        let more = if left == 0 { "every conflict has a choice: s commits".to_string() } else { format!("{left} left") };
                        format!("Claude chose {used} resolution(s), {more}. {reply}")
                    }
                    Err(e) => format!("Claude could not resolve the conflicts: {e}"),
                });
                // Claude's choices are kept like the user's own.
                return v.changed().map(Effect::Send).into_iter().collect();
            }
            _ => {}
        }
        vec![]
    }

    fn open_resolver_view(
        &mut self,
        project: String,
        card: String,
        branch: String,
        session: ConflictSession,
        saved: Option<MergeProgress>,
        restored: Option<(usize, usize)>,
    ) {
        let hl = Some(highlighter());
        let total = session.total();
        let mut r = Resolver::new(session, hl);
        let spaces = r.pick_spaces(hl);
        if let Some((path, ci)) = saved.as_ref().and_then(|p| p.at.clone()) {
            r.go_to(&path, ci, hl);
        }
        r.claude.model = self.config.as_ref().map(|c| c.settings.models.resolver.clone()).filter(|m| !m.trim().is_empty());
        self.message = Some(match restored {
            Some((n, 0)) if n > 0 => format!("Continuing where you left off: {n} of {total} conflicts chosen"),
            Some((n, k)) if k > 0 => format!("{n} earlier choice(s) restored; {k} conflict(s) changed since and need a new choice"),
            _ => format!("{total} conflict(s) merging into {branch}: 1–4 keep a side, v picks lines, e edits, c asks Claude, s commits"),
        });
        if spaces > 0 {
            let m = self.message.take().unwrap_or_default();
            self.message = Some(format!("{m}. {spaces} differ only in spaces or line endings: LEFT is picked for them, which you can change"));
        }
        let mut v = ResolverView { project, card, branch, r, popup: None, saved };
        v.fit(self.term_area.0, self.term_area.1);
        self.resolver = Some(Box::new(v));
        self.screen = Screen::Resolver;
    }

    /// The main area changed size.
    pub(super) fn fit_resolver(&mut self) {
        let (cols, rows) = self.term_area;
        if let Some(v) = self.resolver.as_mut() {
            v.fit(cols, rows);
        }
    }

    fn close_resolver(&mut self, keep: bool) -> Vec<Effect> {
        let Some(v) = self.resolver.take() else { return vec![] };
        self.screen = Screen::Card;
        let (total, left) = (v.r.session.total(), v.r.session.unresolved());
        if keep && left < total {
            self.message = Some(format!("Kept {} of {total} choices: R on the card continues where you left off", total - left));
            return vec![];
        }
        self.message = Some(if keep { "Closed the resolver".into() } else { "Discarded your choices".into() });
        let stop = v.r.claude.running.map(|_| ClientMsg::StopResolveClaude { project: v.project.clone(), card: v.card.clone(), branch: v.branch.clone() });
        let forget = ClientMsg::SaveResolver { project: v.project, card: v.card, branch: v.branch, progress: None };
        stop.into_iter().chain([forget]).map(Effect::Send).collect()
    }

    pub(super) fn on_key_resolver(&mut self, key: Key) -> Vec<Effect> {
        let Some(v) = self.resolver.as_mut() else {
            self.screen = Screen::Card;
            return vec![];
        };
        let mut out = if v.popup.is_some() { self.on_key_resolver_popup(key) } else { self.on_key_resolver_main(key) };
        if let Some(msg) = self.resolver.as_mut().and_then(|v| v.changed()) {
            out.push(Effect::Send(msg));
        }
        out
    }

    fn on_key_resolver_popup(&mut self, key: Key) -> Vec<Effect> {
        let models = self.model_choices(tasktrail_proto::Provider::Claude);
        let Some(v) = self.resolver.as_mut() else { return vec![] };
        let Some(popup) = v.popup.as_mut() else { return vec![] };
        let save = key.mods.ctrl && matches!(key.code, KeyCode::Char('s'));
        match popup {
            ResPopup::Edit { ci, area } => {
                if key.code == KeyCode::Esc {
                    v.popup = None;
                } else if save {
                    // Nothing typed drops the block.
                    let (ci, lines) = (*ci, if area.text().is_empty() { vec![] } else { area.lines() });
                    v.popup = None;
                    v.r.set_edited(ci, lines);
                    self.message = Some(format!("Conflict {} edited by hand", ci + 1));
                } else {
                    area.on_key(&key);
                }
            }
            ResPopup::Ask(area) => {
                if key.code == KeyCode::Esc {
                    v.popup = None;
                } else if save {
                    let instruction = Some(area.text()).filter(|t| !t.trim().is_empty());
                    v.popup = None;
                    if v.r.session.for_claude() == 0 {
                        self.message = Some("Every conflict differs only in spaces or line endings, so Claude isn't needed: LEFT is picked for each".into());
                        return vec![];
                    }
                    v.r.claude.running = Some(tasktrail_core::model::now());
                    let label = v.r.claude.model.clone().unwrap_or_else(|| "the default model".into());
                    self.message = Some(format!("Claude ({label}) is reading the conflicts… K stops it"));
                    return vec![Effect::Send(ClientMsg::ResolveWithClaude {
                        project: v.project.clone(),
                        card: v.card.clone(),
                        branch: v.branch.clone(),
                        conflicts: v.r.session.describe(),
                        instruction,
                        session: v.r.claude.session.clone(),
                        model: v.r.claude.model.clone(),
                    })];
                } else {
                    area.on_key(&key);
                }
            }
            ResPopup::Model { index } => match key.code {
                KeyCode::Esc => v.popup = None,
                KeyCode::Up => *index = index.saturating_sub(1),
                KeyCode::Down => *index = (*index + 1).min(models.len()),
                KeyCode::Enter => {
                    let model = index.checked_sub(1).and_then(|i| models.get(i).cloned());
                    v.popup = None;
                    v.r.claude.model = model.clone();
                    let what = model.clone().unwrap_or_else(|| "the default model".into());
                    self.message = Some(format!("Claude uses {what} for these conflicts from its next run (and for new ones)"));
                    // It becomes the resolver's default too.
                    if let Some(cfg) = &self.config {
                        let mut settings = cfg.settings.clone();
                        settings.models.resolver = model.unwrap_or_default();
                        return vec![Effect::Send(ClientMsg::SetGlobalSettings { settings: Box::new(settings) })];
                    }
                }
                _ => {}
            },
            ResPopup::ConfirmCommit => match key.code {
                KeyCode::Enter | KeyCode::Char('y') => {
                    v.popup = None;
                    let msg = ClientMsg::ResolveCommit { project: v.project.clone(), card: v.card.clone(), branch: v.branch.clone(), progress: v.progress() };
                    let branch = v.branch.clone();
                    self.resolver = None;
                    self.screen = Screen::Card;
                    self.message = Some(format!("Writing the resolved files and committing the merge into {branch}…"));
                    return vec![Effect::Send(msg)];
                }
                _ => v.popup = None,
            },
            ResPopup::ConfirmClose => match key.code {
                KeyCode::Enter | KeyCode::Char('y') => return self.close_resolver(true),
                KeyCode::Char('d') => return self.close_resolver(false),
                _ => v.popup = None,
            },
        }
        vec![]
    }

    fn on_key_resolver_main(&mut self, key: Key) -> Vec<Effect> {
        let models = self.model_choices(tasktrail_proto::Provider::Claude);
        let ask = self.want_providers();
        let hl = Some(highlighter());
        let Some(v) = self.resolver.as_mut() else { return vec![] };
        let r = &mut v.r;
        let (h, rh) = r.heights;
        let pane = r.focus;
        let shift = key.mods.shift;
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                if v.touched() {
                    v.popup = Some(ResPopup::ConfirmClose);
                } else {
                    return self.close_resolver(true);
                }
            }
            KeyCode::Tab => {
                r.focus = match r.focus {
                    Pane::Left => Pane::Right,
                    Pane::Right => Pane::Result,
                    Pane::Result => Pane::Left,
                }
            }
            KeyCode::BackTab => {
                r.focus = match r.focus {
                    Pane::Left => Pane::Result,
                    Pane::Right => Pane::Left,
                    Pane::Result => Pane::Right,
                }
            }
            KeyCode::Char('v') if r.by_line => {
                r.set_by_line(false);
                self.message = Some("Picking whole blocks: 1–4 keep a side, ↑ ↓ scroll".into());
            }
            KeyCode::Char('v') if !r.current().can_pick_lines() => self.message = Some("This file conflicts as a whole: keep one side".into()),
            KeyCode::Char('v') => {
                r.set_by_line(true);
                self.message = Some("Picking single lines: ↑ ↓ line · ← → side · Space keeps or drops it · v back to whole blocks".into());
            }
            // line by line: the arrows move the line cursor and pick the side
            KeyCode::Up | KeyCode::Char('k') if r.by_line => r.move_line(false, hl),
            KeyCode::Down | KeyCode::Char('j') if r.by_line => r.move_line(true, hl),
            KeyCode::Left if r.by_line && !shift => r.focus = Pane::Left,
            KeyCode::Right if r.by_line && !shift => r.focus = Pane::Right,
            KeyCode::Char(' ' | '1' | '2') | KeyCode::Enter if r.by_line || key.code == KeyCode::Char(' ') => {
                let (ci, line) = (r.conflict, r.line);
                let side = match key.code {
                    KeyCode::Char('1') => Some(Pane::Left),
                    KeyCode::Char('2') => Some(Pane::Right),
                    _ => Some(r.focus).filter(|p| *p != Pane::Result),
                };
                match side {
                    _ if !r.current().can_pick_lines() => self.message = Some("This file conflicts as a whole: keep one side".into()),
                    None => self.message = Some("Tab to the left or right panel to pick its lines".into()),
                    Some(p) if !r.has_line(ci, line, p == Pane::Left) => {
                        r.set_by_line(true);
                        r.focus = p;
                        self.message = Some(format!("No {} line on this row", if p == Pane::Left { "left" } else { "right" }));
                    }
                    Some(p) => {
                        r.set_by_line(true);
                        r.focus = p;
                        r.pick(ci, line, p == Pane::Left);
                    }
                }
            }
            KeyCode::Up => r.scroll_by(pane, -1),
            KeyCode::Down => r.scroll_by(pane, 1),
            KeyCode::PageUp => r.scroll_by(pane, -((if pane == Pane::Result { rh } else { h }) as isize)),
            KeyCode::PageDown => r.scroll_by(pane, (if pane == Pane::Result { rh } else { h }) as isize),
            KeyCode::Home => r.scroll_by(pane, isize::MIN / 2),
            KeyCode::End => r.scroll_by(pane, isize::MAX / 2),
            KeyCode::Left => r.hscroll_by(pane, -4),
            KeyCode::Right => r.hscroll_by(pane, 4),
            KeyCode::Char('j' | 'k') if r.current().can_pick_lines() => {
                r.set_by_line(true);
                r.move_line(key.code == KeyCode::Char('j'), hl);
            }
            KeyCode::Char('n') => r.step(true, hl),
            KeyCode::Char('p') => r.step(false, hl),
            KeyCode::Char('1') => r.choose(Choice::Left),
            KeyCode::Char('2') => r.choose(Choice::Right),
            KeyCode::Char('3') => r.choose(Choice::LeftThenRight),
            KeyCode::Char('4') => r.choose(Choice::RightThenLeft),
            KeyCode::Char(']') => {
                let next = (r.file + 1) % r.session.files.len();
                r.select_file(next, hl);
            }
            KeyCode::Char('[') => {
                let n = r.session.files.len();
                r.select_file((r.file + n - 1) % n, hl);
            }
            KeyCode::Char('e') => {
                let f = r.current();
                if !f.can_edit() {
                    self.message = Some("A binary file can't be edited: keep the left or the right version".into());
                } else {
                    let ci = r.conflict;
                    v.popup = Some(ResPopup::Edit { ci, area: TextArea::new(&f.block_lines(ci).join("\n")) });
                }
            }
            KeyCode::Char('c') if r.claude.running.is_some() => {
                self.message = Some("Claude is still working on the conflicts; wait for it, or stop it with K".into())
            }
            KeyCode::Char('c') => v.popup = Some(ResPopup::Ask(TextArea::new(""))),
            KeyCode::Char('M') => {
                let index = r.claude.model.as_ref().and_then(|m| models.iter().position(|x| x == m)).map(|i| i + 1).unwrap_or(0);
                v.popup = Some(ResPopup::Model { index });
                return ask;
            }
            KeyCode::Char('K') if r.claude.running.is_some() => {
                self.message = Some("Stopping Claude…".into());
                return vec![Effect::Send(ClientMsg::StopResolveClaude { project: v.project.clone(), card: v.card.clone(), branch: v.branch.clone() })];
            }
            KeyCode::Char('o') => {
                return vec![Effect::Send(ClientMsg::OpenMerge { project: v.project.clone(), card: v.card.clone(), branch: v.branch.clone() })];
            }
            KeyCode::Char('s') if r.claude.running.is_some() => {
                self.message = Some("Claude is still working on the conflicts; wait for it, or stop it with K".into())
            }
            KeyCode::Char('s') => {
                let left = r.session.unresolved();
                if left > 0 {
                    self.message = Some(format!("{left} conflict{} still need{} a choice", if left == 1 { "" } else { "s" }, if left == 1 { "s" } else { "" }));
                } else {
                    v.popup = Some(ResPopup::ConfirmCommit);
                }
            }
            _ => {}
        }
        vec![]
    }

    /// Pasted text goes into the resolver's open text box.
    pub(super) fn paste_resolver(&mut self, text: &str) -> bool {
        match self.resolver.as_mut().and_then(|v| v.popup.as_mut()) {
            Some(ResPopup::Edit { area, .. } | ResPopup::Ask(area)) => {
                area.insert_str(text);
                true
            }
            _ => false,
        }
    }

    pub(super) fn resolver_hints(&self) -> &'static str {
        let Some(v) = &self.resolver else { return "" };
        match &v.popup {
            Some(ResPopup::Edit { .. }) => "type the lines that replace the block · Ctrl+S use them · Esc cancel",
            Some(ResPopup::Ask(_)) => "an instruction for Claude (or nothing) · Ctrl+S send · Esc cancel",
            Some(ResPopup::Model { .. }) => "↑↓ choose · Enter use it (and make it the default) · Esc cancel",
            Some(ResPopup::ConfirmCommit) => "Enter commit · any other key back",
            Some(ResPopup::ConfirmClose) => "Enter keep for later · d discard · any other key back",
            None if v.r.by_line => "↑↓ line · ←→ side · Space keep/drop · 1/2 left/right line · v blocks · n/p conflict · e edit · c Claude · s commit · Esc",
            None => "1–4 keep · n/p conflict · [ ] file · v lines · e edit · c Claude · M model · o editor · s commit · Tab panel · Esc close",
        }
    }
}

/// What the result panel shows for a conflict without a choice.
pub fn pending_text(ci: usize) -> String {
    format!("⚠ Conflict {}: not chosen yet, keep left, right or both, or edit it (e)", ci + 1)
}

/// Whether a result line belongs to the current conflict.
pub fn is_current(r: &Resolver, l: &ResLine) -> bool {
    match l {
        ResLine::Pending(c) => *c == r.conflict,
        ResLine::Text { ci, .. } => *ci == Some(r.conflict),
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::open_app;
    use super::*;
    use tasktrail_proto::{Placement, PlacementState, Stage};
    use tasktrail_resolver::conflict::parse;

    const TEXT: &str = "a\n<<<<<<< HEAD\nmain 1\n=======\ntask 1\ntask 2\n>>>>>>> feat\nb\n";

    fn sent(effects: &[Effect]) -> Vec<&ClientMsg> {
        effects.iter().filter_map(|e| if let Effect::Send(m) = e { Some(m) } else { None }).collect()
    }

    fn with_conflict() -> (App, String) {
        let (mut app, mut p) = open_app(&["a"]);
        let card = app.selected_card().unwrap();
        p.add_destination("dev", Stage::Dev).unwrap();
        let c = p.cards.get_mut(&card).unwrap();
        c.placements.push(Placement {
            branch: "dev".into(),
            state: PlacementState::Conflicts { count: 1 },
            at: 1,
            merge_worktree: Some("D:/m".into()),
            base: Some("abc".into()),
            newer_commits: false,
            picked: None,
        });
        let meta = c.clone();
        app.on_daemon(DaemonMsg::BoardsChanged { project: "p".into(), boards: p.boards.clone() });
        app.on_daemon(DaemonMsg::CardChanged { project: "p".into(), card: meta });
        app.set_term_area(120, 40);
        (app, card)
    }

    fn session() -> ConflictSession {
        ConflictSession { dir: "D:/m".into(), task: "feat".into(), into: "dev".into(), files: vec![parse("x.txt", TEXT).unwrap(), parse("y.txt", TEXT).unwrap()] }
    }

    #[test]
    fn r_opens_the_resolver_and_choices_are_saved_as_they_change() {
        let (mut app, card) = with_conflict();
        app.on_key(Key::plain(KeyCode::Enter)); // the card screen
        let effects = app.on_key(Key::plain(KeyCode::Char('R')));
        assert!(matches!(sent(&effects)[..], [ClientMsg::OpenResolver { branch, .. }] if branch == "dev"), "{effects:?}");

        app.on_daemon(DaemonMsg::ResolverOpened { project: "p".into(), card: card.clone(), branch: "dev".into(), session: session(), saved: None });
        assert_eq!(app.screen, Screen::Resolver);
        let v = app.resolver.as_ref().unwrap();
        assert_eq!(v.r.heights, (19, 13), "sized to the main area");

        // Keep the task's side: saved at once.
        let effects = app.on_key(Key::plain(KeyCode::Char('2')));
        let [ClientMsg::SaveResolver { progress: Some(p), .. }] = &sent(&effects)[..] else { panic!("{effects:?}") };
        assert_eq!(p.files[0].blocks[0].choice, Choice::Right);
        // Taking it back is a change too (nothing chosen: the saved choices are forgotten).
        assert!(matches!(sent(&app.on_key(Key::plain(KeyCode::Char('2'))))[..], [ClientMsg::SaveResolver { progress: None, .. }]));
        // Not all chosen: s refuses.
        app.on_key(Key::plain(KeyCode::Char('1')));
        assert!(app.on_key(Key::plain(KeyCode::Char('s'))).is_empty());
        assert!(app.message.as_deref().unwrap().contains("1 conflict still needs a choice"));

        // Edit the second file's block by hand.
        app.on_key(Key::plain(KeyCode::Char('n')));
        assert_eq!(app.resolver.as_ref().unwrap().r.file, 1);
        app.on_key(Key::plain(KeyCode::Char('e')));
        app.on_paste(" + more".into());
        app.on_key(Key::ctrl('s'));
        let v = app.resolver.as_ref().unwrap();
        assert_eq!(v.r.current().merged_text().unwrap(), "a\nmain 1\ntask 1\ntask 2 + more\nb\n");

        // Commit: confirm, then the choices go to the daemon and the card screen is back.
        app.on_key(Key::plain(KeyCode::Char('s')));
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        let [ClientMsg::ResolveCommit { progress, .. }] = &sent(&effects)[..] else { panic!("{effects:?}") };
        assert_eq!(progress.files.len(), 2);
        assert_eq!(app.screen, Screen::Card);
        assert!(app.resolver.is_none());
    }

    #[test]
    fn saved_choices_come_back_and_closing_can_discard_them() {
        let (mut app, card) = with_conflict();
        let mut s = session();
        *s.files[1].conflict_mut(0).unwrap() = Choice::Left;
        let saved = MergeProgress::of(&s, Some(("y.txt".into(), 0)));
        app.on_daemon(DaemonMsg::ResolverOpened { project: "p".into(), card: card.clone(), branch: "dev".into(), session: session(), saved });
        let v = app.resolver.as_ref().unwrap();
        assert_eq!((v.r.file, v.r.session.unresolved()), (1, 1), "back where it was left");
        assert!(app.message.as_deref().unwrap().contains("Continuing where you left off: 1 of 2"));

        // Ask Claude, with an instruction.
        app.on_key(Key::plain(KeyCode::Char('c')));
        app.on_paste("keep dev's names".into());
        let effects = app.on_key(Key::ctrl('s'));
        let [ClientMsg::ResolveWithClaude { instruction, conflicts, .. }] = &sent(&effects)[..] else { panic!("{effects:?}") };
        assert_eq!(instruction.as_deref(), Some("keep dev's names"));
        assert!(conflicts.contains("## x.txt"));
        let (effects, _) = app.on_daemon(DaemonMsg::ResolverFixes {
            project: "p".into(),
            card: card.clone(),
            branch: "dev".into(),
            result: Ok(tasktrail_proto::FixOutcome {
                session: "s1".into(),
                reply: "Done.".into(),
                fixes: vec![tasktrail_resolver::claude::Fix { path: "x.txt".into(), conflict: 0, choice: Choice::RightThenLeft, lines: vec![], reason: "both".into() }],
                cost: 0.0,
            }),
        });
        let v = app.resolver.as_ref().unwrap();
        assert_eq!((v.r.session.unresolved(), v.r.note()), (0, Some("both")));
        assert!(app.message.as_deref().unwrap().contains("every conflict has a choice"));
        assert!(matches!(sent(&effects)[..], [ClientMsg::SaveResolver { progress: Some(_), .. }]), "Claude's choices are kept: {effects:?}");

        // Close and discard.
        app.on_key(Key::plain(KeyCode::Esc));
        let effects = app.on_key(Key::plain(KeyCode::Char('d')));
        assert!(matches!(sent(&effects)[..], [ClientMsg::SaveResolver { progress: None, .. }]), "{effects:?}");
        assert_eq!(app.screen, Screen::Card);
    }

    #[test]
    fn conflicts_of_spaces_only_need_no_claude_run() {
        let (mut app, card) = with_conflict();
        let spaces = "a\n<<<<<<< HEAD\nkeep \r\n=======\nkeep\n>>>>>>> t\nb\n";
        let s = ConflictSession { dir: "D:/m".into(), task: "feat".into(), into: "dev".into(), files: vec![parse("z.txt", spaces).unwrap()] };
        app.on_daemon(DaemonMsg::ResolverOpened { project: "p".into(), card, branch: "dev".into(), session: s, saved: None });
        let v = app.resolver.as_ref().unwrap();
        assert_eq!((v.r.session.unresolved(), v.r.session.files[0].choice(0)), (0, Choice::Left), "picked as a suggestion");
        assert!(app.message.as_deref().unwrap().contains("differ only in spaces"), "{:?}", app.message);
        app.on_key(Key::plain(KeyCode::Char('c')));
        let effects = app.on_key(Key::ctrl('s'));
        assert!(sent(&effects).is_empty(), "no Claude run: {effects:?}");
        assert!(app.message.as_deref().unwrap().contains("Claude isn't needed"));
        assert!(app.resolver.as_ref().unwrap().r.claude.running.is_none());
    }

    #[test]
    fn the_layout_fills_the_area() {
        let l = layout(100, 30);
        assert_eq!((l.left.w + l.right.w, l.left.h + l.result.h + 4), (100, 30));
        assert_eq!(l.foot.y, 29);
    }
}

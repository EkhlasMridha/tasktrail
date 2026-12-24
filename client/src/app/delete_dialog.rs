//! The delete dialog (PLAN-32, 32.3.2): three boxes, the worktree folder, the branch and
//! the session history, each with what it holds; the usual delete is `d`, Enter.
//!
//! The rows show at once from what the board knows; the daemon's checks fill in their
//! warnings a moment later, and the sizes come last. A row still being checked shows
//! "checking…"; Enter before its check is back is fine: the job runs the same check and
//! keeps a part that would lose work (decision 23). A part with a warning starts unticked;
//! ticking it turns the button into "Delete, including …" in the warning colour, and Enter
//! deletes it, after a backup (decisions 4 and 5).

use tasktrail_core::settings::DeleteDefaults;
use tasktrail_proto::{CardId, CardMeta, DeleteParts, DeletePreview, PartPreview};

/// The three boxes, in the dialog's order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Worktree,
    Branch,
    Sessions,
}

impl Part {
    pub const ALL: [Part; 3] = [Part::Worktree, Part::Branch, Part::Sessions];

    pub fn label(self) -> &'static str {
        match self {
            Part::Worktree => "Worktree folder",
            Part::Branch => "Branch",
            Part::Sessions => "Session history",
        }
    }
}

#[derive(Debug, Clone)]
pub struct DeleteDialog {
    pub card: CardId,
    pub title: String,
    /// The checks, once the daemon sent them.
    pub preview: Option<DeletePreview>,
    /// Which rows the card has, from what the board knows before the checks are back.
    present: [bool; 3],
    /// What each row says before the checks are back.
    what: [String; 3],
    pub ticked: [bool; 3],
    /// Rows the user ticked or unticked: the checks don't change them any more.
    touched: [bool; 3],
    /// The selected row (index into [`DeleteDialog::rows`]).
    pub selected: usize,
    /// The selected row's details (linked repos) are shown (→).
    pub expanded: bool,
}

impl DeleteDialog {
    pub fn new(card: &CardMeta, defaults: DeleteDefaults) -> DeleteDialog {
        let ws = card.workspace.as_ref();
        let has_tree = ws.is_some_and(|w| !w.in_primary && !w.worktree.is_empty()) || !card.linked.is_empty();
        let present = [has_tree, ws.is_some() || !card.linked.is_empty(), !card.sessions.is_empty()];
        let linked = card.linked.len();
        let what = [
            if linked > 0 { format!("{} folders", linked + 1) } else { ws.map(|w| w.worktree.clone()).unwrap_or_default() },
            if linked > 0 { format!("{} branches", linked + 1) } else { ws.map(|w| w.branch.clone()).unwrap_or_default() },
            match card.sessions.len() {
                1 => "1 agent run".into(),
                n => format!("{n} agent runs"),
            },
        ];
        let ticked = [defaults.worktree && present[0], defaults.branch && present[1], defaults.sessions && present[2]];
        DeleteDialog { card: card.id.clone(), title: card.title.clone(), preview: None, present, what, ticked, touched: [false; 3], selected: 0, expanded: false }
    }

    fn part(&self, p: Part) -> Option<&PartPreview> {
        self.preview.as_ref().map(|v| match p {
            Part::Worktree => &v.worktree,
            Part::Branch => &v.branch,
            Part::Sessions => &v.sessions,
        })
    }

    /// The rows the dialog shows (only the parts the card has).
    pub fn rows(&self) -> Vec<Part> {
        Part::ALL.into_iter().filter(|p| self.present(*p)).collect()
    }

    pub fn present(&self, p: Part) -> bool {
        match self.part(p) {
            Some(pp) => pp.present,
            None => self.present[p as usize],
        }
    }

    /// The checks for this row are back.
    pub fn checked(&self, p: Part) -> bool {
        self.preview.is_some() && (p != Part::Sessions || self.part(p).is_some())
    }

    /// The row can't be ticked: the reason, greyed out.
    pub fn greyed(&self, p: Part) -> Option<String> {
        let pp = self.part(p)?;
        if !pp.can {
            return Some(pp.reason.clone().unwrap_or_else(|| "kept".into()));
        }
        if p == Part::Branch && pp.needs_folder && self.present(Part::Worktree) && !self.ticked[Part::Worktree as usize] {
            return Some("kept: still checked out in the folder".into());
        }
        None
    }

    pub fn is_ticked(&self, p: Part) -> bool {
        self.ticked[p as usize] && self.greyed(p).is_none()
    }

    /// What the row holds: the folder and its size, the branch, the runs and their size.
    pub fn what(&self, p: Part) -> String {
        let pp = self.part(p);
        let mut text = pp.map(|x| x.what.clone()).filter(|w| !w.is_empty()).unwrap_or_else(|| self.what[p as usize].clone());
        if let Some(size) = pp.and_then(|x| x.size) {
            text = format!("{text} · {}", tasktrail_core::jobs::size_text(size));
        }
        text
    }

    /// The warning line under the row.
    pub fn warning(&self, p: Part) -> Option<String> {
        self.part(p).and_then(|x| x.warning.clone())
    }

    pub fn details(&self, p: Part) -> Vec<String> {
        self.part(p).map(|x| x.details.clone()).unwrap_or_default()
    }

    /// The checks came: a part with a warning starts unticked, one that can't go is off;
    /// a row the user already changed stays as it is.
    pub fn on_preview(&mut self, preview: DeletePreview) {
        self.preview = Some(preview);
        for p in Part::ALL {
            let i = p as usize;
            if self.touched[i] {
                continue;
            }
            let pp = self.part(p).cloned().unwrap_or_default();
            if !pp.present || !pp.can || pp.warning.is_some() {
                self.ticked[i] = false;
            }
        }
        self.selected = self.selected.min(self.rows().len().saturating_sub(1));
    }

    /// Space or a number: ticks or unticks a row (a greyed one stays as it is).
    pub fn toggle(&mut self, row: usize) {
        let Some(p) = self.rows().get(row).copied() else { return };
        self.selected = row;
        if self.greyed(p).is_some() {
            return;
        }
        let i = p as usize;
        self.ticked[i] = !self.ticked[i];
        self.touched[i] = true;
    }

    /// What Enter sends. A ticked part with its warning showing is forced; one whose
    /// checks aren't back is sent unforced, so the job keeps it if it holds unsaved work.
    pub fn parts(&self) -> DeleteParts {
        let warned = |p: Part| self.is_ticked(p) && self.warning(p).is_some();
        DeleteParts {
            worktree: self.is_ticked(Part::Worktree) && self.present(Part::Worktree),
            branch: self.is_ticked(Part::Branch) && self.present(Part::Branch),
            sessions: self.is_ticked(Part::Sessions) && self.present(Part::Sessions),
            force_worktree: warned(Part::Worktree),
            force_branch: warned(Part::Branch),
        }
    }

    /// What would be lost with the ticked rows: "3 commits that are only here".
    pub fn loses(&self) -> Option<String> {
        let list: Vec<String> = [Part::Worktree, Part::Branch].into_iter().filter(|p| self.is_ticked(*p)).filter_map(|p| self.part(p).and_then(|x| x.loses.clone())).collect();
        (!list.is_empty()).then(|| list.join(" and "))
    }

    /// The button's words (decision 24).
    pub fn button(&self) -> String {
        self.parts().button(self.loses().as_deref())
    }

    /// With nothing but the card, the dialog is a plain yes/no.
    pub fn only_the_card(&self) -> bool {
        self.rows().is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tasktrail_proto::{Workspace, WorkspaceOrigin};

    fn card() -> CardMeta {
        use tasktrail_core::project::ProjectState;
        use tasktrail_proto::ProjectMeta;
        let mut p = ProjectState::new(ProjectMeta { id: "p".into(), name: "shop".into(), repo_path: "/r".into(), origin: None, created_at: 0, settings: Default::default(), last_prefix: None, last_source: None, last_env: None, worktree_tags: Default::default() });
        let c = p.create_card("Fix the login redirect", 1).unwrap();
        let ws = Workspace {
            branch: "feature/login".into(),
            worktree: "D:/work/shop.feature-login".into(),
            origin: WorkspaceOrigin::Existing,
            fork_point: None,
            env: None,
            port: None,
            domain: None,
            host: None,
            host_unlisted: false,
            provider: Default::default(),
            installed: false,
            in_primary: false,
            created: true,
            missing: false,
            deps: None,
        };
        p.set_workspace(&c.id, Some(ws), 0).unwrap()
    }

    fn part(warning: Option<&str>, loses: Option<&str>) -> PartPreview {
        PartPreview { present: true, can: true, warning: warning.map(String::from), loses: loses.map(String::from), what: String::new(), ..Default::default() }
    }

    #[test]
    fn rows_defaults_warnings_and_the_button() {
        let mut d = DeleteDialog::new(&card(), DeleteDefaults::default());
        // Before the checks: the board's rows, ticked by default; Enter sends unforced parts.
        assert_eq!(d.rows(), [Part::Worktree, Part::Branch]);
        assert!(!d.checked(Part::Branch));
        assert_eq!(d.parts(), DeleteParts { worktree: true, branch: true, ..Default::default() });
        assert_eq!(d.button(), "Delete the card, its folder and its branch");
        // The checks: an unmerged branch starts unticked.
        let mut branch = part(Some("3 commits are only here (not in develop, not on origin)"), Some("3 commits that are only here"));
        branch.needs_folder = true;
        d.on_preview(DeletePreview { worktree: part(None, None), branch, sessions: PartPreview::default(), lines: vec![], sized: false });
        assert!(!d.is_ticked(Part::Branch));
        assert_eq!(d.button(), "Delete the card and its folder");
        // Ticking it: the button names the loss, and the branch is forced.
        d.toggle(1);
        assert_eq!(d.button(), "Delete, including 3 commits that are only here");
        assert!(d.parts().force_branch && !d.parts().force_worktree);
        // Unticking the folder greys the branch (checked out there).
        d.toggle(0);
        assert_eq!(d.greyed(Part::Branch).as_deref(), Some("kept: still checked out in the folder"));
        assert_eq!(d.parts(), DeleteParts::default());
        assert_eq!(d.button(), "Delete the card only");
        // A later preview (the sizes) doesn't change rows the user touched.
        let p = d.preview.clone().unwrap();
        d.on_preview(p);
        assert!(!d.ticked[0] && d.ticked[1]);
    }
}

//! Editor windows on a card's worktree (PLAN-29, 29.7 C). The TaskTrail extension runs
//! `tasktrail editor attach` for each folder a VS Code window opens; that connection lives
//! as long as the window, so its drop is the window closing. Nothing is started or stopped
//! because of it: the card only shows it.

use tasktrail_core::model::{now, CardMeta, EditorOpen};
use tasktrail_core::tasktime::span_text;
use tasktrail_proto::{CardId, DaemonMsg, EditorCardInfo, ProjectId};

use crate::projects::timeline;
use crate::state::{ClientId, Daemon};

/// The card an editor connection has open.
#[derive(Debug, Clone)]
pub(crate) struct EditorLink {
    pub project: ProjectId,
    pub card: CardId,
    pub editor: String,
    /// When this window took the focus, while it has it.
    pub focused_since: Option<u64>,
}

/// The editor's name for people: VS Code, Cursor, VSCodium (from `vscode.env.appName`
/// or a short name).
pub(crate) fn editor_label(name: &str) -> String {
    let n = name.to_lowercase();
    if n.contains("cursor") {
        "Cursor".into()
    } else if n.contains("codium") {
        "VSCodium".into()
    } else if n.is_empty() || n.contains("code") {
        "VS Code".into()
    } else {
        name.trim().to_string()
    }
}

/// The same folder, whatever the slashes, a trailing one, or (on Windows) the case.
pub(crate) fn same_path(a: &str, b: &str) -> bool {
    let norm = |p: &str| {
        let p = p.trim().replace('\\', "/");
        let p = p.trim_end_matches('/').to_string();
        if cfg!(windows) {
            p.to_lowercase()
        } else {
            p
        }
    };
    let (a, b) = (norm(a), norm(b));
    !a.is_empty() && a == b
}

/// A window opened: count it on the card.
fn open_window(c: &mut CardMeta, editor: &str, at: u64) -> bool {
    match &mut c.editor {
        Some(e) => e.windows += 1,
        None => c.editor = Some(EditorOpen { editor: editor.into(), since: at, focused_since: None, windows: 1 }),
    }
    true
}

/// A window closed: its focused time is counted; the last one clears the state.
/// Returns how long the card had been open when the last window closed.
fn close_window(c: &mut CardMeta, focused_since: Option<u64>, at: u64) -> Option<u64> {
    if let Some(f) = focused_since {
        c.editor_secs += at.saturating_sub(f);
    }
    let e = c.editor.as_mut()?;
    e.windows = e.windows.saturating_sub(1);
    if focused_since.is_some() {
        e.focused_since = None;
    }
    if e.windows == 0 {
        let since = e.since;
        c.editor = None;
        return Some(at.saturating_sub(since));
    }
    None
}

impl Daemon {
    fn editor_info(&self, project: &str, card: &str) -> Option<EditorCardInfo> {
        let p = self.projects.get(project)?;
        let c = p.state.cards.get(card)?;
        Some(EditorCardInfo {
            project: project.into(),
            repo_path: p.state.meta.repo_path.clone(),
            id: c.id.clone(),
            code: c.code().to_string(),
            title: c.title.clone(),
            board: p.state.board_name(c),
        })
    }

    /// `EditorOpened`: finds the card whose worktree is `path`, keeps its project open for
    /// this connection, and marks the card.
    pub(crate) fn editor_opened(&mut self, client: ClientId, path: &str, editor: &str) {
        let editor = editor_label(editor);
        let mut hit: Option<(ProjectId, CardId)> = None;
        for p in self.store.projects() {
            let found = |cards: &std::collections::HashMap<CardId, CardMeta>| {
                cards.values().find(|c| c.workspace.as_ref().is_some_and(|w| same_path(&w.worktree, path))).map(|c| c.id.clone())
            };
            let card = match self.projects.get(&p.id) {
                Some(l) => found(&l.state.cards),
                None => self.store.load(&p.id).ok().and_then(|s| found(&s.cards)),
            };
            if let Some(card) = card {
                hit = Some((p.id.clone(), card));
                break;
            }
        }
        let Some((project, card)) = hit else {
            self.send(client, &DaemonMsg::EditorCard { card: None });
            return;
        };
        // The project stays read while the window is open; the window hears of its card.
        if !self.projects.contains_key(&project) {
            match self.store.load(&project) {
                Ok(state) => {
                    self.adopt(state);
                }
                Err(_) => {
                    self.send(client, &DaemonMsg::EditorCard { card: None });
                    return;
                }
            }
        }
        if let Some(l) = self.projects.get_mut(&project) {
            l.subscribers.insert(client);
        }
        let at = now();
        // TaskTrail's own `v` already wrote "opened in …" a moment ago: one entry is enough.
        let launched = self.editor_launched.remove(&format!("{project}/{card}")).is_some_and(|t| at.saturating_sub(t) < 120);
        if !launched {
            timeline(&self.store, &project, &card, at, "editor", &format!("opened in {editor}"));
        }
        self.editors.insert(client, EditorLink { project: project.clone(), card: card.clone(), editor: editor.clone(), focused_since: None });
        self.edit_card(&project, &card, |c| open_window(c, &editor, at));
        let info = self.editor_info(&project, &card);
        self.send(client, &DaemonMsg::EditorCard { card: info });
    }

    /// `EditorFocus`: the window took or lost the focus.
    pub(crate) fn editor_focus(&mut self, client: ClientId, focused: bool) {
        let Some(link) = self.editors.get_mut(&client) else { return };
        let at = now();
        let (project, card) = (link.project.clone(), link.card.clone());
        let ended = if focused {
            if link.focused_since.is_some() {
                return;
            }
            link.focused_since = Some(at);
            None
        } else {
            match link.focused_since.take() {
                Some(f) => Some(f),
                None => return,
            }
        };
        self.edit_card(&project, &card, |c| {
            match ended {
                Some(f) => {
                    c.editor_secs += at.saturating_sub(f);
                    if let Some(e) = &mut c.editor {
                        e.focused_since = None;
                    }
                }
                None => {
                    if let Some(e) = &mut c.editor {
                        e.focused_since.get_or_insert(at);
                    }
                }
            }
            true
        });
    }

    /// The connection dropped: the window closed.
    pub(crate) fn editor_closed(&mut self, client: ClientId) {
        let Some(link) = self.editors.remove(&client) else { return };
        let at = now();
        let mut open_for = None;
        self.edit_card(&link.project, &link.card, |c| {
            open_for = close_window(c, link.focused_since, at);
            true
        });
        if let Some(secs) = open_for {
            timeline(&self.store, &link.project, &link.card, at, "editor", &format!("{} closed after {}", link.editor, span_text(secs)));
        }
    }

    /// TaskTrail opened the card in the editor itself (`v`): the extension's own entry,
    /// coming next, is left out.
    pub(crate) fn editor_launched_here(&mut self, project: &str, card: &str) {
        self.editor_launched.insert(format!("{project}/{card}"), now());
    }

    /// A project was read from disk: windows saved as open by a daemon that stopped are not
    /// linked to this one. The extension attaches again and marks its card anew.
    pub(crate) fn clear_lost_editors(&mut self, project: &str) {
        let linked: Vec<CardId> = self.editors.values().filter(|l| l.project == project).map(|l| l.card.clone()).collect();
        let Some(p) = self.projects.get(project) else { return };
        let lost: Vec<CardId> = p.state.cards.values().filter(|c| c.editor.is_some() && !linked.contains(&c.id)).map(|c| c.id.clone()).collect();
        for card in lost {
            self.edit_card(project, &card, |c| {
                c.editor = None;
                true
            });
        }
    }

    /// The card changed: an editor window on it hears its new column.
    pub(crate) fn tell_editors(&mut self, project: &str, card: &str) {
        let to: Vec<ClientId> = self.editors.iter().filter(|(_, l)| l.project == project && l.card == card).map(|(c, _)| *c).collect();
        if to.is_empty() {
            return;
        }
        let info = self.editor_info(project, card);
        for c in to {
            self.send(c, &DaemonMsg::EditorCard { card: info.clone() });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_match_whatever_the_slashes() {
        assert!(same_path("/home/a/wt/TT-3/", "/home/a/wt/TT-3"));
        assert!(same_path("C:\\wt\\TT-3", "C:/wt/TT-3"));
        assert!(!same_path("/home/a/wt/TT-3", "/home/a/wt/TT-30"));
        assert!(!same_path("", ""));
        assert_eq!(editor_label("Visual Studio Code"), "VS Code");
        assert_eq!(editor_label("Cursor"), "Cursor");
        assert_eq!(editor_label("vscode"), "VS Code");
    }

    #[test]
    fn windows_count_and_the_last_one_closes_with_its_focus_time() {
        let mut c = CardMeta { id: "TT-3".into(), home_board: "wip".into(), ..Default::default() };
        open_window(&mut c, "VS Code", 100);
        open_window(&mut c, "VS Code", 200);
        assert_eq!(c.editor.as_ref().map(|e| (e.windows, e.since)), Some((2, 100)));
        // The first window closes after 50 s with the focus: counted, still open.
        assert_eq!(close_window(&mut c, Some(250), 300), None);
        assert_eq!(c.editor_secs, 50);
        assert!(c.editor.is_some());
        assert_eq!(close_window(&mut c, None, 4_420), Some(4_320));
        assert!(c.editor.is_none());
        assert_eq!(span_text(4_320), "1 h 12 m");
    }
}

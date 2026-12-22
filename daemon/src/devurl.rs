//! Where a task's app runs, for its agents (PLAN-29, 29.10): the address in their first
//! prompt and env, `tasktrail dev url`, the card's `dev.json`, and a note when it changes.

use tasktrail_core::urls::TaskUrls;
use tasktrail_core::model::AgentRole;
use tasktrail_proto::DaemonMsg;

use crate::state::{ClientId, Daemon};

/// The note a running agent gets when the app's address changes; `None` when it didn't.
pub(crate) fn change_note(old: Option<&TaskUrls>, new: Option<&TaskUrls>) -> Option<String> {
    let (o, n) = (old.map(TaskUrls::open_url), new.map(TaskUrls::open_url));
    match (o, n) {
        (Some(o), Some(n)) if o != n => Some(format!("The app's address changed: now {n}.")),
        (None, Some(n)) => Some(format!("The app's address changed: now {n}.")),
        _ => None,
    }
}

/// The env every agent session gets besides the address: who it is.
pub(crate) fn role_env(role: AgentRole) -> (String, String) {
    ("TASKTRAIL_ROLE".to_string(), role.key().to_string())
}

impl Daemon {
    /// The card's addresses, checked now; `Err` says why it has none.
    pub(crate) fn task_urls(&mut self, project: &str, card: &str) -> Result<TaskUrls, String> {
        let (ctx, _, _) = self.work_ctx(project).map_err(|e| format!("{e:#}"))?;
        let meta = self.projects.get(project).and_then(|p| p.state.cards.get(card)).cloned().ok_or_else(|| format!("no card {card}"))?;
        let mut urls = tasktrail_setup::dev::task_urls(&ctx, &meta)?;
        // A child project's app is its mother's, which may run for another task.
        if urls.running && urls.mother().is_none() {
            let shared = self.sharers(project, card);
            urls.foreign = !std::iter::once(card).chain(shared.iter().map(|c| c.id.as_str())).any(|c| self.dev_session(c).is_some());
        }
        Ok(urls)
    }

    /// `dev.json` in the card's folder: the addresses as `tasktrail dev url --json` gives
    /// them, for tools that read files. Removed when the card has none.
    pub(crate) fn write_dev_json(&mut self, project: &str, card: &str) -> Option<TaskUrls> {
        let path = self.store.card_dir(project, card).join("dev.json");
        match self.task_urls(project, card) {
            Ok(u) => {
                if let Ok(text) = serde_json::to_string_pretty(&u) {
                    let _ = tasktrail_core::store::write_atomic(&path, text.as_bytes());
                }
                Some(u)
            }
            Err(_) => {
                let _ = std::fs::remove_file(&path);
                None
            }
        }
    }

    /// The card's workspace changed: `dev.json` again, and its running agents hear of a new
    /// address.
    pub(crate) fn address_maybe_changed(&mut self, project: &str, card: &str, old: Option<TaskUrls>) {
        let new = self.write_dev_json(project, card);
        self.sync_app_hosts(project, card, new.as_ref());
        let Some(note) = change_note(old.as_ref(), new.as_ref()) else { return };
        let sessions: Vec<_> = self.agent_links.iter().filter(|(_, l)| l.project == project && l.card == card).map(|(id, _)| id.clone()).collect();
        for id in sessions {
            if self.sessions.get(&id).is_some_and(|s| s.pty.is_some()) {
                self.queue_input(&id, note.clone());
            }
        }
    }

    /// What the card's running agents may open follows its address and the test hosts.
    pub(crate) fn sync_app_hosts(&self, project: &str, card: &str, urls: Option<&TaskUrls>) {
        let Some(settings) = self.projects.get(project).map(|p| &p.state.meta.settings) else { return };
        for (id, link) in self.agent_links.iter().filter(|(_, l)| l.project == project && l.card == card) {
            if self.sessions.get(id).is_some_and(|s| s.pty.is_some()) {
                self.edit_guard(id, |g| {
                    g.places.apps = urls.map(TaskUrls::own_hosts).unwrap_or_default();
                    g.browser.hosts = crate::browser::guard_for(link.role, &Default::default(), urls, settings).hosts;
                });
            }
        }
    }

    /// `tasktrail dev url`: the card's addresses, checked now.
    pub(crate) fn send_dev_url(&mut self, client: ClientId, project: String, card: String) {
        let (urls, why) = match self.task_urls(&project, &card) {
            Ok(u) => (Some(u), None),
            Err(w) => (None, Some(w)),
        };
        self.send(client, &DaemonMsg::DevUrl { project, card, urls, why });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(url: &str) -> TaskUrls {
        TaskUrls { url: url.into(), local: url.into(), host: None, port: 1, running: false, foreign: false, linked: vec![] }
    }

    #[test]
    fn agents_hear_only_of_a_new_address() {
        assert_eq!(change_note(Some(&at("http://a:1")), Some(&at("http://a:1"))), None);
        assert_eq!(
            change_note(Some(&at("http://localhost:1")), Some(&at("http://app.test:1"))).as_deref(),
            Some("The app's address changed: now http://app.test:1.")
        );
        assert!(change_note(None, Some(&at("http://a:1"))).unwrap().contains("now http://a:1"));
        assert_eq!(change_note(Some(&at("http://a:1")), None), None);
    }

    #[test]
    fn the_role_is_in_the_env() {
        assert_eq!(role_env(AgentRole::Planner), ("TASKTRAIL_ROLE".to_string(), "planner".to_string()));
    }
}

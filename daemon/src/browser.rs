//! Turns in the browser. Claude in Chrome works in the user's own browser, and cookies are
//! shared by all ports of a host, so two Reviewers testing at once overwrite each other's
//! login. The user chooses with `agents.browser_turns` whether they test together (the
//! default), or wait: for those on the same domain, or for all. One that waits stays in the
//! queue before it starts, and one that already runs gets its next step when it is its turn.

use std::time::Duration;

use tasktrail_core::browser::{BrowserGuard, TURN_RULE};
use tasktrail_core::capabilities::{Capabilities, TestBrowser, Toggle};
use tasktrail_core::model::{AgentRole, AgentStatus, CardMeta, Provider};
use tasktrail_core::review::Phase;
use tasktrail_core::rules::GuardSession;
use tasktrail_core::settings::{BrowserTurns, ProjectSettings};
use tasktrail_core::urls::TaskUrls;
use tasktrail_proto::SessionId;
use tracing::warn;

use crate::agents::AgentLink;
use crate::state::Daemon;

/// A Reviewer that waits for the user this long gives the browser up.
const HOLD_IDLE: Duration = Duration::from_secs(10 * 60);

const WAIT: &str = "waits for the browser: ";

pub(crate) fn is_browser_wait(text: &str) -> bool {
    text.starts_with(WAIT)
}

/// The project is an app with a dev server.
pub(crate) fn has_app(project: &ProjectSettings) -> bool {
    project.dev.command.as_deref().is_some_and(|c| !c.trim().is_empty()) || !project.dev.when_file.is_empty()
}

/// Whether a Reviewer may test in the shared browser: it was given one, or Claude has its
/// own and the project is an app with a dev server.
fn shares_browser(caps: &Capabilities, provider: Provider, project: &ProjectSettings) -> bool {
    match caps.browser {
        // Its own window, with a login of its own.
        _ if caps.test_browser == TestBrowser::Playwright => false,
        // Playwright alone is a browser of its own, with a login of its own.
        Toggle::On => provider == Provider::Claude || !caps.playwright,
        Toggle::Off => false,
        Toggle::Default => provider == Provider::Claude && has_app(project),
    }
}

/// Whether a Reviewer that tests keeps the browser. `quiet`: since its last sign of work.
fn keeps(status: &AgentStatus, phase: Phase, quiet: Duration) -> bool {
    match status {
        AgentStatus::Starting | AgentStatus::Working => true,
        AgentStatus::Exited { .. } => false,
        // It said what stops it, or shows no activity: the others needn't wait for that.
        _ => phase != Phase::Blocked && quiet < HOLD_IDLE,
    }
}

/// What an agent's browser may do. The Reviewer opens only the task's own app and the
/// project's test hosts; without a known address, only this machine.
pub(crate) fn guard_for(role: AgentRole, caps: &Capabilities, urls: Option<&TaskUrls>, project: &ProjectSettings) -> BrowserGuard {
    let hosts = (role == AgentRole::Reviewer).then(|| {
        let mut hosts = urls.map_or_else(|| ["localhost", "127.0.0.1", "[::1]"].map(String::from).to_vec(), TaskUrls::own_hosts);
        hosts.extend(project.dev.test_hosts.iter().map(|h| h.trim().to_string()));
        hosts
    });
    BrowserGuard { off: caps.browser == Toggle::Off, only: caps.test_browser, busy: false, hosts }
}

impl Daemon {
    fn card_of(&self, project: &str, card: &str) -> Option<&CardMeta> {
        self.projects.get(project).and_then(|p| p.state.cards.get(card))
    }

    /// The domain whose login a card's app uses: its address's, else this machine's.
    fn login_domain(&self, project: &str, card: &str) -> String {
        let url = self.card_of(project, card).and_then(|c| c.workspace.as_ref()).and_then(|w| w.url());
        let host = url.as_deref().and_then(tasktrail_core::urls::host_of).unwrap_or_else(|| "localhost".into());
        tasktrail_core::browser::login_domain(&host).to_string()
    }

    /// A Reviewer that tests in the shared browser now or is about to, or that wanted it
    /// while it reads the code.
    fn tests_in_browser(&self, id: &SessionId, link: &AgentLink) -> Option<Phase> {
        if self.job_in(link) != AgentRole::Reviewer {
            return None;
        }
        let project = self.projects.get(&link.project)?;
        let card = project.state.cards.get(&link.card)?;
        let run = card.sessions.iter().find(|s| s.n == link.run)?;
        let phase = card.review.as_ref().map_or(Phase::Testing, |r| r.phase);
        let shares = shares_browser(&run.capabilities.clone().unwrap_or_default(), run.provider, &project.state.meta.settings);
        (shares && (matches!(phase, Phase::Testing | Phase::Blocked) || self.browser_asked.contains_key(id))).then_some(phase)
    }

    fn keeps_browser(&self, id: &SessionId) -> bool {
        let (Some(link), Some(s)) = (self.agent_links.get(id), self.sessions.get(id)) else { return false };
        s.pty.is_some() && !self.stopped_agents.contains(id) && self.tests_in_browser(id, link).is_some_and(|phase| keeps(&s.info.status, phase, s.last_sign.elapsed()))
    }

    /// What `card`'s Reviewer waits for before it may test in the browser: another card's,
    /// as the settings say.
    fn browser_taken(&self, project: &str, card: &str) -> Option<String> {
        let turns = self.store.global_settings().agents.browser_turns;
        if turns == BrowserTurns::Together {
            return None;
        }
        let me = (project, card);
        let mut cards: Vec<(&str, &str)> = self.browser.iter().filter(|id| self.keeps_browser(id)).filter_map(|id| self.agent_links.get(id)).map(|l| (l.project.as_str(), l.card.as_str())).collect();
        // One being prepared has its turn already.
        cards.extend(self.preparing.keys().filter(|(p, c, r)| *r == self.agent_for(p, AgentRole::Reviewer) && self.starts_in_browser(p, c)).map(|(p, c, _)| (p.as_str(), c.as_str())));
        let domain = self.login_domain(project, card);
        let (project, card) = *cards.iter().rev().find(|c| **c != me && (turns == BrowserTurns::OneByOne || self.login_domain(c.0, c.1) == domain))?;
        let code = self.card_of(project, card).map_or_else(|| card.to_string(), |c| c.code().to_string());
        let place = if turns == BrowserTurns::SameDomain { format!("on {domain}") } else { "in it".to_string() };
        Some(format!("{WAIT}{code}'s Reviewer is testing {place}"))
    }

    /// The card's Reviewer, not running yet, will test in the shared browser.
    fn starts_in_browser(&self, project: &str, card: &str) -> bool {
        let Some(p) = self.projects.get(project) else { return false };
        let Some(c) = p.state.cards.get(card) else { return false };
        if c.review.as_ref().is_some_and(|r| matches!(r.phase, Phase::CodeReview | Phase::Approved)) {
            return false;
        }
        let global = self.store.global_settings();
        let reviewer = self.agent_for(project, AgentRole::Reviewer);
        let provider = c.providers.get(&reviewer).copied().unwrap_or(global.provider);
        let resumes = c.agent(reviewer).filter(|a| a.provider == provider).map(|a| a.session_id.as_str()).filter(|id| !id.is_empty());
        let caps = crate::capabilities::for_start(c, reviewer, provider, resumes, &global, &p.state.meta.settings);
        shares_browser(&caps, provider, &p.state.meta.settings)
    }

    /// Why an agent can't start yet: another Reviewer tests in the browser.
    pub(crate) fn browser_wait(&self, project: &str, card: &str, role: AgentRole) -> Option<String> {
        if role != self.agent_for(project, AgentRole::Reviewer) || !self.starts_in_browser(project, card) {
            return None;
        }
        self.browser_taken(project, card)
    }

    /// A Reviewer just started: the browser is its own while it tests.
    pub(crate) fn browser_started(&mut self, session: &SessionId) {
        if self.agent_links.get(session).is_some_and(|l| self.tests_in_browser(session, l).is_some()) {
            self.browser.push(session.clone());
        }
        self.refresh_browser();
    }

    /// Whether a running Reviewer may have its next step: it gets the browser, or its card
    /// says whom it waits for.
    pub(crate) fn browser_turn(&mut self, session: &SessionId) -> bool {
        let Some(link) = self.agent_links.get(session).cloned() else { return true };
        if self.tests_in_browser(session, &link).is_none() {
            return true;
        }
        if !self.browser.contains(session) {
            if let Some(why) = self.browser_taken(&link.project, &link.card) {
                self.set_waits(&link.project, &link.card, Some(why));
                return false;
            }
            self.browser.push(session.clone());
        }
        if let Some(told) = self.browser_asked.get_mut(session) {
            *told = true;
        }
        self.clear_worktree_wait(&link.project, &link.card);
        self.refresh_browser();
        true
    }

    /// The rule about turns stopped a call: it is told when it is its turn. True when this
    /// was that rule, which isn't one of the user's.
    pub(crate) fn browser_asked(&mut self, session: &SessionId, what: &str) -> bool {
        let turn = what.ends_with(&tasktrail_core::permissions::stopped_by(TURN_RULE));
        if turn {
            self.browser_asked.insert(session.clone(), false);
        }
        turn
    }

    /// Its turn ended because only the browser was left: the card waits for that, not for
    /// the user.
    pub(crate) fn waits_for_browser(&mut self, session: &SessionId) -> bool {
        match self.browser_asked.get(session) {
            Some(false) => {
                self.queue_followup(session, "The browser is free now: carry on testing.".into());
                true
            }
            Some(true) => {
                self.browser_asked.remove(session);
                false
            }
            None => false,
        }
    }

    /// Who has the browser, after anything that may change it; the guards follow.
    pub(crate) fn refresh_browser(&mut self) {
        let kept: Vec<SessionId> = self.browser.iter().filter(|id| self.keeps_browser(id)).cloned().collect();
        self.browser = kept;
        let mut reviewers: Vec<(SessionId, bool)> = self
            .agent_links
            .iter()
            .filter(|(id, l)| self.job_in(l) == AgentRole::Reviewer && self.sessions.get(*id).is_some_and(|s| s.pty.is_some()))
            .map(|(id, l)| (id.clone(), self.tests_in_browser(id, l).is_some()))
            .collect();
        reviewers.sort();
        for (id, tests) in &reviewers {
            let works = self.sessions.get(id).is_some_and(|s| s.info.status == AgentStatus::Working);
            let free = |link: &AgentLink| self.browser_taken(&link.project, &link.card).is_none();
            if *tests && works && !self.browser.contains(id) && self.agent_links.get(id).is_some_and(free) {
                self.browser.push(id.clone());
            }
        }
        for (id, _) in reviewers {
            let taken = self.agent_links.get(&id).is_some_and(|l| self.browser_taken(&l.project, &l.card).is_some());
            let shares = self.agent_links.get(&id).and_then(|l| {
                let p = self.projects.get(&l.project)?;
                let run = p.state.cards.get(&l.card)?.sessions.iter().find(|s| s.n == l.run)?;
                Some(shares_browser(&run.capabilities.clone().unwrap_or_default(), run.provider, &p.state.meta.settings))
            });
            let busy = taken && shares == Some(true) && !self.browser.contains(&id);
            // Its file is written only when that changed.
            if self.browser_busy.contains(&id) != busy {
                let saved = self.edit_guard(&id, |g| g.browser.busy = busy);
                if saved && busy {
                    self.browser_busy.insert(id);
                } else if saved {
                    self.browser_busy.remove(&id);
                }
            }
        }
    }

    pub(crate) fn browser_ended(&mut self, session: &SessionId) {
        self.browser.retain(|s| s != session);
        self.browser_busy.remove(session);
        self.browser_asked.remove(session);
        self.turns_gone(session);
        self.refresh_browser();
    }

    /// Changes a running agent's guard file. False when it couldn't.
    pub(crate) fn edit_guard(&self, session: &SessionId, f: impl FnOnce(&mut GuardSession)) -> bool {
        let daemon = tasktrail_core::paths::daemon_dir();
        let Ok(Some(mut guard)) = GuardSession::read(&daemon, session) else { return false };
        f(&mut guard);
        let saved = serde_json::to_vec_pretty(&guard).map_err(anyhow::Error::from).and_then(|b| tasktrail_core::store::write_atomic(&GuardSession::path(&daemon, session), &b));
        if let Err(e) = &saved {
            warn!(session, "the agent's guard wasn't changed: {e:#}");
        }
        saved.is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn who_shares_the_browser() {
        let mut app = ProjectSettings::default();
        let caps = |browser| Capabilities { browser, ..Default::default() };
        assert!(!shares_browser(&caps(Toggle::Default), Provider::Claude, &app), "no app to test");
        app.dev.command = Some("yarn dev -p {port}".into());
        assert!(shares_browser(&caps(Toggle::Default), Provider::Claude, &app));
        assert!(!shares_browser(&caps(Toggle::Default), Provider::Codex, &app));
        assert!(!shares_browser(&caps(Toggle::Off), Provider::Claude, &app) && shares_browser(&caps(Toggle::On), Provider::Opencode, &ProjectSettings::default()));
        let own = Capabilities { playwright: true, ..caps(Toggle::On) };
        assert!(!shares_browser(&own, Provider::Codex, &app) && shares_browser(&own, Provider::Claude, &app));
        let picked = |test_browser| Capabilities { test_browser, ..Default::default() };
        assert!(!shares_browser(&picked(TestBrowser::Playwright), Provider::Claude, &app) && shares_browser(&picked(TestBrowser::Chrome), Provider::Claude, &app));
    }

    #[test]
    fn a_reviewer_that_waits_for_you_gives_it_up() {
        let long = HOLD_IDLE + Duration::from_secs(1);
        assert!(keeps(&AgentStatus::Working, Phase::Testing, long));
        assert!(keeps(&AgentStatus::WaitingForInput, Phase::Testing, Duration::from_secs(60)));
        assert!(!keeps(&AgentStatus::WaitingForInput, Phase::Testing, long));
        assert!(!keeps(&AgentStatus::Idle, Phase::Blocked, Duration::ZERO), "it said what it needs");
        assert!(!keeps(&AgentStatus::Stalled, Phase::Testing, long));
    }

    #[test]
    fn the_reviewer_opens_the_tasks_app_and_the_test_hosts() {
        let mut p = ProjectSettings::default();
        p.dev.test_hosts = vec!["login.example.com".into()];
        let urls = TaskUrls { url: "http://app.test:20221".into(), port: 20221, ..Default::default() };
        let hosts = |role, urls| guard_for(role, &Capabilities::default(), urls, &p).hosts;
        assert_eq!(hosts(AgentRole::Reviewer, Some(&urls)).unwrap(), ["app.test:20221", "localhost:20221", "127.0.0.1:20221", "login.example.com"]);
        assert!(hosts(AgentRole::Reviewer, None).unwrap().contains(&"localhost".to_string()));
        assert_eq!(hosts(AgentRole::Worker, Some(&urls)), None);
    }
}

//! When an agent's CLI hits its usage limit (PLAN-30.md, 30.17b). TaskTrail learns it from
//! Claude Code's `StopFailure` hook (a `rate_limit` error), else from the limit message at
//! the bottom of the agent's screen. The agent shows "Claude limit · resets …", one
//! notification says so for every agent that hits it, and the board's banner offers the
//! switch (30.17a). A setting can switch by itself, or wait. At the reset, the agents that
//! waited are told to carry on, the others are offered (or given) the way back, and a
//! Commit & log that waited runs.

use std::collections::HashMap;
use std::time::Duration;

use tasktrail_core::model::{now, AgentRole, AgentStatus, Provider, SwitchReason, UsageLimit};
use tasktrail_core::settings::AtLimit;
use tasktrail_proto::{CardId, DaemonMsg, ProjectId, SessionId};
use tracing::{info, warn};

use crate::projects::timeline;
use crate::state::{Daemon, Event};

/// What an agent that waited is told when the limit has reset.
pub(crate) const CARRY_ON: &str = "Your usage limit has reset: carry on where you stopped.";
/// After the reset, how long an agent has to carry on by itself (Claude Code's own
/// automatic continue) before TaskTrail types `CARRY_ON`, so it isn't sent twice.
fn own_continue() -> Duration {
    let secs = std::env::var("TASKTRAIL_LIMIT_GRACE").ok().and_then(|s| s.parse().ok()).unwrap_or(60);
    Duration::from_secs(secs)
}

/// A limit message, to tell one already handled from a new one.
fn line_key(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}
/// Lines at the bottom of the screen looked at for a limit message.
const SCREEN_LINES: usize = 8;

/// A CLI at its limit, as the daemon keeps it.
#[derive(Debug, Clone, Default)]
pub(crate) struct Limit {
    pub(crate) resets_at: Option<u64>,
    pub(crate) resets: Option<String>,
    /// Claude's account at its limit: another one isn't.
    pub(crate) account: Option<String>,
    /// The agents waiting on it.
    pub(crate) agents: Vec<(ProjectId, CardId, AgentRole)>,
}

/// A Commit & log that waits for Claude's limit (decision 21).
#[derive(Debug, Clone)]
pub(crate) struct WaitingCommit {
    pub(crate) project: ProjectId,
    pub(crate) card: CardId,
    pub(crate) why: String,
    pub(crate) time: crate::tasktime::LogTime,
}

/// A `StopFailure` payload says the turn ended on the usage limit (Claude Code: `error`
/// is `rate_limit`; the other field names are tried too, to be checked on the user's
/// machine).
pub(crate) fn is_limit_failure(payload: &serde_json::Value) -> bool {
    ["error", "error_type", "reason", "matcher", "type"]
        .iter()
        .filter_map(|k| payload[*k].as_str())
        .any(|v| {
            let v = v.to_lowercase();
            v.contains("rate_limit") || v.contains("usage_limit") || v.contains("rate limit") || v.contains("usage limit")
        })
}

/// The texts of a `StopFailure` payload that may name the reset.
pub(crate) fn failure_text(payload: &serde_json::Value) -> String {
    ["error_details", "message", "last_assistant_message"].iter().filter_map(|k| payload[*k].as_str()).collect::<Vec<_>>().join("\n")
}

/// The usage limit message in an agent's screen (its last lines), with its reset: when
/// it is known in time (`resets in 2h 10m`, or Claude's `…|<unix time>`), and as written
/// (`resets 3pm`). `None` when the screen shows no limit.
pub(crate) fn limit_on_screen(provider: Provider, screen: &str, now: u64) -> Option<(Option<u64>, Option<String>)> {
    limit_line(provider, screen).map(|hit| reset_of(hit, now))
}

fn limit_line(provider: Provider, screen: &str) -> Option<&str> {
    let lines: Vec<&str> = screen.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let tail = &lines[lines.len().saturating_sub(SCREEN_LINES)..];
    tail.iter().rev().find(|l| is_limit_line(provider, l)).copied()
}

/// The account Claude Code is logged in to.
fn claude_account() -> Option<String> {
    let text = std::fs::read_to_string(crate::providers::claude_config_file().ok()?).ok()?;
    let account = &serde_json::from_str::<serde_json::Value>(&text).ok()?["oauthAccount"];
    let id = account["accountUuid"].as_str()?;
    Some(format!("{id}/{}", account["organizationUuid"].as_str().unwrap_or_default()))
}

/// Seconds since midnight on this computer's clock.
#[cfg(windows)]
fn local_clock() -> Option<u64> {
    // SAFETY: `t` is a valid SYSTEMTIME to write to, and all zeros is one.
    let mut t = unsafe { std::mem::zeroed() };
    unsafe { windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut t) };
    Some(u64::from(t.wHour) * 3600 + u64::from(t.wMinute) * 60 + u64::from(t.wSecond))
}

#[cfg(not(windows))]
fn local_clock() -> Option<u64> {
    None
}

/// Seconds until a reset said as a time of day (`8:40pm`, `3pm (Asia/Dhaka)`), at `clock`
/// seconds since midnight. One less than an hour ago has just come.
fn until_clock(text: &str, clock: u64) -> Option<u64> {
    let word = text.split_whitespace().next()?.to_lowercase();
    let half = ["am", "pm"].into_iter().find(|h| word.ends_with(h));
    let digits = half.map_or(word.as_str(), |h| word.trim_end_matches(h));
    let (h, m) = match digits.split_once(':') {
        Some((h, m)) => (h.parse::<u64>().ok()?, m.parse::<u64>().ok()?),
        None => (half.and(digits.parse::<u64>().ok())?, 0),
    };
    let h = match half {
        Some(_) if !(1..=12).contains(&h) => return None,
        Some("pm") => h % 12 + 12,
        Some(_) => h % 12,
        None => h,
    };
    if h > 23 || m > 59 {
        return None;
    }
    let day = 24 * 3600;
    let left = (h * 3600 + m * 60 + day - clock % day) % day;
    Some(if left > day - 3600 { 0 } else { left })
}

fn is_limit_line(provider: Provider, line: &str) -> bool {
    let l = line.to_lowercase();
    if l.len() > 200 {
        return false;
    }
    let says_limit = l.contains("usage limit reached")
        || l.contains("limit reached")
        || l.contains("hit your usage limit")
        || l.contains("reached your usage limit")
        || (l.contains("you've reached your") && l.contains("limit"))
        || (l.contains("you've hit your") && l.contains("limit"));
    let more = match provider {
        Provider::Claude => false,
        // Their wording is to be checked on the user's machine.
        Provider::Opencode | Provider::Codex => l.contains("rate limit") && (l.contains("try again") || l.contains("reset")),
    };
    (says_limit && (l.contains("reset") || l.contains("upgrade") || l.contains('|') || l.contains("try again") || l.contains("set to continue automatically"))) || more
}

/// The reset a limit line names.
pub(crate) fn reset_of(line: &str, now: u64) -> (Option<u64>, Option<String>) {
    // Claude Code's older form: "Claude AI usage limit reached|1734567890".
    if let Some((_, after)) = line.rsplit_once('|') {
        let digits: String = after.trim().chars().take_while(|c| c.is_ascii_digit()).collect();
        if digits.len() >= 10 {
            if let Ok(at) = digits.parse::<u64>() {
                return (Some(at), None);
            }
        }
    }
    let lower = line.to_lowercase();
    for lead in ["resets in ", "reset in ", "try again in "] {
        if let Some(i) = lower.find(lead) {
            if let Some(secs) = duration_in(&lower[i + lead.len()..]) {
                return (Some(now + secs), None);
            }
        }
    }
    for lead in ["resets at ", "reset at ", "resets ", "will reset at ", "continue automatically at "] {
        if let Some(i) = lower.find(lead) {
            let rest = line[i + lead.len()..].trim();
            let end = rest.find(['.', '·', '∙', '|', '\u{2022}']).unwrap_or(rest.len());
            let when = rest[..end].trim().trim_end_matches(',').trim();
            if !when.is_empty() {
                return (None, Some(when.chars().take(40).collect()));
            }
        }
    }
    (None, None)
}

/// "2h 10m", "45m", "3 hours", "1 hour 5 minutes", "30 min" in seconds.
fn duration_in(text: &str) -> Option<u64> {
    let mut total = 0u64;
    let mut found = false;
    let mut words = text.split_whitespace().peekable();
    while let Some(w) = words.next() {
        let digits: String = w.chars().take_while(|c| c.is_ascii_digit()).collect();
        if digits.is_empty() {
            break;
        }
        let n: u64 = digits.parse().ok()?;
        let mut unit = w[digits.len()..].to_string();
        if unit.is_empty() {
            unit = words.next().unwrap_or("").to_string();
        }
        let unit = unit.trim_end_matches([',', '.']);
        let secs = match unit {
            u if u.starts_with('h') => 3600,
            u if u.starts_with("mi") || u == "m" => 60,
            u if u.starts_with('s') => 1,
            u if u.starts_with('d') => 86_400,
            _ => break,
        };
        total += n * secs;
        found = true;
    }
    found.then_some(total)
}

/// The CLI to move to at a limit (decision 18): opencode, then Codex, then Claude, the
/// first that runs here and isn't the limited one.
pub(crate) fn fallback(limited: Provider, runs: impl Fn(Provider) -> bool, limits: &HashMap<Provider, Limit>) -> Option<Provider> {
    [Provider::Opencode, Provider::Codex, Provider::Claude].into_iter().find(|p| *p != limited && runs(*p) && !limits.contains_key(p))
}

impl Daemon {
    /// The CLIs at their limit, for the windows.
    pub(crate) fn limits_list(&self) -> Vec<UsageLimit> {
        let mut list: Vec<UsageLimit> = self
            .limits
            .iter()
            .map(|(p, l)| UsageLimit { provider: *p, resets_at: l.resets_at, resets: l.resets.clone(), agents: l.agents.iter().map(|(_, c, r)| (c.clone(), *r)).collect() })
            .collect();
        list.sort_by_key(|l| l.provider.key());
        list
    }

    fn broadcast_limits(&mut self) {
        let list = self.limits_list();
        self.broadcast_ui(&DaemonMsg::Limits { list });
    }

    /// The CLI the session runs.
    fn provider_of(&self, session: &SessionId) -> Option<Provider> {
        let link = self.agent_links.get(session)?;
        let c = self.projects.get(&link.project)?.state.cards.get(&link.card)?;
        Some(c.session(link.run).map(|r| r.provider).unwrap_or_else(|| c.providers.get(&link.role).copied().unwrap_or(self.store.global_settings().provider)))
    }

    /// Claude Code's `StopFailure`: a usage limit stops the agent.
    pub(crate) fn on_stop_failure(&mut self, session: &SessionId, payload: &serde_json::Value) {
        if !is_limit_failure(payload) {
            return;
        }
        let Some(provider) = self.provider_of(session) else { return };
        let text = failure_text(payload);
        let (mut at, mut said) = reset_of(&text, now());
        // The reset time is on the screen when the payload doesn't say it.
        if at.is_none() && said.is_none() {
            if let Some((a, s)) = self.sessions.get(session).and_then(|s| limit_on_screen(provider, &s.screen_text(), now())) {
                (at, said) = (a, s);
            }
        }
        self.on_limit(session, provider, at, said);
    }

    /// The watchdog's look at the agents' screens: a limit message Claude Code's hook didn't
    /// report (an older version), or Codex's or opencode's.
    pub(crate) fn check_limits_on_screen(&mut self) {
        // The user logged in to another account: the limit was the old one's.
        if let Some(old) = self.limits.get(&Provider::Claude).and_then(|l| l.account.clone()) {
            if claude_account().is_some_and(|new| new != old) {
                info!("Claude Code is logged in to another account");
                self.on_limit_reset(Provider::Claude);
            }
        }
        let found: Vec<(SessionId, Provider, Option<u64>, Option<String>)> = self
            .agent_links
            .keys()
            .filter_map(|id| {
                let s = self.sessions.get(id).filter(|s| s.pty.is_some())?;
                if !matches!(s.info.status, AgentStatus::Working | AgentStatus::Stalled | AgentStatus::Idle | AgentStatus::WaitingForInput) {
                    return None;
                }
                let provider = self.provider_of(id)?;
                let text = s.screen_text();
                // The message of a limit already handled stays on screen after the reset.
                let line = limit_line(provider, &text)?;
                if self.limit_screens.get(id) == Some(&line_key(line)) {
                    return None;
                }
                let (at, said) = reset_of(line, now());
                Some((id.clone(), provider, at, said))
            })
            .collect();
        for (id, provider, at, said) in found {
            self.on_limit(&id, provider, at, said);
        }
    }

    /// An agent's CLI hit its usage limit.
    pub(crate) fn on_limit(&mut self, session: &SessionId, provider: Provider, resets_at: Option<u64>, resets: Option<String>) {
        let Some(link) = self.agent_links.get(session).cloned() else { return };
        let Some(s) = self.sessions.get_mut(session) else { return };
        if matches!(s.info.status, AgentStatus::Limited { .. }) {
            return;
        }
        let resets_at = resets_at.or_else(|| Some(now() + until_clock(resets.as_deref()?, local_clock()?)?));
        let old = std::mem::replace(&mut s.info.status, AgentStatus::Limited { provider, resets_at, resets: resets.clone() });
        s.info.last_event = Some(s.info.status.label());
        let info = s.info.clone();
        self.agent_time(session, &old);
        self.broadcast_ui(&DaemonMsg::SessionChanged { info });
        self.on_agent_status(session);
        let first = !self.limits.contains_key(&provider);
        let account = if first && provider == Provider::Claude { claude_account() } else { None };
        let limit = self.limits.entry(provider).or_insert_with(|| Limit { account, ..Default::default() });
        if limit.resets_at.is_none() && resets_at.is_some() {
            limit.resets_at = resets_at;
            if let Some(at) = resets_at {
                let events = self.events.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(at.saturating_sub(now()))).await;
                    let _ = events.send(Event::LimitReset { provider, at }).await;
                });
            }
        }
        if limit.resets.is_none() {
            limit.resets = resets;
        }
        let key = (link.project.clone(), link.card.clone(), link.role);
        if !limit.agents.contains(&key) {
            limit.agents.push(key);
        }
        let text = tasktrail_core::model::limit_text(provider, limit.resets_at, limit.resets.as_deref(), now());
        let count = limit.agents.len();
        info!(card = link.card, role = link.role.name(), provider = provider.key(), "usage limit");
        timeline(&self.store, &link.project, &link.card, now(), "agent", &format!("{}: {text}", link.role.name()));
        self.broadcast_limits();
        let settings = self.store.global_settings();
        let runs = |p: Provider| self.providers.as_ref().is_none_or(|list| list.iter().any(|i| i.provider == p && i.problem.is_none()));
        let to = fallback(provider, runs, &self.limits);
        match (settings.agents.at_limit, to) {
            (AtLimit::Switch, Some(to)) => {
                match self.switch_agent(&link.project, &link.card, Some(link.role), false, to, None, false, SwitchReason::UsageLimit) {
                    Ok(said) => self.toast(crate::watch::Toast::Problem, session, &format!("{text}: {said}")),
                    Err(e) => warn!(card = link.card, "switch at the limit not made: {e:#}"),
                }
            }
            // One notification for the account's limit, however many agents hit it.
            (AtLimit::Ask, _) | (AtLimit::Switch, None) if first => {
                let offer = to.map(|p| format!(" O switches them to {}, or wait.", p.name())).unwrap_or_else(|| " Wait for the reset.".into());
                self.toast(crate::watch::Toast::Problem, session, &format!("{text}: {count} agent(s) paused.{offer}"));
            }
            (AtLimit::Wait, _) if first => self.toast(crate::watch::Toast::Problem, session, &format!("{text}: the agents wait for the reset.")),
            _ => {}
        }
    }

    /// An agent at its limit works again (the user typed to it, or its CLI's own continue).
    pub(crate) fn limit_lifted_for(&mut self, session: &SessionId) {
        let Some(provider) = self.provider_of(session) else { return };
        if self.limits.contains_key(&provider) {
            // The CLI takes work again: its limit is over for everyone.
            self.on_limit_reset(provider);
        }
    }

    /// The reset time came (`at`, as it was when the timer was set).
    pub(crate) fn on_limit_timer(&mut self, provider: Provider, at: u64) {
        if self.limits.get(&provider).is_some_and(|l| l.resets_at == Some(at)) {
            self.on_limit_reset(provider);
        }
    }

    /// The CLI's limit is over: the agents that waited carry on, the ones switched away are
    /// offered (or given) the way back, a Commit & log that waited runs.
    pub(crate) fn on_limit_reset(&mut self, provider: Provider) {
        let Some(limit) = self.limits.remove(&provider) else { return };
        info!(provider = provider.key(), "usage limit over");
        self.broadcast_limits();
        // Its message may stay on the screens a while: it isn't a new limit.
        let said: Vec<(SessionId, u64)> = self
            .agent_links
            .keys()
            .filter(|id| self.provider_of(id) == Some(provider))
            .filter_map(|id| Some((id.clone(), line_key(limit_line(provider, &self.sessions.get(id)?.screen_text())?))))
            .collect();
        self.limit_screens.extend(said);
        // The agents still waiting on it: carry on, unless they do by themselves.
        let waiting: Vec<SessionId> = self
            .agent_links
            .iter()
            .filter(|(id, _)| self.sessions.get(*id).is_some_and(|s| s.pty.is_some() && matches!(&s.info.status, AgentStatus::Limited { provider: p, .. } if *p == provider)))
            .map(|(id, _)| id.clone())
            .collect();
        for id in &waiting {
            let events = self.events.clone();
            let id = id.clone();
            tokio::spawn(async move {
                tokio::time::sleep(own_continue()).await;
                let _ = events.send(Event::LimitNudge { session: id }).await;
            });
        }
        // The agents switched away at the limit: back between turns.
        let back = self.store.global_settings().agents.back_after_reset;
        let mut offered = false;
        for (project, card, role) in &limit.agents {
            let away = self
                .projects
                .get(project)
                .and_then(|p| p.state.cards.get(card))
                .and_then(|c| c.switches.get(role))
                .is_some_and(|s| s.reason == SwitchReason::UsageLimit && s.from == provider);
            if !away {
                continue;
            }
            let between = self.agent_session(card, *role).and_then(|id| self.sessions.get(&id)).is_none_or(|s| matches!(s.info.status, AgentStatus::Idle | AgentStatus::WaitingForInput));
            if back && between {
                match self.switch_agent(project, card, Some(*role), false, provider, None, false, SwitchReason::LimitReset) {
                    Ok(said) => timeline(&self.store, project, card, now(), "agent", &said),
                    Err(e) => warn!(card, "back after the reset not made: {e:#}"),
                }
            } else {
                offered = true;
            }
        }
        if let Some(id) = waiting.first().cloned().or_else(|| self.agent_links.keys().next().cloned()) {
            let tail = if offered { " O on a card goes back to it." } else { "" };
            self.toast(crate::watch::Toast::Finished, &id, &format!("{} is available again.{tail}", provider.name()));
        }
        if provider == Provider::Claude {
            let commits = std::mem::take(&mut self.waiting_commits);
            for w in commits {
                if let Err(e) = self.start_commit_log(&w.project, &w.card, 120, 30, &w.why, w.time) {
                    warn!(card = w.card, "the Commit & log that waited didn't start: {e:#}");
                }
            }
        }
        self.pump_queue();
    }

    /// An agent that waited at the limit hasn't carried on by itself since the reset.
    pub(crate) fn on_limit_nudge(&mut self, session: &SessionId) {
        let Some(s) = self.sessions.get_mut(session).filter(|s| s.pty.is_some()) else { return };
        if !matches!(s.info.status, AgentStatus::Limited { .. }) {
            return;
        }
        s.info.status = AgentStatus::Idle;
        s.info.last_event = None;
        let info = s.info.clone();
        self.broadcast_ui(&DaemonMsg::SessionChanged { info });
        self.on_agent_status(session);
        self.queue_input(session, CARRY_ON.to_string());
    }

    /// Claude is at its limit: a Commit & log waits for the reset (decision 21). True when it
    /// was put to wait.
    pub(crate) fn commit_waits_for_limit(&mut self, project: &str, card: &str, why: &str, time: crate::tasktime::LogTime) -> bool {
        let Some(limit) = self.limits.get(&Provider::Claude) else { return false };
        let until = tasktrail_core::model::limit_text(Provider::Claude, limit.resets_at, limit.resets.as_deref(), now());
        if !self.waiting_commits.iter().any(|w| w.project == project && w.card == card) {
            self.waiting_commits.push(WaitingCommit { project: project.into(), card: card.into(), why: why.into(), time });
            timeline(&self.store, project, card, now(), "commit", &format!("Commit & log waits for Claude's limit ({until})"));
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stop_failure_on_the_rate_limit_is_a_limit() {
        assert!(is_limit_failure(&serde_json::json!({"hook_event_name": "StopFailure", "error": "rate_limit"})));
        assert!(!is_limit_failure(&serde_json::json!({"hook_event_name": "StopFailure", "error": "server_error"})));
        assert!(!is_limit_failure(&serde_json::json!({"hook_event_name": "StopFailure"})));
    }

    #[test]
    fn the_limit_and_its_reset_are_read_from_the_screen() {
        let now = 1_000_000;
        let screen = "● Done with the footer.\n\n  ⎿  Claude usage limit reached. Your limit will reset at 3pm (Asia/Dhaka).\n\n> \n";
        assert_eq!(limit_on_screen(Provider::Claude, screen, now), Some((None, Some("3pm (Asia/Dhaka)".into()))));
        let screen = "  5-hour limit reached ∙ resets in 2h 10m\n  /upgrade to increase your usage limit.";
        assert_eq!(limit_on_screen(Provider::Claude, screen, now), Some((Some(now + 2 * 3600 + 600), None)));
        assert_eq!(limit_on_screen(Provider::Claude, "Claude AI usage limit reached|1765700000", now), Some((Some(1_765_700_000), None)));
        assert_eq!(limit_on_screen(Provider::Codex, "■ You've hit your usage limit. Try again in 45 minutes.", now), Some((Some(now + 45 * 60), None)));
        let screen = "\u{273b} Usage limit reached \u{b7} set to continue automatically at 8:40pm\n> \n";
        assert_eq!(limit_on_screen(Provider::Claude, screen, now), Some((None, Some("8:40pm".into()))), "Claude Code winds down by itself");
        // Talk about limits, and an old message scrolled far up, are not a limit.
        assert_eq!(limit_on_screen(Provider::Claude, "I raised the rate limit in config.rs and the tests pass.", now), None);
        let old = format!("Claude usage limit reached. resets 3pm\n{}", "line\n".repeat(20));
        assert_eq!(limit_on_screen(Provider::Claude, &old, now), None);
    }

    #[test]
    fn a_time_of_day_is_the_next_one() {
        let at = |h: u64, m: u64| h * 3600 + m * 60;
        assert_eq!(until_clock("8:40pm", at(18, 22)), Some(at(2, 18)));
        assert_eq!(until_clock("3am (Asia/Dhaka)", at(23, 0)), Some(at(4, 0)));
        assert_eq!((until_clock("12am", at(23, 0)), until_clock("20:40", at(20, 0))), (Some(at(1, 0)), Some(at(0, 40))));
        assert_eq!(until_clock("8:40pm", at(20, 45)), Some(0), "it has just come");
        assert_eq!((until_clock("Jan 5 at 3pm", 0), until_clock("5", 0), until_clock("13pm", 0)), (None, None, None));
    }

    #[test]
    fn the_fallback_is_opencode_then_codex_that_runs() {
        let none = HashMap::new();
        assert_eq!(fallback(Provider::Claude, |_| true, &none), Some(Provider::Opencode));
        assert_eq!(fallback(Provider::Claude, |p| p != Provider::Opencode, &none), Some(Provider::Codex));
        assert_eq!(fallback(Provider::Claude, |p| p == Provider::Claude, &none), None);
        assert_eq!(fallback(Provider::Opencode, |_| true, &none), Some(Provider::Codex));
        let mut both = HashMap::new();
        both.insert(Provider::Codex, Limit::default());
        assert_eq!(fallback(Provider::Opencode, |_| true, &both), Some(Provider::Claude), "a CLI at its own limit isn't offered");
    }
}

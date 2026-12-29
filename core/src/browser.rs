//! What an agent's browser may do: whether it has one, whose turn it is (Claude in Chrome
//! works in the user's own browser, with one login for every task) and which sites it may
//! open. Checked on each tool call, like the user's rules.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::capabilities::TestBrowser;
use crate::rules::{Block, RuleKind};
use crate::urls::host_of;

pub const OFF_RULE: &str = "no browser";
pub const CHOICE_RULE: &str = "the browser chosen for testing";
pub const TURN_RULE: &str = "one browser at a time";
pub const SITES_RULE: &str = "the task's own app";
pub const CODE_RULE: &str = "no code outside the page";

/// An agent session's browser, in its guard file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrowserGuard {
    /// Its settings turn the browser off.
    pub off: bool,
    /// The only browser it may use, when one was chosen.
    pub only: TestBrowser,
    /// Another task's Reviewer has the browser now.
    pub busy: bool,
    /// The only hosts it may open (`host`, `host:port`, `*.host`, `*`). `None`: any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hosts: Option<Vec<String>>,
}

/// A tool that drives a browser: Claude in Chrome's, or an MCP server's such as Playwright.
pub fn is_browser_tool(name: &str) -> bool {
    let name = name.to_lowercase();
    ["chrome", "browser", "playwright", "puppeteer"].iter().any(|w| name.contains(w))
}

/// The addresses a browser call opens, those of a batch's steps too.
fn addresses(input: &Value) -> Vec<&str> {
    let one = |v: &Value| ["url", "uri"].iter().find_map(|k| v[*k].as_str().map(|_| *k)).map(|k| k.to_string());
    let mut out: Vec<&str> = one(input).and_then(|k| input[k.as_str()].as_str()).into_iter().collect();
    for step in input["actions"].as_array().into_iter().flatten() {
        out.extend(addresses(&step["input"]));
        out.extend(one(step).and_then(|k| step[k.as_str()].as_str()));
    }
    out
}

/// Whether the browser may open `url`. What doesn't read as a plain web address is refused.
pub fn may_open(url: &str, hosts: &[String]) -> bool {
    let url = url.trim();
    if matches!(url, "" | "back" | "forward" | "about:blank") {
        return true;
    }
    if url.chars().any(|c| c.is_whitespace() || c.is_control() || c == '\\') {
        return false;
    }
    let (secure, rest) = match url.split_once("://") {
        Some((s, r)) if s.eq_ignore_ascii_case("http") => (false, r),
        Some((s, r)) if s.eq_ignore_ascii_case("https") => (true, r),
        Some(_) => return false,
        None => (true, url),
    };
    let Some(place) = rest.split(['/', '?', '#']).next() else { return false };
    let Some(host) = host_of(place).filter(|h| h.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | ':'))) else { return false };
    let port = match place.rsplit_once(':') {
        Some((_, p)) if !p.ends_with(']') => match p.parse::<u16>() {
            Ok(p) => p,
            Err(_) => return false,
        },
        _ if secure => 443,
        _ => 80,
    };
    hosts.iter().any(|allowed| {
        let allowed = allowed.trim().to_lowercase();
        if allowed == "*" {
            return true;
        }
        let (name, want) = match allowed.rsplit_once(':') {
            Some((h, p)) if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => (h, p.parse::<u16>().ok()),
            _ => (allowed.as_str(), None),
        };
        let same = match name.strip_prefix("*.") {
            Some(parent) => host.strip_suffix(parent).is_some_and(|h| h.ends_with('.')),
            None => host == name.trim_start_matches('[').trim_end_matches(']'),
        };
        same && want.is_none_or(|p| p == port)
    })
}

/// A host as the settings take it: `login.example.com`, `localhost:8080`, `*.example.com`, `*`.
pub fn is_host(text: &str) -> bool {
    let t = text.trim();
    let name = match t.rsplit_once(':') {
        Some((h, p)) if p.parse::<u16>().is_ok() => h,
        _ => t,
    };
    let name = name.strip_prefix("*.").unwrap_or(name);
    t == "*" || (!name.is_empty() && !name.starts_with('.') && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_')))
}

impl BrowserGuard {
    /// Why a tool call may not run, if it drives the browser.
    pub fn check(&self, payload: &Value) -> Option<Block> {
        let tool = payload["tool_name"].as_str().filter(|t| is_browser_tool(t))?;
        let stop = |rule: &str, subject: &str, message: String| Some(Block { rule: rule.into(), kind: RuleKind::Tool, subject: subject.into(), message, column: None });
        if self.off {
            return stop(OFF_RULE, tool, "The browser is off for you (Settings → browser). Carry on without it.".into());
        }
        let named = tool.to_lowercase();
        let other = match self.only {
            TestBrowser::Default => None,
            TestBrowser::Chrome => (!named.contains("claude-in-chrome")).then_some("Claude in Chrome"),
            TestBrowser::Playwright => (!named.contains("playwright")).then_some("Playwright"),
        };
        if let Some(chosen) = other {
            return stop(CHOICE_RULE, tool, format!("The user chose {chosen} for testing: use its tools. If they aren't there, say so with `tasktrail agent tested --result blocked --why \"…\"`."));
        }
        if self.busy {
            return stop(
                TURN_RULE,
                tool,
                "Another task's Reviewer is testing in the browser now, and both would share one login. Test what doesn't need the browser. \
                 If only the browser is left, end your turn without a verdict: TaskTrail tells you when it is your turn."
                    .into(),
            );
        }
        let hosts = self.hosts.as_ref()?;
        // Playwright's `browser_run_code_unsafe` runs in its server, on this machine.
        if tool.to_lowercase().contains("run_code") {
            return stop(CODE_RULE, tool, "That code runs on this machine, not in the page. Use the other browser tools.".into());
        }
        let bad = addresses(&payload["tool_input"]).into_iter().find(|u| !may_open(u, hosts))?;
        stop(
            SITES_RULE,
            &format!("{tool} for {}", bad.chars().take(80).collect::<String>()),
            format!(
                "You may open only this task's app ({}). If the test needs another site, such as a login page, run `tasktrail agent tested --result blocked --why \"…\"`: \
                 the user can add it to this project's test hosts.",
                hosts.join(", ")
            ),
        )
    }
}

/// What a login is shared by: a host without its first name (`invoice.example.com` and
/// `inventory.example.com` are one), or the host itself when it is short or an address.
pub fn login_domain(host: &str) -> &str {
    let host = host.trim_end_matches('.');
    match host.split_once('.') {
        Some((_, rest)) if rest.contains('.') && host.parse::<std::net::IpAddr>().is_err() => rest,
        _ => host,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_login_is_the_domains() {
        assert_eq!(login_domain("invoice.finstylentdev.com"), login_domain("inventory.finstylentdev.com"));
        assert_ne!(login_domain("invoice.finstylentdev.com"), login_domain("invoice.pathaodev.com"));
        assert_eq!((login_domain("localhost"), login_domain("app.test"), login_domain("127.0.0.1")), ("localhost", "app.test", "127.0.0.1"));
    }

    #[test]
    fn only_the_chosen_browser_is_used() {
        let rule = |only, tool: &str| BrowserGuard { only, ..Default::default() }.check(&json!({"tool_name": tool, "tool_input": {}})).map(|b| b.rule);
        let (chrome, playwright) = ("mcp__claude-in-chrome__navigate", "mcp__playwright__browser_navigate");
        assert_eq!((rule(TestBrowser::Default, chrome), rule(TestBrowser::Default, playwright)), (None, None));
        assert_eq!((rule(TestBrowser::Chrome, chrome), rule(TestBrowser::Chrome, playwright)), (None, Some(CHOICE_RULE.to_string())));
        assert_eq!((rule(TestBrowser::Playwright, chrome), rule(TestBrowser::Playwright, playwright)), (Some(CHOICE_RULE.to_string()), None));
        assert_eq!(rule(TestBrowser::Playwright, "Read"), None);
    }

    fn hosts(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn only_the_listed_hosts_open() {
        let h = hosts(&["localhost:20221", "app.dev.test:20221", "login.example.com", "*.sso.test"]);
        for ok in ["http://localhost:20221/a?b=http://evil.com", "http://APP.dev.test:20221", "localhost:20221/x", "https://login.example.com/start", "login.example.com", "http://a.sso.test:81", "back", "about:blank"] {
            assert!(may_open(ok, &h), "{ok}");
        }
        for bad in [
            "http://localhost:3000",
            "https://localhost",
            "https://app.dev.test",
            "https://example.com",
            "http://evil.com/localhost:20221",
            "http://localhost:20221@evil.com/",
            "http://evil.com\\@localhost:20221",
            "http://evil.com\\.sso.test",
            "http://evilsso.test",
            "https://sso.test",
            "file:///C:/x",
            "javascript:alert(1)",
            "data:text/html,x",
            "chrome://settings",
            "http://local\thost:20221",
        ] {
            assert!(!may_open(bad, &h), "{bad}");
        }
        assert!(may_open("https://anything.example", &hosts(&["*"])));
        assert!(!may_open("https://anything.example", &[]));
        assert!(is_host("login.example.com") && is_host("localhost:8080") && is_host("*.sso.test") && is_host("*"));
        assert!(!is_host("https://login.example.com") && !is_host("a b") && !is_host("*.") && !is_host(""));
    }

    #[test]
    fn a_browser_call_is_checked_and_others_are_not() {
        let go = |url: &str| json!({"tool_name": "mcp__claude-in-chrome__navigate", "tool_input": {"url": url}});
        let g = BrowserGuard { hosts: Some(hosts(&["localhost:1"])), ..Default::default() };
        assert_eq!(g.check(&go("http://localhost:1/")), None);
        assert_eq!(g.check(&go("https://prod.example.com")).unwrap().rule, SITES_RULE);
        let batch = json!({"tool_name": "mcp__claude-in-chrome__browser_batch", "tool_input": {"actions": [
            {"name": "navigate", "input": {"url": "http://localhost:1"}}, {"name": "navigate", "input": {"url": "https://prod.example.com"}}]}});
        assert_eq!(g.check(&batch).unwrap().rule, SITES_RULE);
        assert_eq!(g.check(&json!({"tool_name": "WebFetch", "tool_input": {"url": "https://prod.example.com"}})), None, "the web choice's");
        assert_eq!(BrowserGuard { busy: true, ..g.clone() }.check(&go("http://localhost:1/")).unwrap().rule, TURN_RULE);
        assert_eq!(g.check(&json!({"tool_name": "mcp__playwright__browser_run_code_unsafe", "tool_input": {}})).unwrap().rule, CODE_RULE);
        assert_eq!(BrowserGuard { off: true, ..g }.check(&json!({"tool_name": "playwright_browser_click", "tool_input": {}})).unwrap().rule, OFF_RULE);
        assert_eq!(BrowserGuard::default().check(&go("https://prod.example.com")), None);
    }
}

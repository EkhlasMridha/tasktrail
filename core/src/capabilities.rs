//! What each agent's CLI starts with: the browser, MCP servers, effort and skills. What
//! isn't chosen stays as the CLI is set up. Fixed for a conversation: other tools midway
//! would make the CLI read all of it again.

use serde::{Deserialize, Serialize};

use crate::model::{AgentRole, Provider};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Toggle {
    /// As All projects says; there, as the CLI is set up.
    #[default]
    Default,
    On,
    Off,
}

impl Toggle {
    pub const KEYS: [&'static str; 3] = ["default", "on", "off"];
}

/// The browser a Reviewer tests in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TestBrowser {
    /// As All projects says; there, Claude in Chrome, and Playwright when that isn't there.
    #[default]
    Default,
    /// Claude in Chrome only: the user's own browser, with their logins.
    Chrome,
    /// Playwright only, in a window the user can sign in in. Each Reviewer has its own login.
    Playwright,
}

impl TestBrowser {
    pub const KEYS: [&'static str; 3] = ["default", "chrome", "playwright"];
}

/// One agent's.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Capabilities {
    pub browser: Toggle,
    /// The Reviewer's only.
    pub test_browser: TestBrowser,
    /// MCP servers by name; `none`; `all`; empty: not chosen.
    pub mcp: Vec<String>,
    /// How hard the model thinks, by the CLI's own name for it (`low`, `high`…).
    pub effort: Option<String>,
    pub skills: Toggle,
    /// TaskTrail gives it Playwright, for when Claude in Chrome isn't there. Not a setting:
    /// see [`Capabilities::takes_playwright`].
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub playwright: bool,
}

/// The MCP server's name, for the settings and the CLIs.
pub const PLAYWRIGHT: &str = "playwright";

/// Why an effort can't be passed to a CLI.
pub fn effort_problem(effort: &str) -> Option<&'static str> {
    let e = effort.trim();
    (!e.is_empty() && !e.chars().all(|c| c.is_ascii_lowercase())).then_some("an effort is one word, like high")
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RoleCapabilities {
    pub planner: Capabilities,
    pub worker: Capabilities,
    pub reviewer: Capabilities,
}

impl RoleCapabilities {
    /// The user's own agents have none: they start as the CLI is set up.
    pub fn of(&self, role: AgentRole) -> Capabilities {
        match role {
            AgentRole::Planner => self.planner.clone(),
            AgentRole::Worker => self.worker.clone(),
            AgentRole::Reviewer => self.reviewer.clone(),
            AgentRole::Custom(_) => Capabilities::default(),
        }
    }

    pub fn problems(&self) -> Vec<String> {
        let mut out = vec![];
        for (role, c) in [("Planner", &self.planner), ("Worker", &self.worker), ("Reviewer", &self.reviewer)] {
            let word = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ' '));
            if let Some(bad) = c.mcp.iter().find(|n| !word(n.trim())) {
                out.push(format!("the {role}'s MCP servers: \"{bad}\" isn't a server's name"));
            }
            if c.mcp.len() > 1 && c.mcp.iter().any(|n| matches!(n.as_str(), "all" | "none")) {
                out.push(format!("the {role}'s MCP servers: give names, or only all or none"));
            }
            if c.effort.as_deref().and_then(effort_problem).is_some() {
                out.push(format!("the {role}'s effort is one word, like high"));
            }
        }
        out
    }
}

impl Capabilities {
    /// These, with `base`'s for what isn't chosen here.
    pub fn over(&self, base: &Capabilities) -> Capabilities {
        let toggle = |a: Toggle, b: Toggle| if a == Toggle::Default { b } else { a };
        Capabilities {
            browser: toggle(self.browser, base.browser),
            test_browser: if self.test_browser == TestBrowser::Default { base.test_browser } else { self.test_browser },
            mcp: if self.mcp.is_empty() { base.mcp.clone() } else { self.mcp.clone() },
            effort: self.effort().or(base.effort()).map(str::to_string),
            skills: toggle(self.skills, base.skills),
            playwright: false,
        }
    }

    pub fn effort(&self) -> Option<&str> {
        self.effort.as_deref().map(str::trim).filter(|e| !e.is_empty())
    }

    /// The only MCP servers it gets; `None`: all that the CLI is set up with.
    pub fn servers(&self) -> Option<Vec<&str>> {
        match self.mcp.iter().map(|s| s.trim()).collect::<Vec<_>>().as_slice() {
            [] | ["all"] => None,
            ["none"] => Some(vec![]),
            names => Some(names.to_vec()),
        }
    }

    /// Whether a Reviewer gets Playwright: it was chosen, or it has an app to test, and
    /// neither its browser nor its MCP servers are chosen without it.
    pub fn takes_playwright(&self, has_app: bool) -> bool {
        match self.test_browser {
            _ if self.browser == Toggle::Off => return false,
            TestBrowser::Playwright => return true,
            TestBrowser::Chrome => return false,
            TestBrowser::Default => {}
        }
        (has_app || self.browser == Toggle::On) && self.servers().is_none_or(|names| names.contains(&PLAYWRIGHT))
    }

    pub fn is_default(&self) -> bool {
        !self.playwright && self.browser == Toggle::Default && self.test_browser == TestBrowser::Default && self.servers().is_none() && self.effort().is_none() && self.skills != Toggle::Off
    }

    /// The choices this CLI has no way to follow.
    pub fn unsupported(&self, provider: Provider) -> Vec<&'static str> {
        let mut out = vec![];
        if self.browser == Toggle::On && provider != Provider::Claude && !self.playwright {
            out.push("has a browser only from an MCP server");
        }
        if self.effort().is_some() && provider == Provider::Opencode {
            out.push("takes no effort from TaskTrail");
        }
        if self.skills == Toggle::Off && provider == Provider::Codex {
            out.push("can't start without its skills");
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_projects_choices_go_over_the_global_ones() {
        let base = Capabilities { browser: Toggle::Off, mcp: vec!["none".into()], effort: Some("low".into()), skills: Toggle::Off, ..Default::default() };
        assert_eq!(Capabilities::default().over(&base), base);
        let own = Capabilities { browser: Toggle::On, mcp: vec!["all".into()], effort: Some(" ".into()), test_browser: TestBrowser::Chrome, ..Default::default() };
        let c = own.over(&base);
        assert_eq!((c.browser, c.servers(), c.effort(), c.skills), (Toggle::On, None, Some("low"), Toggle::Off));
        assert_eq!((c.test_browser, base.over(&own).test_browser), (TestBrowser::Chrome, TestBrowser::Chrome));
        assert_eq!(base.servers(), Some(vec![]));
        assert!(Capabilities::default().is_default() && !base.is_default());
    }

    #[test]
    fn what_a_cli_cant_do_is_said() {
        let c = Capabilities { browser: Toggle::On, effort: Some("high".into()), skills: Toggle::Off, ..Default::default() };
        assert!(c.unsupported(Provider::Claude).is_empty());
        assert_eq!(c.unsupported(Provider::Codex).len(), 2);
        assert_eq!(c.unsupported(Provider::Opencode).len(), 2);
        let bad = RoleCapabilities { worker: Capabilities { mcp: vec!["none".into(), "github".into()], effort: Some("very high".into()), ..Default::default() }, ..Default::default() };
        assert_eq!(bad.problems().len(), 2);
        assert!(RoleCapabilities::default().problems().is_empty());
    }

    #[test]
    fn playwright_comes_with_an_app_to_test() {
        let caps = |browser, mcp: &[&str]| Capabilities { browser, mcp: mcp.iter().map(|s| s.to_string()).collect(), ..Default::default() };
        assert!(caps(Toggle::Default, &[]).takes_playwright(true) && caps(Toggle::On, &["all"]).takes_playwright(false));
        assert!(!caps(Toggle::Default, &[]).takes_playwright(false), "nothing to open");
        assert!(!caps(Toggle::Off, &[]).takes_playwright(true));
        assert!(!caps(Toggle::Default, &["none"]).takes_playwright(true) && !caps(Toggle::Default, &["db"]).takes_playwright(true), "only the chosen servers");
        assert!(caps(Toggle::Default, &["db", "playwright"]).takes_playwright(true));
        let picked = |test_browser, browser| Capabilities { test_browser, ..caps(browser, &["db"]) }.takes_playwright(true);
        assert!(picked(TestBrowser::Playwright, Toggle::Default) && !picked(TestBrowser::Playwright, Toggle::Off));
        assert!(!Capabilities { test_browser: TestBrowser::Chrome, ..Default::default() }.takes_playwright(true));
    }
}

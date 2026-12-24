//! Optional VivaOS adapter, with vivasync as its helper (PLAN.md, Steps 8 and 11).
//!
//! Nothing here is used by projects without the adapter, and the core never imports it.
//! - [`vivasync`]: runs `vivaos-sync.js` (`NV-` ids, classify, per-worktree card, check);
//! - [`rules`]: the shared `config.json` (repos, status rules per destination branch);
//! - [`tracker`]: a headless Claude with only the VivaOS MCP tools fetches and creates cards.

pub mod mcp;
pub mod rules;
pub mod tracker;
pub mod vivasync;

pub use rules::{Rules, StatusRule, Workflow};
pub mod worklog;

pub use tracker::{Fetched, Hit, ItemRef, NewStory};
pub use vivasync::Vivasync;

/// The adapter's name in a card's tracker reference.
pub const ADAPTER: &str = "vivaos";

/// A VivaOS code (`ST-0050`), as vivasync accepts it.
pub fn is_code(s: &str) -> bool {
    let Some((a, b)) = s.split_once('-') else { return false };
    (2..=4).contains(&a.len()) && a.chars().all(|c| c.is_ascii_alphabetic()) && (3..=5).contains(&b.len()) && b.chars().all(|c| c.is_ascii_digit())
}

/// A no-card task id (`NV-1A2B3C`).
pub fn is_task_id(s: &str) -> bool {
    s.len() == 9 && s[..3].eq_ignore_ascii_case("NV-") && s[3..].chars().all(|c| c.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    #[test]
    fn codes_and_task_ids() {
        assert!(super::is_code("ST-0050") && super::is_code("bg-1115"));
        assert!(!super::is_code("ST-50") && !super::is_code("NV-1A2B3C") && !super::is_code("TT-1A2B3C"));
        assert!(super::is_task_id("NV-1A2B3C") && super::is_task_id("nv-00ff00"));
        assert!(!super::is_task_id("NV-1A2B3") && !super::is_task_id("TT-1A2B3C"));
    }
}

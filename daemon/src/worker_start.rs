//! How a Worker's first start on a card begins: on the Planner's conversation, or in one of
//! its own with the brief. Decided once; after a review it always resumes its own session.

use tasktrail_core::model::{AgentRole, CardMeta};
use tasktrail_core::settings::{AgentLimits, WorkerStart};
use tasktrail_core::transcript::short;

/// What is known of the Planner's conversation when the Worker first starts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PlannerTalk {
    pub(crate) same_cli: bool,
    /// The CLI still has it.
    pub(crate) saved: bool,
    /// Another agent has it open.
    pub(crate) in_use: bool,
    pub(crate) same_model: bool,
    /// The Worker is given the same browser, MCP servers, effort and skills.
    pub(crate) same_tools: bool,
    /// The plan isn't the one it wrote.
    pub(crate) edited: bool,
    /// Its context at its last call, in tokens. `None`: not known.
    pub(crate) context: Option<u64>,
}

/// Whether the Worker carries it on, and why: the first rule that applies.
pub(crate) fn choose(limits: &AgentLimits, talk: &PlannerTalk) -> (bool, String) {
    let below = u64::from(limits.continue_below);
    let fresh = |why: &str| (false, why.to_string());
    match limits.worker_start() {
        // Nothing to carry on, whatever the setting.
        _ if !talk.same_cli => fresh("the Planner ran on another CLI"),
        _ if !talk.saved => fresh("the Planner's conversation isn't there any more"),
        _ if talk.in_use => fresh("the Planner's conversation is open in another session"),
        WorkerStart::Never => fresh("the settings say never to carry it on"),
        WorkerStart::Always => (true, "the settings say always".into()),
        WorkerStart::Adaptive if !talk.same_model => fresh("another model than the Planner's can't use its cache"),
        WorkerStart::Adaptive if !talk.same_tools => fresh("other tools than the Planner's can't use its cache"),
        WorkerStart::Adaptive if talk.edited => fresh("the plan was changed by hand"),
        WorkerStart::Adaptive => match talk.context {
            Some(n) if n > below => (false, format!("the Planner's context is {}, above {}", short(n), short(below))),
            Some(n) => (true, format!("the Planner's context is {}, within {}", short(n), short(below))),
            None => (true, "the size of the Planner's context isn't known".into()),
        },
    }
}

/// The context of the Planner's conversation at its last call, from its transcript (slow:
/// not on the event loop). A run that made no call says nothing of it.
pub(crate) fn planner_context(card: &CardMeta, session_id: &str) -> Option<u64> {
    let runs = card.sessions.iter().rev().filter(|r| r.role == AgentRole::Planner && r.session_id == session_id);
    runs.filter_map(|r| tasktrail_core::usage::read_session(card, r)).map(|u| u.stats.last_context).find(|n| *n > 0)
}

/// Whether the Planner's conversation still has all it was told: its transcripts say it was
/// never compacted (slow, like `planner_context`).
pub(crate) fn planner_whole(card: &CardMeta, session_id: &str) -> bool {
    let mut runs = card.sessions.iter().filter(|r| r.session_id == session_id).peekable();
    runs.peek().is_some() && runs.all(|r| tasktrail_core::usage::read_session(card, r).is_some_and(|u| u.stats.compactions == 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_rule_that_applies_decides() {
        let limits = |start| AgentLimits { worker_start: Some(start), continue_below: 100_000, ..Default::default() };
        let good = PlannerTalk { same_cli: true, saved: true, same_model: true, same_tools: true, context: Some(80_000), ..Default::default() };
        let adaptive = |t: PlannerTalk| choose(&limits(WorkerStart::Adaptive), &t);
        assert_eq!(adaptive(good.clone()), (true, "the Planner's context is 80k, within 100k".into()));
        assert!(adaptive(PlannerTalk { context: Some(100_000), ..good.clone() }).0, "up to the limit");
        assert_eq!(adaptive(PlannerTalk { context: Some(157_000), ..good.clone() }), (false, "the Planner's context is 157k, above 100k".into()));
        assert_eq!(adaptive(PlannerTalk { context: None, ..good.clone() }), (true, "the size of the Planner's context isn't known".into()));
        let why = |t: PlannerTalk| {
            let (continues, why) = adaptive(t);
            assert!(!continues, "{why}");
            why
        };
        assert!(why(PlannerTalk { edited: true, ..good.clone() }).contains("changed by hand"));
        assert!(why(PlannerTalk { same_tools: false, edited: true, ..good.clone() }).contains("other tools"));
        assert!(why(PlannerTalk { same_model: false, edited: true, ..good.clone() }).contains("another model"));
        // Without a conversation to carry on, no setting matters.
        for start in [WorkerStart::Always, WorkerStart::Adaptive, WorkerStart::Never] {
            let say = |t: PlannerTalk| choose(&limits(start), &t);
            assert!(say(PlannerTalk { same_cli: false, saved: false, ..good.clone() }).1.contains("another CLI"));
            assert!(say(PlannerTalk { saved: false, ..good.clone() }).1.contains("isn't there"));
            assert!(!say(PlannerTalk { in_use: true, ..good.clone() }).0);
        }
        // Always and never don't look at the rest.
        let bad = PlannerTalk { same_model: false, edited: true, context: Some(900_000), ..good.clone() };
        assert!(choose(&limits(WorkerStart::Always), &bad).0);
        assert!(!choose(&limits(WorkerStart::Never), &good).0);
    }

    #[test]
    fn the_context_is_the_last_calls_after_a_compaction_too() {
        let dir = std::env::temp_dir().join(format!("tt-talk-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("p.jsonl");
        let call = |sec: u32, id: &str, read: u64| serde_json::json!({"type": "assistant", "timestamp": format!("1970-01-01T00:00:{sec:02}Z"), "message": {"id": id, "role": "assistant", "model": "opus", "content": [], "usage": {"input_tokens": 10, "output_tokens": 5, "cache_read_input_tokens": read, "cache_creation_input_tokens": 0}}}).to_string();
        let compact = serde_json::json!({"type": "system", "subtype": "compact_boundary", "timestamp": "1970-01-01T00:00:12Z"}).to_string();
        std::fs::write(&path, [call(11, "a", 180_000), compact, call(13, "b", 40_000)].join("\n")).unwrap();
        let run = |n: u32, from: u64, to: u64| serde_json::json!({"n": n, "role": "planner", "session_id": "p", "started_at": from, "ended_at": to, "outcome": {"s": "done"}, "transcript": path.display().to_string()});
        // The second run was opened and closed: no call.
        let card = CardMeta { sessions: serde_json::from_value(serde_json::json!([run(1, 10, 20), run(2, 30, 31)])).unwrap(), ..Default::default() };
        assert_eq!(planner_context(&card, "p"), Some(40_010));
        assert_eq!(planner_context(&card, "other"), None);
        assert!(!planner_whole(&card, "p") && !planner_whole(&card, "other"), "compacted, and not known");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

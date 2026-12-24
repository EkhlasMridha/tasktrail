//! `tasktrail agent ask`: one of a card's agents asks another about its work, where the
//! user's settings let it. The other agent isn't started: a copy of its conversation
//! answers, with no tools and nothing saved, so the card, the slots and the conversation
//! itself stay as they are. The question and the answer are kept on the card's channel.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde_json::Value;
use tasktrail_core::channel::{self, Topic};
use tasktrail_core::model::{now, AgentRole, CardMeta, Provider};
use tasktrail_core::settings::Models;
use tasktrail_proto::{DaemonMsg, SessionId};
use tracing::{info, warn};

use crate::projects::timeline;
use crate::state::{ClientId, Daemon, Event};

/// The longest an answer may take.
const ANSWER_LIMIT: Duration = Duration::from_secs(8 * 60);
/// The end of an agent's session notes that is given, when its conversation can't be copied.
const NOTES_MAX: usize = 60_000;
/// The most of a question, in characters.
const QUESTION_MAX: usize = 4_000;

/// An answer that came back from its run.
#[derive(Debug)]
pub(crate) struct Answered {
    pub(crate) client: ClientId,
    pub(crate) project: String,
    pub(crate) card: String,
    pub(crate) asker: AgentRole,
    pub(crate) target: AgentRole,
    pub(crate) reply: std::result::Result<Reply, String>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Reply {
    text: String,
    /// Tokens read (the cache's too) and written.
    tokens: (u64, u64),
}

/// What the answering run goes on from.
enum From {
    /// A copy of this Claude conversation.
    Conversation(String),
    /// What TaskTrail kept of the agent's sessions (another CLI's, or a conversation that
    /// is gone).
    Notes(String),
}

fn question_prompt(asker: AgentRole, target: AgentRole, code: &str, question: &str, notes: Option<&str>) -> String {
    let (who, me) = (asker.name(), target.name());
    let know = match notes {
        Some(notes) => format!("What the {me} was asked, said and changed:\n\n{notes}\n\n---\n\nYou answer for the {me} of the task {code}, from the notes above."),
        None => format!("From TaskTrail: you are asked as the {me} of the task {code}. Answer from what you know in this conversation."),
    };
    format!(
        "{know} The task's {who} has a question. You have no tools now and don't go on with any work: only answer, briefly and concretely, \
         with files and lines where they help. If you don't know, say so.\n\nThe {who} asks:\n\n{question}"
    )
}

/// The answer in what `claude -p --output-format json` printed.
fn read_reply(out: &str) -> Result<Reply> {
    let v: Value = out.lines().find_map(|l| serde_json::from_str::<Value>(l.trim()).ok().filter(Value::is_object)).context("no answer came back")?;
    let text = v["result"].as_str().unwrap_or("").trim().to_string();
    if v["is_error"].as_bool() == Some(true) || text.is_empty() {
        bail!("{}", if text.is_empty() { "the answer was empty" } else { &text });
    }
    let n = |k: &str| v["usage"][k].as_u64().unwrap_or(0);
    Ok(Reply { text, tokens: (n("input_tokens") + n("cache_creation_input_tokens") + n("cache_read_input_tokens"), n("output_tokens")) })
}

fn run(from: &From, model: &str, dir: &Path, prompt: &str) -> Result<Reply> {
    // The prompt goes in as its input: no command line is too short for it, and nothing in
    // it is read as an option.
    let file = tasktrail_core::paths::daemon_dir().join(format!("ask-{}.md", uuid::Uuid::new_v4().simple()));
    std::fs::write(&file, prompt).with_context(|| format!("writing {}", file.display()))?;
    let result = (|| {
        let mut c = crate::resolve::claude_process();
        c.args(["-p", "--output-format", "json", "--no-session-persistence", "--tools", "", "--strict-mcp-config", "--setting-sources", "user"]);
        if let From::Conversation(id) = from {
            c.args(["--resume", id, "--fork-session"]);
        }
        if !model.is_empty() {
            c.args(["--model", model]);
        }
        c.current_dir(dir).env_remove("CLAUDECODE").stdin(Stdio::from(std::fs::File::open(&file)?));
        let (code, out) = tasktrail_core::proc::run_code(c, ANSWER_LIMIT)?;
        read_reply(&out).with_context(|| format!("claude ended with {code:?}"))
    })();
    let _ = std::fs::remove_file(&file);
    result
}

fn claude_model(models: &Models, role: AgentRole) -> &str {
    match role {
        AgentRole::Planner => &models.planner,
        AgentRole::Reviewer => &models.reviewer,
        _ => &models.worker,
    }
}

/// The agent's last conversation on the card: its CLI, model and id.
fn last_conversation(card: &CardMeta, role: AgentRole) -> Option<(Provider, String, String)> {
    card.sessions.iter().rev().find(|s| s.role == role && !s.session_id.is_empty()).map(|s| (s.provider, s.model.clone(), s.session_id.clone()))
}

/// Whom of the project's `agents` one may ask now: the ones the settings allow that worked
/// on the card, in a conversation other than its own (`own`).
pub(crate) fn may_ask(settings: &tasktrail_core::settings::AskSettings, agents: &[AgentRole], card: &CardMeta, role: AgentRole, own: Option<&str>) -> Vec<AgentRole> {
    settings.targets(role, agents).into_iter().filter(|t| last_conversation(card, *t).is_some_and(|(_, _, id)| Some(id.as_str()) != own)).collect()
}

impl Daemon {
    /// The agents that work in a project: TaskTrail's three, then the user's.
    pub(crate) fn agents_of(&self, project: &str) -> Vec<AgentRole> {
        AgentRole::BUILT_IN.into_iter().chain(self.custom_agents(project).iter().map(|a| a.role())).collect()
    }

    /// Fits the links to the agents the rules files have now (`AskSettings::settle`). A file
    /// that doesn't read leaves them as they are: its agents aren't known. Returns whether
    /// the settings changed.
    pub(crate) fn settle_links(&self) -> bool {
        use tasktrail_core::rules;
        let data = self.store.data_dir();
        let mut files = vec![rules::global_path(data)];
        files.extend(std::fs::read_dir(data.join("projects")).into_iter().flatten().flatten().map(|d| d.path().join("rules.toml")));
        let mut own = vec![];
        for file in files {
            match rules::read(&file) {
                Ok(r) => own.extend(r.iter().flat_map(|r| &r.agents).filter(|a| !a.off && !a.name.trim().is_empty()).map(|a| a.role())),
                Err(e) => {
                    warn!("the links between agents stay as they are: {e:#}");
                    return false;
                }
            }
        }
        let mut settings = self.store.global_settings();
        if !settings.ask.settle(&own) {
            return false;
        }
        self.store.save_global_settings(&settings).map_err(|e| warn!("the links between agents weren't saved: {e:#}")).is_ok()
    }

    /// An agent's question. Refused at once, or answered when the answer is there.
    pub(crate) fn on_ask(&mut self, client: ClientId, session: &SessionId, to: &str, question: &str) {
        if let Err(e) = self.ask(client, session, to, question) {
            self.send(client, &DaemonMsg::AgentAnswer { ok: false, text: format!("{e:#}") });
        }
    }

    fn ask(&mut self, client: ClientId, session: &SessionId, to: &str, question: &str) -> Result<()> {
        let link = self.agent_links.get(session).cloned().context("this session isn't one of a card's agents")?;
        let card = self.projects.get(&link.project).and_then(|p| p.state.cards.get(&link.card)).cloned().with_context(|| format!("the card {} is gone", link.card))?;
        let who = link.role.name();
        let agents = self.agents_of(&link.project);
        let target = agents.iter().copied().find(|r| r.key().eq_ignore_ascii_case(to.trim())).with_context(|| {
            format!("There is no agent \"{to}\" to ask: {}.", agents.iter().map(|r| r.key()).collect::<Vec<_>>().join(", "))
        })?;
        let question = question.trim();
        if question.is_empty() {
            bail!("Say what you want to know: `tasktrail agent ask {} \"<question>\"`.", tasktrail_core::team::ask_name(target));
        }
        if question.chars().count() > QUESTION_MAX {
            bail!("The question is too long: at most {QUESTION_MAX} characters.");
        }
        let global = self.store.global_settings();
        if target == link.role || !global.ask.allows(link.role, target) {
            let allowed = global.ask.targets(link.role, &agents);
            let allowed = if allowed.is_empty() { "nobody".to_string() } else { allowed.iter().map(|r| r.key()).collect::<Vec<_>>().join(", ") };
            bail!("Not asked: the user's settings don't let the {who} ask the {}. It may ask: {allowed}. Go on without it.", target.name());
        }
        let (provider, model, id) = last_conversation(&card, target).with_context(|| format!("The {} hasn't worked on this card yet, so it knows nothing of it.", target.name()))?;
        if last_conversation(&card, link.role).is_some_and(|(_, _, own)| own == id) {
            bail!("The {}'s conversation is the one you carry on: you know what it knows.", target.name());
        }
        // Each run of an agent is one round of its work.
        let dir = self.store.card_dir(&link.project, &link.card);
        let since = card.sessions.iter().find(|s| s.n == link.run).map_or(0, |s| s.started_at) * 1000;
        let asked = channel::read(&dir).iter().filter(|m| m.topic == Topic::Question && m.from == who && m.at >= since).count();
        let most = global.ask.per_run as usize;
        if most > 0 && asked >= most {
            bail!("Not asked: you have asked {asked} question(s) in this session, the most the user allows. Go on with what you know, or ask the user with `tasktrail agent stay`.");
        }
        let from = if provider == Provider::Claude && crate::providers::can_resume(provider, &id) {
            From::Conversation(id)
        } else {
            let notes = tasktrail_core::context::print(&self.store, &link.project, &link.card, Some(target), None)?;
            let skip = notes.chars().count().saturating_sub(NOTES_MAX);
            From::Notes(notes.chars().skip(skip).collect())
        };
        let model = if provider == Provider::Claude && !model.is_empty() { model } else { claude_model(&global.models, target).to_string() };
        channel::post(&dir, who, Topic::Question, &format!("To the {}: {question}", target.name()))?;
        timeline(&self.store, &link.project, &link.card, now(), "agent", &format!("the {who} asks the {}: {}", target.name(), tasktrail_core::findings::short(question)));
        info!(card = link.card, from = who, to = target.name(), model, "an agent asks another");
        let notes = match &from {
            From::Notes(n) => Some(n.as_str()),
            From::Conversation(_) => None,
        };
        let prompt = question_prompt(link.role, target, card.code(), question, notes);
        let events = self.events.clone();
        tokio::task::spawn_blocking(move || {
            let reply = run(&from, &model, &dir, &prompt).map_err(|e| format!("{e:#}"));
            let done = Answered { client, project: link.project, card: link.card, asker: link.role, target, reply };
            let _ = events.blocking_send(Event::Answered(Box::new(done)));
        });
        Ok(())
    }

    pub(crate) fn on_answered(&mut self, a: Answered) {
        let (who, by) = (a.asker.name(), a.target.name());
        let note = |text: &str| timeline(&self.store, &a.project, &a.card, now(), "agent", text);
        let (ok, text) = match a.reply {
            Ok(reply) => {
                // The card may have been deleted meanwhile: its folder isn't made again.
                let dir = self.store.card_dir(&a.project, &a.card);
                if dir.exists() {
                    if let Err(e) = channel::post(&dir, by, Topic::Answer, &format!("To the {who}: {}", reply.text)) {
                        warn!(card = a.card, "the answer wasn't kept: {e:#}");
                    }
                    note(&format!("the {by} answered the {who} ({}k tokens in, {} out)", reply.tokens.0.div_ceil(1000), reply.tokens.1));
                }
                (true, format!("The {by} answers:\n\n{}", reply.text))
            }
            Err(why) => {
                warn!(card = a.card, why, "a question got no answer");
                note(&format!("the {who}'s question to the {by} got no answer: {}", tasktrail_core::findings::short(&why)));
                (false, format!("The {by} couldn't answer ({why}). Go on with what you know."))
            }
        };
        self.send(a.client, &DaemonMsg::AgentAnswer { ok, text });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_answer_is_read_from_claudes_json() {
        let r = read_reply("a warning\n{\"result\":\" F2 is the total \",\"usage\":{\"input_tokens\":2,\"cache_creation_input_tokens\":48,\"cache_read_input_tokens\":4504,\"output_tokens\":6}}\n").unwrap();
        assert_eq!(r, Reply { text: "F2 is the total".into(), tokens: (4554, 6) });
        assert!(read_reply("No conversation found").is_err());
        assert!(read_reply("{\"is_error\":true,\"result\":\"usage limit\"}").unwrap_err().to_string().contains("usage limit"));
    }

    #[test]
    fn the_prompt_says_who_asks_whom_and_carries_notes_only_without_a_conversation() {
        let p = question_prompt(AgentRole::Worker, AgentRole::Reviewer, "TK-1", "What is F2?", None);
        assert!(p.contains("you are asked as the Reviewer of the task TK-1") && p.ends_with("The Worker asks:\n\nWhat is F2?"), "{p}");
        let p = question_prompt(AgentRole::Worker, AgentRole::Reviewer, "TK-1", "What is F2?", Some("saw a wrong total"));
        assert!(p.contains("saw a wrong total") && p.contains("from the notes above"), "{p}");
    }
}

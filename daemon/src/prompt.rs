//! The user's part of an agent's prompt: the card's prompt with its `{{card.…}}` filled in
//! (PLAN.md, section 58). TaskTrail's own part (the brief, the job, the rules) comes after.

use std::path::Path;

use anyhow::{Context, Result};
use tasktrail_core::model::CardMeta;
use tasktrail_core::prompt::{self, BRANCH, CODE, PLAN, STORY, TEMPLATE, TITLE};
use tasktrail_core::settings::GlobalSettings;
use tasktrail_proto::{AgentRole, DaemonMsg};

use crate::agents::{brief_part, compose, story_part, STORY_INLINE};
use crate::state::{ClientId, Daemon};

/// What the variables stand for.
pub(crate) struct Values<'a> {
    pub meta: &'a CardMeta,
    pub role: &'a AgentRole,
    pub story: &'a str,
    pub plan: Option<&'a str>,
    pub dir: &'a Path,
    pub exe: &'a str,
}

/// Which of the brief's parts the user's text has already.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Above {
    pub story: bool,
    pub plan: bool,
}

#[derive(Debug, Default)]
pub(crate) struct UserPart {
    /// The text in its parts, filled in.
    pub parts: Vec<String>,
    pub above: Above,
    /// The user's words, not filled in: with the template, what tells that the prompt changed.
    pub words: String,
    /// The template's own text, when the prompt uses it.
    pub template: String,
}

impl UserPart {
    pub fn of(text: &str, template: Option<&str>, v: &Values) -> UserPart {
        let template = template.filter(|_| prompt::uses(text, TEMPLATE)).unwrap_or("").to_string();
        let mut fill = Filling { v, template: &template, above: Above::default(), story: None };
        let mut parts = fill.run(text, false);
        let (mut above, story) = (fill.above, fill.story);
        // A story that ends the text is left to the brief, which has it after the plan: the
        // agent works from the plan, and the story is what the plan was made from.
        if *v.role != AgentRole::Planner && !above.plan && story.is_some() && parts.last() == story.as_ref() {
            parts.pop();
            above.story = false;
        }
        UserPart { parts, above, words: prompt::own_words(text).to_string(), template }
    }
}

struct Filling<'a> {
    v: &'a Values<'a>,
    template: &'a str,
    above: Above,
    /// The story as a part of its own, when it is given only so.
    story: Option<String>,
}

impl Filling<'_> {
    fn run(&mut self, text: &str, in_template: bool) -> Vec<String> {
        prompt::fill(text, &mut |name, alone| self.value(name, alone, in_template))
    }

    fn value(&mut self, name: &str, alone: bool, in_template: bool) -> Vec<String> {
        let v = self.v;
        let one = match name {
            TEMPLATE if in_template => return vec![],
            TEMPLATE => return self.run(&self.template.to_string(), true),
            STORY => self.story(alone),
            PLAN => self.plan(alone),
            TITLE => v.meta.title.trim().to_string(),
            CODE => v.meta.code().to_string(),
            BRANCH => v.meta.workspace.as_ref().map(|w| w.branch.clone()).unwrap_or_default(),
            _ => String::new(),
        };
        vec![one]
    }

    fn story(&mut self, alone: bool) -> String {
        let (v, story) = (self.v, self.v.story.trim());
        if self.above.story {
            self.story = None;
            return "(the story is above)".into();
        }
        // The Planner is told how to plan from a title alone.
        if story.is_empty() && !(alone && *v.role == AgentRole::Planner) {
            return String::new();
        }
        self.above.story = true;
        if alone {
            let part = story_part(story, &v.meta.title, v.dir);
            self.story = Some(part.clone());
            part
        } else if story.chars().count() > STORY_INLINE {
            format!("(the story is long: read it in {})", crate::review::slashes(&v.dir.join("story.md")))
        } else {
            story.to_string()
        }
    }

    fn plan(&mut self, alone: bool) -> String {
        let Some(plan) = self.v.plan.map(str::trim).filter(|p| !p.is_empty()) else { return String::new() };
        if self.above.plan {
            return "(the plan is above)".into();
        }
        self.above.plan = true;
        let show = tasktrail_core::channel::show(self.v.exe, "plan");
        let long = plan.chars().count() > STORY_INLINE;
        match (alone, long) {
            (true, true) => format!("## The plan\n\nThe plan is long: read it with `{show}`."),
            (true, false) => format!("## The plan\n\n{plan}"),
            (false, true) => format!("(the plan is long: read it with `{show}`)"),
            (false, false) => plan.to_string(),
        }
    }
}

/// The template a card's prompt stands on: the one named, else the default for its kind.
pub(crate) fn template_text<'a>(global: &'a GlobalSettings, meta: &CardMeta, name: Option<&str>) -> Option<&'a str> {
    let t = name.and_then(|n| global.template(n)).or_else(|| global.default_template(meta.kind()).and_then(|n| global.template(n)));
    t.map(|t| t.text.as_str())
}

impl Daemon {
    /// What the agent would be given for this prompt, up to TaskTrail's own part.
    pub(crate) fn preview_prompt(&mut self, client: ClientId, project: &str, card: &str, role: AgentRole, text: &str, template: Option<&str>) -> Result<()> {
        let store = self.store.clone();
        let meta = self.projects.get(project).and_then(|p| p.state.cards.get(card)).with_context(|| format!("no card {card}"))?;
        let (story, plan, dir) = (store.read_story(project, card), store.read_plan(project, card), store.card_dir(project, card));
        let exe = crate::review::slashes(&tasktrail_core::paths::sibling_exe("tasktrail"));
        let global = store.global_settings();
        let values = Values { meta, role: &role, story: &story, plan: plan.as_deref(), dir: &dir, exe: &exe };
        let user = UserPart::of(text, template_text(&global, meta, template), &values);
        let rest = match (role == AgentRole::Planner, user.above.story) {
            (true, true) => None,
            (true, false) => Some(story_part(&story, &meta.title, &dir)),
            (false, _) => Some(brief_part(&meta.title, plan.as_deref(), &story, &dir, &exe, user.above)),
        };
        let text = match rest {
            Some(rest) => compose(&user.parts, rest),
            None => user.parts.join("\n\n---\n\n"),
        };
        self.send(client, &DaemonMsg::PromptPreview { card: card.to_string(), text });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(role: AgentRole, text: &str, plan: Option<&str>, story: &str) -> UserPart {
        let meta = CardMeta { id: "TT-1".into(), title: "Login".into(), ..Default::default() };
        UserPart::of(text, Some("Plan {{card.title}} in steps."), &Values { meta: &meta, role: &role, story, plan, dir: Path::new("/c"), exe: "tt" })
    }

    #[test]
    fn the_template_and_story_go_where_the_user_put_them() {
        let p = part(AgentRole::Planner, "First.\n\n{{card.story}}\n\nThen.\n{{card.template}}", None, "As a user {{card.title}}.");
        assert_eq!(p.parts, ["First.", "## Story\n\nAs a user {{card.title}}.", "Then.", "Plan Login in steps."]);
        assert_eq!(p.above, Above { story: true, plan: false });
        assert_eq!(part(AgentRole::Planner, "Only this.", None, "S").above, Above::default(), "TaskTrail adds the story");
    }

    #[test]
    fn a_story_at_the_end_is_left_to_the_brief() {
        let p = part(AgentRole::Worker, prompt::DEFAULT, Some("Do A."), "S");
        assert_eq!((p.parts, p.above), (vec!["Plan Login in steps.".to_string()], Above::default()));
        let p = part(AgentRole::Worker, "{{card.story}}\n\nMobile first.", Some("Do A."), "S");
        assert_eq!((p.parts, p.above.story), (vec!["## Story\n\nS".to_string(), "Mobile first.".into()], true));
        let p = part(AgentRole::Worker, "{{card.plan}}\n{{card.story}}", Some("Do A."), "S");
        assert_eq!((p.parts.len(), p.above), (2, Above { story: true, plan: true }));
    }

    #[test]
    fn a_story_twice_is_given_once() {
        let p = part(AgentRole::Worker, "{{card.story}}\nx\n{{card.story}}", None, "S");
        assert_eq!(p.parts, ["## Story\n\nS", "x", "(the story is above)"]);
        assert!(p.above.story);
    }

    #[test]
    fn a_title_alone_still_tells_the_planner_what_to_do() {
        assert!(part(AgentRole::Planner, prompt::DEFAULT, None, "").parts[1].contains("only a title"));
        assert_eq!(part(AgentRole::Worker, prompt::DEFAULT, None, "").parts.len(), 1);
    }
}

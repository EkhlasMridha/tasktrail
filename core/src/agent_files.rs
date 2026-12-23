//! The user's own instructions for each agent: one Markdown file per agent in the data
//! folder's `agents\` folder (`planner.md`, `worker.md`, `reviewer.md`, and
//! `<name>.md` for each of the user's agents). A file that is there and not empty is that
//! agent's identity and job: it opens the prompt and replaces what TaskTrail would tell the
//! agent it is and does, while TaskTrail still adds what it needs to work (where the plan
//! goes, `tasktrail agent done`, ...) under its own heading.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::model::AgentRole;

/// The folder, inside the data folder.
pub fn dir(data: &Path) -> PathBuf {
    data.join("agents")
}

/// The file of an agent: its key, as the rules name it ("planner", "security-check").
pub fn file_name(role: AgentRole) -> String {
    let key: String = role
        .key()
        .trim()
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
        .collect();
    format!("{}.md", if key.is_empty() { "agent" } else { key.as_str() })
}

pub fn path(data: &Path, role: AgentRole) -> PathBuf {
    dir(data).join(file_name(role))
}

/// The agent's own instructions: the file and its text, when it has something in it.
pub fn read(data: &Path, role: AgentRole) -> Option<(PathBuf, String)> {
    let path = path(data, role);
    let text = std::fs::read_to_string(&path).ok()?;
    let text = text.trim_start_matches('\u{feff}').trim();
    (!text.is_empty()).then(|| (path, text.to_string()))
}

/// Puts the card's values into the placeholders the file may use (`{plan}`, `{code}`, …);
/// the rules' own placeholders (`{worktree}`, `{card}`, …) are filled by the caller.
pub fn fill(text: &str, values: &[(&str, String)]) -> String {
    let mut out = text.to_string();
    for (key, value) in values {
        out = out.replace(&format!("{{{key}}}"), value);
    }
    out
}

/// What the README says each placeholder is.
pub const PLACEHOLDERS: &[(&str, &str)] = &[
    ("{code}", "the task's code (TK-0084, or TaskTrail's id)"),
    ("{title}", "the task's title"),
    ("{card}", "the card's folder (story.md, ...)"),
    ("{story}", "the story file"),
    ("{plan}", "the plan on the card's channel: how the Planner sends it, how the others see it"),
    ("{brief}", "the Worker's brief, at the top of its task: the plan with the story below it"),
    ("{review}", "the review on the card's channel: how the Reviewer sends it, how the others see it"),
    ("{worktree}", "the folder the agent works in (the task's worktree; the checkout for a Planner before the branch exists)"),
    ("{branch}", "the task's branch (empty before it exists)"),
    ("{repo}", "the project's checkout"),
    ("{temp}", "the temp folder"),
    ("{home}", "your home folder"),
];

/// The placeholders as the README explained them before the card's channel.
const PLACEHOLDERS_BEFORE: &[(&str, &str)] = &[
    ("{code}", "the task's code (TK-0084, or TaskTrail's id)"),
    ("{title}", "the task's title"),
    ("{card}", "the card's folder (story.md, plan.md, review.md, ...)"),
    ("{story}", "the story file"),
    ("{plan}", "the plan file (the Planner writes it)"),
    ("{brief}", "the Worker's brief: the plan with the story below it"),
    ("{review}", "the Reviewer's review file"),
    ("{worktree}", "the folder the agent works in (the task's worktree; the checkout for a Planner before the branch exists)"),
    ("{branch}", "the task's branch (empty before it exists)"),
    ("{repo}", "the project's checkout"),
    ("{temp}", "the temp folder"),
    ("{home}", "your home folder"),
];

/// Makes the folder with a README when it is missing; the agents' files are the user's
/// to write, so none is made here. The folder.
pub fn ensure(data: &Path) -> Result<PathBuf> {
    let dir = dir(data);
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let readme = dir.join("README.md");
    // A text TaskTrail wrote earlier is replaced; a README the user changed is left alone.
    let old = std::fs::read_to_string(&readme).ok();
    let ours = [readme_text_before(), readme_text(PLACEHOLDERS_BEFORE)];
    if old.is_none_or(|o| ours.contains(&o)) {
        crate::store::write_atomic(&readme, readme_text(PLACEHOLDERS).as_bytes())?;
    }
    Ok(dir)
}

fn readme_text(placeholders: &[(&str, &str)]) -> String {
    let places: String = placeholders.iter().map(|(k, v)| format!("- `{k}`: {v}\n")).collect();
    format!(
        "# Your agents' instructions\n\n\
         Write who an agent is and how it works in its own file here, and TaskTrail gives it to that agent\n\
         as its identity and job, at the top of its prompt, every time it starts:\n\n\
         - `planner.md`: the Planner (also when it plans again after the work has begun)\n\
         - `worker.md`: the Worker\n\
         - `reviewer.md`: the Reviewer\n\
         - `<name>.md`: one of your own agents, by the name in its rules (lower case, spaces as `-`)\n\n\
         A file replaces what TaskTrail would tell that agent it is and does (\"You are the Worker ...\"), and\n\
         the agent's job from Settings -> Agent rules. Under \"This task (from TaskTrail)\", TaskTrail still tells\n\
         it what it needs to work with TaskTrail: which task it is and its place on the board (\"this card's\n\
         Worker\"), where the story, plan and brief are, where its result goes (the plan, the review), the\n\
         branch, committing, how to finish (`tasktrail agent done`) and how to record its progress. The\n\
         rules' permissions still apply.\n\
         No file, or an empty one: TaskTrail's own instructions. A change counts from the agent's next start.\n\n\
         ## Placeholders\n\n{places}\n\
         ## Example: worker.md\n\n\
         ```markdown\n\
         1. Read the brief in {{brief}} and the files it names.\n\
         2. Write a failing test first, then make it pass.\n\
         3. Run `npm run lint` and `npx tsc --noEmit` before you finish.\n\
         4. Say what you changed and what is left.\n\
         ```\n"
    )
}

/// The README as written before PLAN-30, 30.18, to replace it when unchanged.
fn readme_text_before() -> String {
    let places: String = PLACEHOLDERS_BEFORE.iter().map(|(k, v)| format!("- `{k}`: {v}\n")).collect();
    format!(
        "# Your agents' instructions\n\n\
         Write the steps for an agent in its own file here, and TaskTrail gives them to that agent as its job\n\
         every time it starts:\n\n\
         - `planner.md`: the Planner (also when it plans again after the work has begun)\n\
         - `worker.md`: the Worker\n\
         - `reviewer.md`: the Reviewer\n\
         - `<name>.md`: one of your own agents, by the name in its rules (lower case, spaces as `-`)\n\n\
         A file replaces what TaskTrail would tell that agent to do, and the agent's job from Settings ->\n\
         Agent rules. TaskTrail still tells it what it needs to work with TaskTrail: which task it is, where\n\
         the story, plan and brief are, where its result goes (the plan, the review), how to finish\n\
         (`tasktrail agent done`), committing, and how to record its progress. The rules' permissions still apply.\n\
         No file, or an empty one: TaskTrail's own instructions. A change counts from the agent's next start.\n\n\
         ## Placeholders\n\n{places}\n\
         ## Example: worker.md\n\n\
         ```markdown\n\
         1. Read the brief in {{brief}} and the files it names.\n\
         2. Write a failing test first, then make it pass.\n\
         3. Run `npm run lint` and `npx tsc --noEmit` before you finish.\n\
         4. Say what you changed and what is left.\n\
         ```\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_agent_has_its_file_and_an_empty_one_is_none() {
        assert_eq!(file_name(AgentRole::Planner), "planner.md");
        assert_eq!(file_name(AgentRole::Reviewer), "reviewer.md");
        assert_eq!(file_name(AgentRole::custom("Security check")), "security-check.md");
        let data = std::env::temp_dir().join(format!("tt-agent-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        let dir = ensure(&data).unwrap();
        assert!(dir.join("README.md").exists());
        assert!(std::fs::read_to_string(dir.join("README.md")).unwrap().contains("identity"));
        // The old text is replaced; the user's own README stays.
        std::fs::write(dir.join("README.md"), readme_text_before()).unwrap();
        ensure(&data).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("README.md")).unwrap(), readme_text(PLACEHOLDERS));
        // The one from before the card's channel is TaskTrail's own too.
        std::fs::write(dir.join("README.md"), readme_text(PLACEHOLDERS_BEFORE)).unwrap();
        ensure(&data).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("README.md")).unwrap(), readme_text(PLACEHOLDERS));
        std::fs::write(dir.join("README.md"), "mine").unwrap();
        ensure(&data).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("README.md")).unwrap(), "mine");
        assert!(read(&data, AgentRole::Worker).is_none(), "no file: TaskTrail's own job");
        std::fs::write(dir.join("worker.md"), "\u{feff}  \n").unwrap();
        assert!(read(&data, AgentRole::Worker).is_none(), "an empty file counts as none");
        std::fs::write(dir.join("worker.md"), "1. Read {brief}.\n2. Test on {branch}.\n").unwrap();
        let (path, text) = read(&data, AgentRole::Worker).unwrap();
        assert!(path.ends_with("worker.md"));
        assert_eq!(fill(&text, &[("brief", "C:/b.md".into()), ("branch", "feature/x".into())]), "1. Read C:/b.md.\n2. Test on feature/x.");
        let _ = std::fs::remove_dir_all(&data);
    }
}

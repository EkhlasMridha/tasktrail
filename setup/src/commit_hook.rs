//! TaskTrail's own commit tagging (PLAN.md, Step 11, "Without vivasync"): a
//! `prepare-commit-msg` hook that puts the task id in front of commit messages.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use tasktrail_core::model::CardMeta;
use tasktrail_core::proc::git;

/// Marks the hook as TaskTrail's, so it is only ever replaced by TaskTrail.
const MARKER: &str = "# tasktrail prepare-commit-msg";

/// Installs the hook in the repo (shared by all its worktrees). Returns a note when it
/// was left alone: another tool's hook is there, or hooks live inside the project files.
pub fn install(primary: &Path, tasktrail_exe: &Path) -> Result<Option<String>> {
    let common = PathBuf::from(git(primary, &["rev-parse", "--path-format=absolute", "--git-common-dir"])?.trim());
    let hooks = PathBuf::from(git(primary, &["rev-parse", "--path-format=absolute", "--git-path", "hooks"])?.trim());
    if !hooks.starts_with(&common) {
        return Ok(Some(format!(
            "commits are not tagged: hooks live in {} (core.hooksPath), which TaskTrail doesn't change; \
             add `\"{}\" hook prepare-commit-msg \"$@\"` to its prepare-commit-msg",
            hooks.display(),
            tasktrail_exe.display()
        )));
    }
    let path = hooks.join("prepare-commit-msg");
    let script = format!(
        "#!/bin/sh\n{MARKER}\n\"{}\" hook prepare-commit-msg \"$@\" || true\n",
        tasktrail_exe.display().to_string().replace('\\', "/")
    );
    match std::fs::read_to_string(&path) {
        Ok(old) if old.contains(MARKER) => {
            if old != script {
                std::fs::write(&path, &script)?;
            }
        }
        Ok(_) => {
            return Ok(Some(format!(
                "commits are not tagged: {} already has a prepare-commit-msg hook (vivasync's?); TaskTrail left it",
                hooks.display()
            )))
        }
        Err(_) => {
            std::fs::create_dir_all(&hooks)?;
            std::fs::write(&path, &script).with_context(|| format!("writing {}", path.display()))?;
        }
    }
    Ok(None)
}

/// The task a commit belongs to: an id in the branch name, else the card whose worktree
/// this is.
pub fn task_for<'a>(cards: impl Iterator<Item = &'a CardMeta> + Clone, branch: Option<&str>, worktree: &str) -> Option<String> {
    if let Some(b) = branch {
        let upper = b.to_uppercase();
        let by_name = cards.clone().find(|c| c.tags().iter().any(|id| upper.contains(&id.to_uppercase())));
        if let Some(c) = by_name {
            return Some(c.code().to_string());
        }
    }
    let want = norm(worktree);
    cards.into_iter().find(|c| c.workspace.as_ref().is_some_and(|w| norm(&w.worktree) == want)).map(|c| c.code().to_string())
}

fn norm(p: &str) -> String {
    p.replace('\\', "/").trim_end_matches('/').to_lowercase()
}

/// The message with the tag in front, or `None` to leave it: merges and squashes keep
/// git's text, amends keep theirs, and a message already tagged stays as it is.
pub fn tag_message(message: &str, source: Option<&str>, tag: &str) -> Option<String> {
    if matches!(source, Some("merge" | "squash" | "commit")) {
        return None;
    }
    // Git's comment lines are `# ...`; `#XX-1: ...` is a tag.
    let first = message.lines().find(|l| !(l.starts_with("# ") || *l == "#")).unwrap_or("").trim_start();
    if first.starts_with(tag.trim_end()) || looks_tagged(first) {
        return None;
    }
    // Keep any leading blank line git leaves for the editor.
    let body = message.trim_start_matches(['\n', '\r']);
    Some(format!("{tag}{body}"))
}

/// `#XX-123: ` or `#TT-1A2B3C: ` at the start.
pub(crate) fn looks_tagged(line: &str) -> bool {
    let Some(rest) = line.strip_prefix('#') else { return false };
    let Some((id, _)) = rest.split_once(": ") else { return false };
    id.contains('-') && !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

#[cfg(test)]
mod tests {
    use super::*;
    use tasktrail_core::model::{CardStage, Workspace, WorkspaceOrigin};
    use tasktrail_core::settings::SetupProvider;

    fn card(id: &str, tree: Option<&str>) -> CardMeta {
        CardMeta {
            id: id.into(),
            title: "t".into(),
            stage: CardStage::WorkInProgress,
            home_board: "wip".into(),
            created_at: 0,
            updated_at: 0,
            aliases: vec![],
            workspace: tree.map(|t| Workspace {
                branch: "feature/dev@x".into(),
                worktree: t.into(),
                origin: WorkspaceOrigin::Existing,
                fork_point: None,
                env: None,
                port: None,
                domain: None,
                provider: SetupProvider::Builtin,
                installed: false,
                in_primary: false,
                created: false,
                missing: false,
            }),
            agents: vec![],
            models: Default::default(),
            providers: Default::default(),
            placements: vec![],
            tracker: None,
            linked: vec![],
            instruction: None,
            template: None,
            prompt_ready: false,
            checks: None,
            worked_secs: 0,
            logged_secs: 0,
            priority: Default::default(),
        }
    }

    #[test]
    fn finds_the_task_and_tags_once() {
        let cards = [card("TT-1A2B3C", Some("D:\\code\\app.feature-dev-x")), card("TT-FFFFFF", None)];
        assert_eq!(task_for(cards.iter(), Some("fix/dev@tt-ffffff-crash"), "X:/other").as_deref(), Some("TT-FFFFFF"));
        assert_eq!(task_for(cards.iter(), Some("feature/dev@x"), "d:/code/app.feature-dev-x/").as_deref(), Some("TT-1A2B3C"));
        assert_eq!(task_for(cards.iter(), Some("main"), "X:/other"), None);

        assert_eq!(tag_message("Fix login\n", Some("message"), "#TT-1A2B3C: ").as_deref(), Some("#TT-1A2B3C: Fix login\n"));
        assert_eq!(tag_message("#TT-1A2B3C: Fix", Some("message"), "#TT-1A2B3C: "), None);
        assert_eq!(tag_message("#ST-0040: feat: x", None, "#TT-1A2B3C: "), None);
        assert_eq!(tag_message("Merge branch 'x'", Some("merge"), "#TT-1A2B3C: "), None);
        assert_eq!(tag_message("#7 is fixed", None, "#TT-1A2B3C: ").as_deref(), Some("#TT-1A2B3C: #7 is fixed"));
    }
}

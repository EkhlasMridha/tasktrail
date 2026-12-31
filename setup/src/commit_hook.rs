//! TaskTrail's own commit tagging (PLAN.md, Step 11, "Without vivasync"): a
//! `prepare-commit-msg` hook that puts the task id in front of commit messages.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use tasktrail_core::commit_code::commit_code;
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

const PUSH_MARKER: &str = "# tasktrail pre-push";

/// git's `pre-push` hook for agents under the user's rules (PLAN.md, 23.3): they never
/// push, whatever command they try; the user's own pushes go ahead. Shared by all the
/// repo's worktrees. Returns a note when it was left alone.
pub fn install_pre_push(primary: &Path) -> Result<Option<String>> {
    let common = PathBuf::from(git(primary, &["rev-parse", "--path-format=absolute", "--git-common-dir"])?.trim());
    let hooks = PathBuf::from(git(primary, &["rev-parse", "--path-format=absolute", "--git-path", "hooks"])?.trim());
    if !hooks.starts_with(&common) {
        return Ok(Some(format!(
            "agents' pushes are stopped by their rules only: hooks live in {} (core.hooksPath), which TaskTrail doesn't change",
            hooks.display()
        )));
    }
    let path = hooks.join("pre-push");
    match std::fs::read_to_string(&path) {
        Ok(old) if old.contains(PUSH_MARKER) => {
            if old != PRE_PUSH {
                std::fs::write(&path, PRE_PUSH)?;
            }
            executable(&path)?;
        }
        Ok(_) => {
            return Ok(Some(format!(
                "agents' pushes are stopped by their rules only: {} already has a pre-push hook; TaskTrail left it",
                hooks.display()
            )))
        }
        Err(_) => {
            std::fs::create_dir_all(&hooks)?;
            std::fs::write(&path, PRE_PUSH).with_context(|| format!("writing {}", path.display()))?;
            executable(&path)?;
        }
    }
    Ok(None)
}

/// git runs a hook only if it may (outside Windows).
fn executable(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
    }
    let _ = path;
    Ok(())
}

/// TASKTRAIL_GUARD is set only in the sessions of agents under rules.
const PRE_PUSH: &str = "#!/bin/sh\n# tasktrail pre-push\n\
if [ -n \"$TASKTRAIL_GUARD\" ]; then\n\
  echo \"Stopped by TaskTrail: agents don't push. The user pushes, or TaskTrail when it merges the task.\" >&2\n\
  exit 1\n\
fi\n";

/// The task a commit belongs to: an id in the branch name, else the card whose worktree
/// this is. A part of a tracker task commits with that task's code (PLAN.md, 49).
pub fn task_for<'a>(cards: impl Iterator<Item = &'a CardMeta> + Clone, hint: Option<&str>, branch: Option<&str>, worktree: &str) -> Option<String> {
    let code = |c: &'a CardMeta| commit_code(c, |id| cards.clone().find(|x| x.id == id)).to_string();
    // The card whose agent or commit run is committing (TASKTRAIL_CARD): in a worktree
    // several cards share, neither the branch nor the folder tells them apart (23.6).
    if let Some(h) = hint.map(str::trim).filter(|h| !h.is_empty()) {
        let hit = cards.clone().find(|c| c.id.eq_ignore_ascii_case(h) || c.tags().iter().any(|t| t.eq_ignore_ascii_case(h)));
        if let Some(c) = hit {
            return Some(code(c));
        }
    }
    if let Some(b) = branch {
        let upper = b.to_uppercase();
        let by_name = cards.clone().find(|c| c.tags().iter().any(|id| upper.contains(&id.to_uppercase())));
        if let Some(c) = by_name {
            return Some(code(c));
        }
    }
    let want = norm(worktree);
    cards.clone().find(|c| c.workspace.as_ref().is_some_and(|w| norm(&w.worktree) == want)).map(code)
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
                host: None,
                host_unlisted: false,
                provider: SetupProvider::Builtin,
                installed: false,
                in_primary: false,
                created: false,
                missing: false,
                deps: None,
            }),
            agents: vec![],
            models: Default::default(),
            efforts: Default::default(),
            providers: Default::default(),
            placements: vec![],
            tracker: None,
            linked: vec![],
            prompt: None,
            instruction: None,
            template: None,
            prompt_ready: false,
            checks: None,
            worked_secs: 0,
            logged_secs: 0,
            priority: Default::default(),
            sessions: Vec::new(),
            commits: Vec::new(),
            waits: None,
            review_rounds: 0,
            cloned_from: None,
            has_story: false,
            target: None,
            ..Default::default()
        }
    }

    #[test]
    fn finds_the_task_and_tags_once() {
        let cards = [card("TT-1A2B3C", Some("D:\\code\\app.feature-dev-x")), card("TT-FFFFFF", None)];
        assert_eq!(task_for(cards.iter(), None, Some("fix/dev@tt-ffffff-crash"), "X:/other").as_deref(), Some("TT-FFFFFF"));
        assert_eq!(task_for(cards.iter(), None, Some("feature/dev@x"), "d:/code/app.feature-dev-x/").as_deref(), Some("TT-1A2B3C"));
        assert_eq!(task_for(cards.iter(), None, Some("main"), "X:/other"), None);
        // In a shared worktree the committing card's hint wins over the folder.
        assert_eq!(task_for(cards.iter(), Some("tt-ffffff"), Some("feature/dev@x"), "d:/code/app.feature-dev-x/").as_deref(), Some("TT-FFFFFF"));
        assert_eq!(task_for(cards.iter(), Some("TT-000000"), Some("main"), "X:/other"), None, "an unknown hint is ignored");

        // A part of a tracker task: the task's code, from the hint and from the folder.
        let mut top = card("TK-0104", None);
        top.tracker = Some(serde_json::from_value(serde_json::json!({"adapter": "vivaos", "code": "TK-0104", "project": "p", "kind": "task", "fetched_at": 0})).unwrap());
        let mut part = card("TT-3", Some("D:/code/part"));
        part.parent = Some("TK-0104".into());
        let group = [part, top];
        assert_eq!(task_for(group.iter(), Some("TT-3"), Some("main"), "X:/other").as_deref(), Some("TK-0104"));
        assert_eq!(task_for(group.iter(), None, Some("feature/x"), "D:/code/part").as_deref(), Some("TK-0104"));

        assert_eq!(tag_message("Fix login\n", Some("message"), "#TT-1A2B3C: ").as_deref(), Some("#TT-1A2B3C: Fix login\n"));
        assert_eq!(tag_message("#TT-1A2B3C: Fix", Some("message"), "#TT-1A2B3C: "), None);
        assert_eq!(tag_message("#ST-0040: feat: x", None, "#TT-1A2B3C: "), None);
        assert_eq!(tag_message("Merge branch 'x'", Some("merge"), "#TT-1A2B3C: "), None);
        assert_eq!(tag_message("#7 is fixed", None, "#TT-1A2B3C: ").as_deref(), Some("#TT-1A2B3C: #7 is fixed"));
    }

    #[test]
    fn agents_under_rules_cannot_push() {
        let base = std::env::temp_dir().join(format!("tt-prepush-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let run = |dir: &Path, args: &[&str], guard: bool| {
            let mut c = std::process::Command::new("git");
            c.current_dir(dir).args(args).env_remove("TASKTRAIL_GUARD");
            if guard {
                c.env("TASKTRAIL_GUARD", "1");
            }
            c.output().unwrap()
        };
        let remote = base.join("remote.git");
        let repo = base.join("repo");
        assert!(run(&base, &["init", "-q", "--bare", remote.to_str().unwrap()], false).status.success());
        assert!(run(&base, &["init", "-q", repo.to_str().unwrap()], false).status.success());
        for args in [
            &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "x"][..],
            &["remote", "add", "origin", remote.to_str().unwrap()][..],
        ] {
            assert!(run(&repo, args, false).status.success());
        }
        assert_eq!(install_pre_push(&repo).unwrap(), None);
        let out = run(&repo, &["push", "-q", "origin", "HEAD:refs/heads/a"], true);
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("agents don't push"));
        assert!(run(&repo, &["push", "-q", "origin", "HEAD:refs/heads/a"], false).status.success(), "the user's push goes ahead");
        // Installing again changes nothing; another tool's hook is left alone.
        assert_eq!(install_pre_push(&repo).unwrap(), None);
        let hook = repo.join(".git/hooks/pre-push");
        std::fs::write(&hook, "#!/bin/sh\nexit 0\n").unwrap();
        assert!(install_pre_push(&repo).unwrap().is_some());
        let _ = std::fs::remove_dir_all(&base);
    }
}

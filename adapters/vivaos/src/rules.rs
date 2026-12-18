//! vivasync's shared rules file, `config.json` (PLAN.md, Step 8): TaskTrail edits the
//! repo list and the status rule of each destination branch (`mainBranches`); vivasync's
//! merge hook keeps doing the status moves, so a card never gets two updates.
//!
//! Keys TaskTrail doesn't know are kept as they are, and so is their order. A save is
//! checked with `vivaos-sync.js config check` and undone when it fails.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::Vivasync;

/// What happens to a card when its work lands on a destination branch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct StatusRule {
    /// The VivaOS project whose cards move (cards of other projects are left).
    pub project: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// The status a task moves to: none leaves tasks, `comment` only comments.
    #[serde(default)]
    pub task: Option<String>,
    /// The same for issues.
    #[serde(default)]
    pub issue: Option<String>,
    /// Only once the merge is pushed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub on_push: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// A VivaOS project's status order, for tasks and for issues.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Workflow {
    #[serde(default)]
    pub task: Vec<String>,
    #[serde(default)]
    pub issue: Vec<String>,
}

/// What the status rules screen shows for one repo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Rules {
    /// The repo's key in `repos`, when vivasync knows it.
    pub repo_key: Option<String>,
    /// Branch → rule.
    pub rules: BTreeMap<String, StatusRule>,
    pub projects: Vec<String>,
    pub workflow: BTreeMap<String, Workflow>,
}

fn read_value(path: &Path) -> Result<Value> {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let v: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).with_context(|| format!("{} is not valid JSON", path.display()))?;
            if !v.is_object() {
                bail!("{} is not a JSON object", path.display());
            }
            Ok(v)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Value::Object(Map::new())),
        Err(e) => Err(anyhow!("reading {}: {e}", path.display())),
    }
}

fn norm(p: &str) -> String {
    p.replace('\\', "/").trim_end_matches('/').to_lowercase()
}

/// The repo's key in `repos` (matched by path).
pub fn repo_key(config: &Value, repo: &Path) -> Option<String> {
    let want = norm(&repo.display().to_string());
    config.get("repos")?.as_object()?.iter().find(|(_, v)| v.as_str().is_some_and(|p| norm(p) == want)).map(|(k, _)| k.clone())
}

/// The rules screen for a repo.
pub fn read(path: &Path, repo: &Path) -> Result<Rules> {
    let c = read_value(path)?;
    let key = repo_key(&c, repo);
    let mut rules = BTreeMap::new();
    if let Some(branches) = key.as_ref().and_then(|k| c.get("mainBranches")?.get(k)?.as_object().cloned()) {
        for (branch, rule) in branches {
            if let Ok(r) = serde_json::from_value::<StatusRule>(rule) {
                rules.insert(branch, r);
            }
        }
    }
    let projects = c.get("projects").and_then(|p| serde_json::from_value(p.clone()).ok()).unwrap_or_default();
    let workflow = c.get("workflowOrder").and_then(|w| serde_json::from_value(w.clone()).ok()).unwrap_or_default();
    Ok(Rules { repo_key: key, rules, projects, workflow })
}

/// Changes the file, checks it with vivasync and runs `install`; a failed check puts the
/// old file back and returns the problems. Notes say what else went wrong.
pub fn save(path: &Path, vivasync: Option<&Vivasync>, change: impl FnOnce(&mut Map<String, Value>) -> Result<()>) -> Result<Vec<String>> {
    let old = std::fs::read(path).ok();
    let mut v = read_value(path)?;
    change(v.as_object_mut().expect("checked by read_value"))?;
    let text = serde_json::to_string_pretty(&v)? + "\n";
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tasktrail-tmp");
    std::fs::write(&tmp, &text)?;
    std::fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))?;
    let Some(viva) = vivasync else {
        return Ok(vec!["vivasync was not found: the rules are saved but not checked".into()]);
    };
    let dir = path.parent().unwrap_or(Path::new("."));
    if let Err(e) = viva.check(dir) {
        match &old {
            Some(bytes) => std::fs::write(path, bytes)?,
            None => std::fs::remove_file(path)?,
        }
        bail!("not saved, vivasync refused it: {e:#}");
    }
    Ok(match viva.install(dir) {
        Ok(_) => vec![],
        Err(e) => vec![format!("saved, but the git hooks were not updated: {e:#}")],
    })
}

/// Adds the repo to `repos` when it is not there: its key, new or found.
pub fn add_repo(c: &mut Map<String, Value>, repo: &Path) -> String {
    if let Some(k) = repo_key(&Value::Object(c.clone()), repo) {
        return k;
    }
    let repos = c.entry("repos").or_insert_with(|| Value::Object(Map::new()));
    if !repos.is_object() {
        *repos = Value::Object(Map::new());
    }
    let repos = repos.as_object_mut().expect("just made an object");
    let base: String = repo
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_else(|| "repo".into())
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
        .collect();
    let mut key = base.clone();
    let mut n = 2;
    while repos.contains_key(&key) {
        key = format!("{base}-{n}");
        n += 1;
    }
    repos.insert(key.clone(), Value::String(repo.display().to_string().replace('\\', "/")));
    key
}

/// Sets (or with `None` removes) one branch's rule. Keys of the old rule TaskTrail
/// doesn't edit are kept.
pub fn set_rule(c: &mut Map<String, Value>, repo_key: &str, branch: &str, rule: Option<&StatusRule>) -> Result<()> {
    let all = c.entry("mainBranches").or_insert_with(|| Value::Object(Map::new()));
    let all = all.as_object_mut().ok_or_else(|| anyhow!("mainBranches is not an object"))?;
    let repo = all.entry(repo_key).or_insert_with(|| Value::Object(Map::new()));
    let repo = repo.as_object_mut().ok_or_else(|| anyhow!("mainBranches.{repo_key} is not an object"))?;
    let Some(rule) = rule else {
        repo.remove(branch);
        return Ok(());
    };
    if rule.project.trim().is_empty() {
        bail!("choose the VivaOS project whose cards move");
    }
    let new = serde_json::to_value(rule)?;
    let new = new.as_object().expect("a struct");
    let slot = repo.entry(branch).or_insert_with(|| Value::Object(Map::new()));
    if !slot.is_object() {
        *slot = Value::Object(Map::new());
    }
    let slot = slot.as_object_mut().expect("just made an object");
    for k in ["group", "onPush", "fallback", "note"] {
        if !new.contains_key(k) {
            slot.remove(k);
        }
    }
    for (k, v) in new {
        slot.insert(k.clone(), v.clone());
    }
    Ok(())
}

/// Statuses compared as vivasync does: case, spaces and punctuation ignored.
fn same_status(a: &str, b: &str) -> bool {
    let key = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect::<String>();
    key(a) == key(b)
}

const IN_PROGRESS: &str = "In progress";

impl Rules {
    /// The project's status order for a task or an issue (empty when unknown).
    fn order(&self, project: &str, issue: bool) -> &[String] {
        let w = self.workflow.get(project).or_else(|| self.workflow.iter().find(|(k, _)| k.trim().eq_ignore_ascii_case(project.trim())).map(|(_, w)| w));
        w.map(|w| if issue { &w.issue } else { &w.task }).map(Vec::as_slice).unwrap_or_default()
    }

    /// A card's status while its work is in progress: the project's own spelling of
    /// "In progress".
    pub fn working_status(&self, project: &str, issue: bool) -> String {
        self.order(project, issue).iter().find(|s| same_status(s, IN_PROGRESS)).cloned().unwrap_or_else(|| IN_PROGRESS.into())
    }

    /// A card's status once its work is merged and pushed to `branch`, the task's source
    /// branch: that branch's rule ("Test ready-Dev"), with its fallback; else, or when the
    /// rule is for another project or only comments, the status after "In progress" in
    /// the project's workflow. None when neither is known.
    pub fn tested_status(&self, branch: &str, project: &str, issue: bool) -> Option<(String, Option<String>)> {
        if let Some(rule) = self.rules.get(branch).filter(|r| project.trim().is_empty() || r.project.trim().eq_ignore_ascii_case(project.trim())) {
            let target = if issue { &rule.issue } else { &rule.task };
            if let Some(t) = target.as_deref().map(str::trim).filter(|t| !t.is_empty() && !t.eq_ignore_ascii_case("comment")) {
                let fallback = if issue { None } else { rule.fallback.clone() };
                return Some((t.to_string(), fallback));
            }
        }
        let order = self.order(project, issue);
        let at = order.iter().position(|s| same_status(s, IN_PROGRESS))?;
        order.get(at + 1).map(|s| (s.clone(), None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_working_and_tested_statuses() {
        let wf = |task: &[&str], issue: &[&str]| Workflow { task: task.iter().map(|s| s.to_string()).collect(), issue: issue.iter().map(|s| s.to_string()).collect() };
        let mut r = Rules::default();
        r.workflow.insert("Financfy".into(), wf(&["Assigned", "In progress", "Test ready-Dev", "Done"], &["Open", "In progress", "Deployed on dev"]));
        r.workflow.insert("Garments".into(), wf(&["To Do", "In Progress", "Backend ready", "Ready for test(Dev)"], &[]));
        r.rules.insert("enterprise".into(), StatusRule { project: "Garments".into(), task: Some("Ready for test(Dev)".into()), issue: Some("Deployed on dev".into()), fallback: Some("Ready For Test".into()), ..Default::default() });
        r.rules.insert("stylent-prod".into(), StatusRule { project: "Garments".into(), task: Some("comment".into()), ..Default::default() });
        assert_eq!(r.working_status("Garments", false), "In Progress");
        assert_eq!(r.working_status("financfy", true), "In progress");
        assert_eq!(r.working_status("Unknown", false), "In progress");
        assert_eq!(r.tested_status("enterprise", "Garments", false), Some(("Ready for test(Dev)".into(), Some("Ready For Test".into()))));
        assert_eq!(r.tested_status("enterprise", "Garments", true), Some(("Deployed on dev".into(), None)));
        // No rule for the branch: the status after In progress.
        assert_eq!(r.tested_status("financfy-dev", "Financfy", false), Some(("Test ready-Dev".into(), None)));
        // A rule for another project, or one that only comments, goes by the workflow too.
        assert_eq!(r.tested_status("enterprise", "Financfy", true), Some(("Deployed on dev".into(), None)));
        assert_eq!(r.tested_status("stylent-prod", "Garments", false), Some(("Backend ready".into(), None)));
        assert_eq!(r.tested_status("main", "Unknown", false), None);
    }

    #[test]
    fn edits_a_rule_and_keeps_what_it_does_not_know() {
        let dir = std::env::temp_dir().join(format!("tt-rules-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        std::fs::write(
            &path,
            r#"{"version":1,"repos":{"accounts":"D:/financfy_frontend"},"projects":["Financfy"],
               "mainBranches":{"accounts":{"financfy-dev":{"group":"saas","project":"Financfy","task":"Test ready-Dev","issue":"Deployed on dev","note":"n","extra":7}}},
               "workflowOrder":{"Financfy":{"task":["In progress","Test ready-Dev","Done"],"issue":["Open","Closed"]}},"linkedRepos":{}}"#,
        )
        .unwrap();
        let repo = Path::new("D:\\financfy_frontend\\");
        let r = read(&path, repo).unwrap();
        assert_eq!(r.repo_key.as_deref(), Some("accounts"));
        let mut rule = r.rules["financfy-dev"].clone();
        assert_eq!(rule.task.as_deref(), Some("Test ready-Dev"));
        rule.task = Some("Done".into());
        rule.on_push = true;
        rule.note = None;
        let notes = save(&path, None, |c| {
            set_rule(c, "accounts", "financfy-dev", Some(&rule))?;
            set_rule(c, "accounts", "production", Some(&StatusRule { project: "Financfy".into(), task: Some("Done".into()), issue: None, ..Default::default() }))
        })
        .unwrap();
        assert!(notes[0].contains("not checked"));
        let text = std::fs::read_to_string(&path).unwrap();
        let v: Value = serde_json::from_str(&text).unwrap();
        let dev = &v["mainBranches"]["accounts"]["financfy-dev"];
        assert_eq!(dev["task"], "Done");
        assert_eq!(dev["onPush"], true);
        assert_eq!(dev["extra"], 7, "unknown keys stay");
        assert!(dev.get("note").is_none());
        assert_eq!(v["mainBranches"]["accounts"]["production"]["issue"], Value::Null);
        assert!(text.find("\"version\"").unwrap() < text.find("\"repos\"").unwrap(), "order kept");

        // A new repo gets a key from its folder name.
        save(&path, None, |c| {
            assert_eq!(add_repo(c, Path::new("D:/work/My App")), "my-app");
            assert_eq!(add_repo(c, Path::new("d:\\financfy_frontend")), "accounts");
            Ok(())
        })
        .unwrap();
        assert_eq!(read(&path, Path::new("D:/work/My App")).unwrap().repo_key.as_deref(), Some("my-app"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_refused_save_puts_the_old_file_back() {
        let dir = std::env::temp_dir().join(format!("tt-rules-refused-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        std::fs::write(&path, "{\"repos\":{}}\n").unwrap();
        let fake = dir.join("fake.cmd");
        std::fs::write(&fake, "@echo off\r\nif \"%1\"==\"config\" (echo mainBranches.x: unknown status 1>&2& exit /b 1)\r\n").unwrap();
        let viva = Vivasync { program: fake };
        let err = save(&path, Some(&viva), |c| set_rule(c, "x", "main", Some(&StatusRule { project: "P".into(), task: Some("Nope".into()), ..Default::default() })))
            .unwrap_err()
            .to_string();
        assert!(err.contains("unknown status"), "{err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"repos\":{}}\n");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

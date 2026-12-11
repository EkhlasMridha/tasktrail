//! Profiles (PLAN.md, Step 11): a starting point for a project's settings and destination
//! branches. `default` and `financfy` ship with TaskTrail; the user's own go in
//! `data\profiles\<name>.json` and win over shipped ones of the same name.

use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::model::Stage;
use crate::settings::ProjectSettings;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub settings: ProjectSettings,
    /// Destination boards a new project gets.
    #[serde(default)]
    pub destinations: Vec<Destination>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Destination {
    pub branch: String,
    pub stage: Stage,
}

const SHIPPED: &[&str] = &[include_str!("../../profiles/financfy.json")];

fn default_profile() -> Profile {
    Profile {
        name: "default".into(),
        description: "Any repo: TaskTrail's own worktree setup, local tasks only".into(),
        settings: ProjectSettings::default(),
        destinations: vec![],
    }
}

/// Every profile, shipped first, then the user's (`<data>/profiles`), sorted by name.
pub fn all(data: &Path) -> Vec<Profile> {
    let mut out = vec![default_profile()];
    out.extend(SHIPPED.iter().filter_map(|s| serde_json::from_str::<Profile>(s).ok()));
    if let Ok(entries) = std::fs::read_dir(data.join("profiles")) {
        for e in entries.flatten() {
            let path = e.path();
            if path.extension().is_some_and(|x| x == "json") {
                match read(&path) {
                    Ok(p) => {
                        out.retain(|o| o.name != p.name);
                        out.push(p);
                    }
                    Err(e) => tracing::warn!("profile {} skipped: {e:#}", path.display()),
                }
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

pub fn find(data: &Path, name: &str) -> Result<Profile> {
    let all = all(data);
    let names: Vec<&str> = all.iter().map(|p| p.name.as_str()).collect();
    all.iter()
        .find(|p| p.name.eq_ignore_ascii_case(name))
        .cloned()
        .with_context(|| format!("no profile '{name}' (there is: {})", names.join(", ")))
}

fn read(path: &Path) -> Result<Profile> {
    let bytes = std::fs::read(path)?;
    let p: Profile = serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", path.display()))?;
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{Adapter, SetupProvider};

    #[test]
    fn shipped_profiles_load_and_are_valid() {
        let dir = std::env::temp_dir().join(format!("tt-profiles-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let all = all(&dir);
        assert_eq!(all.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["default", "financfy"]);
        for p in &all {
            assert!(p.settings.problems().is_empty(), "{}: {:?}", p.name, p.settings.problems());
        }
        let f = find(&dir, "Financfy").unwrap();
        assert_eq!(f.settings.setup.provider, SetupProvider::Worktrunk);
        assert_eq!(f.settings.adapter, Adapter::Vivaos);
        assert_eq!(f.destinations[0].stage, Stage::Dev);

        // A user profile with the same name wins.
        std::fs::create_dir_all(dir.join("profiles")).unwrap();
        std::fs::write(dir.join("profiles/mine.json"), r#"{"name":"financfy","description":"mine"}"#).unwrap();
        assert_eq!(find(&dir, "financfy").unwrap().description, "mine");
        assert!(find(&dir, "nope").unwrap_err().to_string().contains("default, financfy"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

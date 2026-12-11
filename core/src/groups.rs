//! Interlinked project groups (PLAN.md, Step 10): apps that call each other in local dev.
//!
//! Stored in TaskTrail's `config.json` under `groups`, in the same shape as vivasync's
//! `linkedRepos`, so importing (and later mirroring) is a copy. Every change is checked
//! with [`Groups::problems`] before it is saved.

use std::collections::BTreeSet;

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};

use crate::settings::PortDefaults;

/// A name → value list that keeps its order (slots are handed out in listed order).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Ordered<T>(pub Vec<(String, T)>);

impl<T> Ordered<T> {
    pub fn get(&self, k: &str) -> Option<&T> {
        self.0.iter().find(|(n, _)| n == k).map(|(_, v)| v)
    }
    pub fn get_mut(&mut self, k: &str) -> Option<&mut T> {
        self.0.iter_mut().find(|(n, _)| n == k).map(|(_, v)| v)
    }
    pub fn contains(&self, k: &str) -> bool {
        self.get(k).is_some()
    }
    pub fn insert(&mut self, k: String, v: T) {
        match self.get_mut(&k) {
            Some(old) => *old = v,
            None => self.0.push((k, v)),
        }
    }
    pub fn remove(&mut self, k: &str) -> Option<T> {
        let i = self.0.iter().position(|(n, _)| n == k)?;
        Some(self.0.remove(i).1)
    }
    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn iter(&self) -> impl Iterator<Item = (&String, &T)> {
        self.0.iter().map(|(k, v)| (k, v))
    }
    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.0.iter().map(|(k, _)| k)
    }
}

impl<T: Serialize> Serialize for Ordered<T> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut m = s.serialize_map(Some(self.0.len()))?;
        for (k, v) in &self.0 {
            m.serialize_entry(k, v)?;
        }
        m.end()
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Ordered<T> {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<T>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for V<T> {
            type Value = Ordered<T>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut a: A) -> Result<Self::Value, A::Error> {
                let mut out = Vec::new();
                while let Some((k, v)) = a.next_entry::<String, T>()? {
                    out.push((k, v));
                }
                Ok(Ordered(out))
            }
        }
        d.deserialize_map(V(std::marker::PhantomData))
    }
}

pub type Groups = Ordered<Group>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Group {
    /// The mother project: it always points at every other project's port.
    #[serde(default)]
    pub parent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ports: Option<GroupPorts>,
    #[serde(default)]
    pub repos: Ordered<GroupRepo>,
}

/// A group's own port layout; anything left out comes from the global defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct GroupPorts {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocks: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct GroupRepo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<u32>,
    /// The `origin` repo name (last part of its path).
    #[serde(default)]
    pub remote: String,
    /// Primary checkouts of this project on this machine.
    #[serde(default)]
    pub paths: Vec<String>,
    /// Env keys that hold this project's own URL.
    #[serde(default)]
    pub self_keys: Vec<String>,
    /// Dev command; the port is appended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dev: Option<String>,
    /// Env keys in this project that hold another project's URL.
    #[serde(default)]
    pub links: Ordered<Vec<String>>,
}

/// Where a group's ports are: block `b`, slot `s` is `base + b * size + s`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    pub base: u32,
    pub blocks: u32,
    pub size: u32,
}

impl Layout {
    pub fn port(&self, block: u32, slot: u32) -> u32 {
        self.base + block * self.size + slot
    }
    /// One past the last port.
    pub fn end(&self) -> u64 {
        self.base as u64 + self.blocks as u64 * self.size as u64
    }
}

impl Group {
    /// Room for every project rounded up to 10, unless the size is set; about
    /// `defaults.span` ports in all.
    pub fn layout(&self, defaults: PortDefaults) -> Layout {
        let ports = self.ports.unwrap_or_default();
        let auto = (self.repos.len().max(1) as u32).div_ceil(10) * 10;
        let size = ports.size.unwrap_or(auto).max(1);
        Layout {
            base: ports.base.unwrap_or(defaults.base),
            blocks: ports.blocks.unwrap_or((defaults.span / size).max(1)),
            size,
        }
    }

    /// Every project's slot: the ones set, then the first free ones in listed order.
    pub fn slots(&self) -> Vec<(String, u32)> {
        let mut used: BTreeSet<u32> = self.repos.iter().filter_map(|(_, r)| r.slot).collect();
        let mut next = 0;
        self.repos
            .iter()
            .map(|(name, r)| {
                let slot = r.slot.unwrap_or_else(|| {
                    while used.contains(&next) {
                        next += 1;
                    }
                    used.insert(next);
                    next
                });
                (name.clone(), slot)
            })
            .collect()
    }
}

fn valid_key(k: &str) -> bool {
    let mut chars = k.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn valid_name(n: &str) -> bool {
    !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

impl Groups {
    /// What is wrong with the groups (PLAN.md, Step 10); empty when they are fine.
    pub fn problems(&self, defaults: PortDefaults) -> Vec<String> {
        let mut out = Vec::new();
        let mut seen: Vec<(&str, &str)> = Vec::new();
        for (gname, g) in self.iter() {
            if !valid_name(gname) {
                out.push(format!("'{gname}' is not a usable group name (letters, digits, - _ .)"));
            }
            if g.repos.is_empty() {
                // An empty group is fine while it is being set up.
            } else if !g.repos.contains(&g.parent) {
                out.push(format!("{gname}: the mother project '{}' is not in the group", g.parent));
            }
            let layout = g.layout(defaults);
            if (layout.size as usize) < g.repos.len() {
                out.push(format!(
                    "{gname}: block size {} is too small for {} projects",
                    layout.size,
                    g.repos.len()
                ));
            }
            if layout.blocks == 0 {
                out.push(format!("{gname}: needs at least one port block"));
            }
            if layout.base < 1024 || layout.end() > 65_536 {
                out.push(format!(
                    "{gname}: ports {}-{} are outside 1024-65535",
                    layout.base,
                    layout.end().saturating_sub(1)
                ));
            }
            let mut slots = BTreeSet::new();
            for (name, r) in g.repos.iter() {
                if !valid_name(name) {
                    out.push(format!("{gname}: '{name}' is not a usable project name"));
                }
                if let Some((other, _)) = seen.iter().find(|(_, p)| *p == name.as_str()) {
                    out.push(format!("{name} is in two groups ({other} and {gname})"));
                }
                seen.push((gname, name));
                if let Some(s) = r.slot {
                    if !slots.insert(s) {
                        out.push(format!("{gname}: slot {s} is used twice"));
                    }
                }
                if r.paths.is_empty() {
                    out.push(format!("{gname}/{name}: needs the path of its primary checkout"));
                }
                for k in &r.self_keys {
                    if !valid_key(k) {
                        out.push(format!("{gname}/{name}: '{k}' is not an env key name"));
                    }
                }
                for (to, keys) in r.links.iter() {
                    if to == name {
                        out.push(format!("{gname}/{name}: links to itself"));
                    } else if !g.repos.contains(to) {
                        out.push(format!("{gname}/{name}: links to {to}, which is not in the group"));
                    }
                    for k in keys {
                        if !valid_key(k) {
                            out.push(format!("{gname}/{name}: '{k}' is not an env key name"));
                        }
                    }
                }
            }
            for (name, slot) in g.slots() {
                if slot >= layout.size {
                    out.push(format!("{gname}/{name}: slot {slot} doesn't fit a block of {}", layout.size));
                }
            }
        }
        out
    }

    fn group_mut(&mut self, group: &str) -> Result<&mut Group> {
        match self.get_mut(group) {
            Some(g) => Ok(g),
            None => bail!("there is no group {group}"),
        }
    }

    pub fn add_group(&mut self, name: &str) -> Result<()> {
        if !valid_name(name) {
            bail!("'{name}' is not a usable group name (letters, digits, - _ .)");
        }
        if self.contains(name) {
            bail!("there is already a group {name}");
        }
        self.insert(name.into(), Group::default());
        Ok(())
    }

    pub fn remove_group(&mut self, name: &str) -> Result<Group> {
        match self.remove(name) {
            Some(g) => Ok(g),
            None => bail!("there is no group {name}"),
        }
    }

    pub fn set_mother(&mut self, group: &str, project: &str) -> Result<()> {
        let g = self.group_mut(group)?;
        if !g.repos.contains(project) {
            bail!("{project} is not in {group}");
        }
        g.parent = project.into();
        Ok(())
    }

    /// Adds a project and writes its slot down, so ports never move when the list is
    /// reordered. Returns warnings to show (the block size grew).
    pub fn add_project(&mut self, group: &str, name: &str, mut repo: GroupRepo, defaults: PortDefaults) -> Result<Vec<String>> {
        if !valid_name(name) {
            bail!("'{name}' is not a usable project name (letters, digits, - _ .)");
        }
        if let Some((other, _)) = self.iter().find(|(_, g)| g.repos.contains(name)) {
            bail!("{name} is already in the group {other}");
        }
        let g = self.group_mut(group)?;
        let before = g.layout(defaults);
        let fixed = g.ports.and_then(|p| p.size);
        if let Some(size) = fixed {
            if g.repos.len() as u32 >= size {
                bail!(
                    "{group} has a fixed block size of {size}, full with {} projects; raise it first \
                     (tasktrail config group ports {group} --size {})",
                    g.repos.len(),
                    size + 10
                );
            }
        }
        if repo.slot.is_none() {
            let used: BTreeSet<u32> = g.slots().into_iter().map(|(_, s)| s).collect();
            repo.slot = (0..).find(|s| !used.contains(s));
        }
        g.repos.insert(name.into(), repo);
        if g.parent.is_empty() {
            g.parent = name.into();
        }
        let after = g.layout(defaults);
        let mut warnings = Vec::new();
        if after.size != before.size {
            warnings.push(format!(
                "{group}'s port blocks grow from {} to {} ports: every task branch of this group gets \
                 new ports, and running dev servers need a restart",
                before.size, after.size
            ));
        }
        Ok(warnings)
    }

    /// Removes a project and every link to it.
    pub fn remove_project(&mut self, group: &str, name: &str) -> Result<()> {
        let g = self.group_mut(group)?;
        if !g.repos.contains(name) {
            bail!("{name} is not in {group}");
        }
        if g.parent == name && g.repos.len() > 1 {
            bail!("{name} is {group}'s mother project; make another project the mother first");
        }
        g.repos.remove(name);
        if g.parent == name {
            g.parent.clear();
        }
        for (_, r) in g.repos.0.iter_mut() {
            r.links.remove(name);
        }
        Ok(())
    }

    /// `from`'s env keys that hold `to`'s URL (replacing any set before).
    pub fn link(&mut self, group: &str, from: &str, to: &str, keys: Vec<String>) -> Result<()> {
        let g = self.group_mut(group)?;
        if !g.repos.contains(to) {
            bail!("{to} is not in {group}");
        }
        if from == to {
            bail!("a project can't link to itself");
        }
        if let Some(k) = keys.iter().find(|k| !valid_key(k)) {
            bail!("'{k}' is not an env key name");
        }
        if keys.is_empty() {
            bail!("name at least one env key");
        }
        match g.repos.get_mut(from) {
            Some(r) => r.links.insert(to.into(), keys),
            None => bail!("{from} is not in {group}"),
        }
        Ok(())
    }

    pub fn unlink(&mut self, group: &str, from: &str, to: &str) -> Result<()> {
        let g = self.group_mut(group)?;
        let Some(r) = g.repos.get_mut(from) else { bail!("{from} is not in {group}") };
        if r.links.remove(to).is_none() {
            bail!("{from} has no link to {to}");
        }
        Ok(())
    }

    /// Changes the port layout; `None` keeps a value as it is.
    pub fn set_ports(&mut self, group: &str, base: Option<u32>, blocks: Option<u32>, size: Option<u32>) -> Result<()> {
        let g = self.group_mut(group)?;
        let mut p = g.ports.unwrap_or_default();
        p.base = base.or(p.base);
        p.blocks = blocks.or(p.blocks);
        p.size = size.or(p.size);
        g.ports = (p != GroupPorts::default()).then_some(p);
        Ok(())
    }

    /// The group and project a repo belongs to: by `origin` name, else by path.
    pub fn find(&self, origin: Option<&str>, path: &str) -> Option<(String, String)> {
        let remote = origin.map(remote_name);
        let path = normalize(path);
        for (gname, g) in self.iter() {
            for (name, r) in g.repos.iter() {
                let by_remote = remote.as_deref().is_some_and(|rn| !r.remote.is_empty() && r.remote.eq_ignore_ascii_case(rn));
                let by_path = r.paths.iter().any(|p| normalize(p) == path);
                if by_remote || by_path {
                    return Some((gname.clone(), name.clone()));
                }
            }
        }
        None
    }
}

/// The repo name from an `origin` URL: `git@host:team/app.git` → `app`.
pub fn remote_name(origin: &str) -> String {
    let last = origin.trim_end_matches('/').rsplit(['/', ':', '\\']).next().unwrap_or(origin);
    last.trim_end_matches(".git").to_string()
}

fn normalize(p: &str) -> String {
    p.replace('\\', "/").trim_end_matches('/').to_lowercase()
}

/// Reads groups from vivasync's `config.json` (`linkedRepos`), if it has any.
pub fn import_vivasync(path: &std::path::Path) -> Result<Option<Groups>> {
    let Ok(bytes) = std::fs::read(path) else { return Ok(None) };
    let value: serde_json::Value = serde_json::from_slice(&bytes)?;
    match value.get("linkedRepos") {
        Some(v) if v.is_object() => Ok(Some(serde_json::from_value(v.clone())?)),
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const D: PortDefaults = PortDefaults { base: 20000, span: 10000 };

    fn repo(path: &str) -> GroupRepo {
        GroupRepo { paths: vec![path.into()], ..GroupRepo::default() }
    }

    #[test]
    fn vivasync_shape_round_trips_in_order() {
        let json = r#"{"shop":{"parent":"web","ports":{"base":20000,"blocks":1000,"size":10},
            "repos":{"web":{"slot":0,"remote":"web_front","paths":["D:/web"],"selfKeys":["BASE_URL"],
            "dev":"yarn dev -p","links":{"api":["API_URL"]}},
            "api":{"remote":"api","paths":["D:/api"],"selfKeys":[],"links":{}}}}}"#;
        let g: Groups = serde_json::from_str(json).unwrap();
        assert_eq!(g.get("shop").unwrap().repos.keys().collect::<Vec<_>>(), ["web", "api"]);
        assert!(g.problems(D).is_empty(), "{:?}", g.problems(D));
        let back: serde_json::Value = serde_json::to_value(&g).unwrap();
        assert_eq!(back["shop"]["repos"]["web"]["selfKeys"][0], "BASE_URL");
        let shop = g.get("shop").unwrap();
        assert_eq!(shop.slots(), vec![("web".into(), 0), ("api".into(), 1)]);
        assert_eq!(shop.layout(D).port(3, 1), 20031);
        assert_eq!(g.find(Some("git@gitlab.example.com:team/web_front.git"), "X:/elsewhere"), Some(("shop".into(), "web".into())));
        assert_eq!(g.find(None, "d:\\api\\"), Some(("shop".into(), "api".into())));
    }

    #[test]
    fn edits_keep_slots_and_check_sizes() {
        let mut g = Groups::default();
        g.add_group("shop").unwrap();
        assert!(g.add_group("shop").is_err());
        for i in 0..10 {
            g.add_project("shop", &format!("p{i}"), repo(&format!("D:/p{i}")), D).unwrap();
        }
        assert_eq!(g.get("shop").unwrap().parent, "p0");
        // The 11th project grows the automatic block size, with a warning.
        let w = g.add_project("shop", "p10", repo("D:/p10"), D).unwrap();
        assert!(w[0].contains("from 10 to 20"));
        assert_eq!(g.get("shop").unwrap().layout(D), Layout { base: 20000, blocks: 500, size: 20 });

        // A fixed size refuses instead.
        g.set_ports("shop", None, None, Some(11)).unwrap();
        assert!(g.add_project("shop", "p11", repo("D:/p11"), D).is_err());

        g.link("shop", "p1", "p2", vec!["P2_URL".into()]).unwrap();
        assert!(g.link("shop", "p1", "nope", vec!["X".into()]).is_err());
        assert!(g.link("shop", "p1", "p2", vec!["bad key".into()]).is_err());
        assert!(g.remove_project("shop", "p0").is_err(), "the mother can't go first");
        g.set_mother("shop", "p1").unwrap();
        g.remove_project("shop", "p2").unwrap();
        assert!(g.get("shop").unwrap().repos.get("p1").unwrap().links.is_empty());
        // p3's slot didn't move when p2 left.
        assert_eq!(g.get("shop").unwrap().repos.get("p3").unwrap().slot, Some(3));
        assert!(g.problems(D).is_empty(), "{:?}", g.problems(D));
    }

    #[test]
    fn problems_are_found() {
        let mut g = Groups::default();
        g.add_group("a").unwrap();
        g.add_group("b").unwrap();
        g.add_project("a", "x", repo("D:/x"), D).unwrap();
        g.get_mut("b").unwrap().repos.insert("x".into(), GroupRepo { slot: Some(0), ..repo("D:/x") });
        g.get_mut("b").unwrap().parent = "nobody".into();
        g.set_ports("a", Some(65_000), Some(1000), None).unwrap();
        let p = g.problems(D).join("\n");
        assert!(p.contains("x is in two groups"), "{p}");
        assert!(p.contains("mother project 'nobody'"), "{p}");
        assert!(p.contains("outside 1024-65535"), "{p}");
    }
}

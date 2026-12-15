//! Ports: one block per task branch, from a hash of the branch name (PLAN.md, Steps 9–10).
//!
//! The registry (`port-blocks.txt`, `<key> <first port> [size]` per line) is shared with
//! Worktrunk's `financfy-dev.sh`, so both hand out blocks from the same list. The second
//! field is the block's first port (`20000 + block * size`), not the block's number.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use tasktrail_core::groups::{Groups, Layout};
use tasktrail_core::settings::PortDefaults;

/// POSIX `cksum`: CRC-32 (polynomial 0x04C11DB7) over the bytes and then their length,
/// as `printf %s "<branch>" | cksum` prints it.
pub fn cksum(data: &[u8]) -> u32 {
    fn step(crc: u32, byte: u8) -> u32 {
        let mut crc = crc ^ ((byte as u32) << 24);
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 { (crc << 1) ^ 0x04C1_1DB7 } else { crc << 1 };
        }
        crc
    }
    let mut crc = data.iter().fold(0u32, |c, b| step(c, *b));
    let mut len = data.len();
    while len > 0 {
        crc = step(crc, (len & 0xff) as u8);
        len >>= 8;
    }
    !crc
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub key: String,
    /// The block's first port.
    pub start: u32,
    pub size: u32,
}

#[derive(Debug, Clone)]
pub struct Registry {
    path: PathBuf,
    pub entries: Vec<Entry>,
}

impl Registry {
    /// A missing file is an empty registry.
    pub fn load(path: &Path) -> Result<Registry> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        let entries = text
            .lines()
            .filter_map(|l| {
                let mut f = l.split_whitespace();
                let key = f.next()?;
                let start = f.next()?.parse().ok()?;
                // Older `<environment> <first port>` lines were 10-port blocks.
                let size = f.next().and_then(|s| s.parse().ok()).unwrap_or(10);
                Some(Entry { key: key.to_string(), start, size })
            })
            .collect();
        Ok(Registry { path: path.to_path_buf(), entries })
    }

    pub fn get(&self, key: &str) -> Option<&Entry> {
        self.entries.iter().rev().find(|e| e.key == key)
    }

    /// Adds a line at the end (Worktrunk's script reads and appends the same way).
    pub fn save(&mut self, entry: Entry) -> Result<()> {
        use std::io::Write;
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&self.path)?;
        // Start on a new line even if the file doesn't end with one.
        let needs_newline = std::fs::read(&self.path).map(|b| !b.is_empty() && !b.ends_with(b"\n")).unwrap_or(false);
        let line = format!("{}{} {} {}\n", if needs_newline { "\n" } else { "" }, entry.key, entry.start, entry.size);
        f.write_all(line.as_bytes())?;
        self.entries.push(entry);
        Ok(())
    }
}

impl Registry {
    /// Frees a branch's block (PLAN.md, 6.1 #9): its lines go, every other line stays as
    /// it is. Returns whether there was one.
    pub fn remove(&mut self, key: &str) -> Result<bool> {
        if !self.entries.iter().any(|e| e.key == key) {
            return Ok(false);
        }
        let text = std::fs::read_to_string(&self.path).unwrap_or_default();
        let kept: Vec<&str> = text.lines().filter(|l| l.split_whitespace().next() != Some(key)).collect();
        let mut out = kept.join("\n");
        if !out.is_empty() {
            out.push('\n');
        }
        let tmp = self.path.with_extension("txt.tasktrail-tmp");
        std::fs::write(&tmp, out)?;
        std::fs::rename(&tmp, &self.path).with_context(|| format!("writing {}", self.path.display()))?;
        self.entries.retain(|e| e.key != key);
        Ok(true)
    }
}

/// Port ranges Windows keeps for itself (`netsh int ipv4 show excludedportrange`).
pub fn reserved_ranges() -> Vec<(u32, u32)> {
    if !cfg!(windows) {
        return vec![];
    }
    let out = tasktrail_core::proc::command("netsh")
        .args(["int", "ipv4", "show", "excludedportrange", "protocol=tcp"])
        .output();
    let Ok(out) = out else { return vec![] };
    parse_reserved(&String::from_utf8_lossy(&out.stdout))
}

fn parse_reserved(text: &str) -> Vec<(u32, u32)> {
    text.lines()
        .filter_map(|l| {
            let mut nums = l.split_whitespace().map(|w| w.trim_end_matches('*')).filter_map(|w| w.parse::<u32>().ok());
            Some((nums.next()?, nums.next()?))
        })
        .collect()
}

/// Where a repo's ports come from: its group's layout and slot, or a group of one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortPlan {
    pub layout: Layout,
    pub slot: u32,
    /// (group, project) when the repo is in a linked group.
    pub member: Option<(String, String)>,
}

pub fn plan(groups: &Groups, defaults: PortDefaults, origin: Option<&str>, primary: &str) -> PortPlan {
    if let Some((g, p)) = groups.find(origin, primary) {
        let group = groups.get(&g).expect("found");
        let slot = group.slots().into_iter().find(|(n, _)| *n == p).map_or(0, |(_, s)| s);
        return PortPlan { layout: group.layout(defaults), slot, member: Some((g, p)) };
    }
    let size = 10;
    PortPlan {
        layout: Layout { base: defaults.base, blocks: (defaults.span / size).max(1), size },
        slot: 0,
        member: None,
    }
}

/// The first port of the branch's block: the saved one, else its hash moved past blocks
/// that overlap another saved range or a Windows reserved range. Saved only when `save`
/// (task branches; a branch without an environment is not saved). A project's port is
/// this plus its slot.
pub fn block_for(branch: &str, layout: Layout, registry: &mut Registry, reserved: &[(u32, u32)], save: bool) -> Result<u32> {
    if let Some(e) = registry.get(branch) {
        // A saved block that ports can't fit in (the file was edited by hand) is picked again.
        if e.start as u64 + layout.size as u64 <= u16::MAX as u64 + 1 {
            return Ok(e.start);
        }
    }
    let first = cksum(branch.as_bytes()) % layout.blocks;
    let taken: Vec<(u64, u64)> = registry
        .entries
        .iter()
        .filter(|e| e.key != branch)
        .map(|e| (e.start as u64, e.start as u64 + e.size as u64))
        .collect();
    for i in 0..layout.blocks {
        let block = (first + i) % layout.blocks;
        let lo = layout.base as u64 + block as u64 * layout.size as u64;
        let hi = lo + layout.size as u64;
        let clash = taken.iter().any(|(a, b)| lo < *b && *a < hi)
            || reserved.iter().any(|(a, b)| lo <= *b as u64 && (*a as u64) < hi);
        if !clash {
            let start = lo as u32;
            if save {
                registry.remove(branch)?;
                registry.save(Entry { key: branch.to_string(), start, size: layout.size })?;
            }
            return Ok(start);
        }
    }
    bail!("no free port block left between {} and {}", layout.base, layout.end() - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cksum_matches_the_posix_tool() {
        // `printf %s ... | cksum`
        assert_eq!(cksum(b""), 4294967295);
        assert_eq!(cksum(b"abc"), 1219131554);
        assert_eq!(cksum(b"feature/stylent@grn-filter"), 4261765221);
    }

    #[test]
    fn blocks_are_saved_and_skip_clashes() {
        let dir = std::env::temp_dir().join(format!("tt-ports-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("port-blocks.txt");
        let layout = Layout { base: 20000, blocks: 1000, size: 10 };
        let mut reg = Registry::load(&path).unwrap();
        let b = "feature/stylent@grn-filter";
        let hashed = 20000 + 4261765221u32 % 1000 * 10; // 22210
        // An old environment entry sits on the hashed block, a reserved range on the next.
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, format!("stylent {hashed}")).unwrap();
        let mut reg2 = Registry::load(&path).unwrap();
        let reserved = [(hashed + 15, hashed + 15)];
        let got = block_for(b, layout, &mut reg2, &reserved, true).unwrap();
        assert_eq!(got, hashed + 20);
        // Saved as its first port, as Worktrunk's script does, and found again; the file
        // kept its old line.
        let reg3 = Registry::load(&path).unwrap();
        assert_eq!(reg3.get(b).map(|e| e.start), Some(hashed + 20));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), format!("stylent {hashed}\n{b} {} 10\n", hashed + 20));
        // Not saved when asked not to.
        assert_eq!(block_for("financfy-dev", layout, &mut reg, &[], false).unwrap(), 20000 + cksum(b"financfy-dev") % 1000 * 10);
        assert!(Registry::load(&path).unwrap().get("financfy-dev").is_none());
        // Freed: only its line goes.
        let mut reg4 = Registry::load(&path).unwrap();
        assert!(reg4.remove(b).unwrap());
        assert!(!reg4.remove(b).unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), format!("stylent {hashed}\n"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_worktrunk_lines_as_first_ports() {
        let dir = std::env::temp_dir().join(format!("tt-ports-wt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("port-blocks.txt");
        // A line Worktrunk's financfy-dev.sh wrote.
        std::fs::write(&path, "dev 20590\nfeature/stylent@tk-0008 27630 10\n").unwrap();
        let layout = Layout { base: 20000, blocks: 1000, size: 10 };
        let mut reg = Registry::load(&path).unwrap();
        assert_eq!(block_for("feature/stylent@tk-0008", layout, &mut reg, &[], false).unwrap(), 27630);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_reserved_ranges() {
        let text = "Protocol tcp Port Exclusion Ranges\n\nStart Port    End Port\n----------    --------\n      5357        5357\n     50000       50059     *\n";
        assert_eq!(parse_reserved(text), [(5357, 5357), (50000, 50059)]);
    }
}

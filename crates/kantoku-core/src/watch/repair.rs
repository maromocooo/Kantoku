//! Rebuilding a wrong re-run script: the memory that keeps it rare.
//!
//! When a re-run script fails, the strong model may say that the product
//! meets the check's definition and the script is wrong (stricter than the
//! expectation, relying on an old output format or on the environment).
//! Kantoku then runs the model's rewrite and replaces the script only when
//! the rewrite passes (`verify.rs`). Rebuilding makes a failing script pass,
//! so it can loosen a check; this module keeps it rare:
//!
//! * at most once per check per watch (the flow has no loop), and
//! * not again while the same definition keeps needing rebuilds: a rebuild
//!   that would be the `limit`-th within the last `window` watches of that
//!   check is refused (the check is failed and a stuck notice is raised).
//!   【仮決め】 limit 2 within 3 watches ([`DEFAULT_REPAIR_LIMIT`],
//!   [`DEFAULT_REPAIR_WINDOW`]; `CoreWatchRunner::with_repair_limit`).
//!
//! The counts and a log of every attempt live in
//! `.kantoku/watch/repairs.json`; old scripts are moved (never deleted) to
//! `.kantoku/watch/replaced-scripts/<scenario>/<check>-<time>.sh`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::runner::RepairOutcome;

/// A rebuild that would be this many within the window is refused.
pub const DEFAULT_REPAIR_LIMIT: u32 = 2;
/// How many recent watches of a check are counted.
pub const DEFAULT_REPAIR_WINDOW: u32 = 3;
/// Log entries kept per check.
const LOG_KEEP: usize = 20;

/// One attempt to rebuild a script.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepairLog {
    pub at: String,
    pub def_hash: String,
    pub outcome: RepairOutcome,
    /// Why the old script was wrong (the strong model's line).
    pub why: String,
    /// Where the old script went (relative to the repository root).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
}

/// Per check (`<scenario>/<check>`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckRepairs {
    /// The definition the counts are for (a new definition starts over).
    pub def_hash: String,
    /// One entry per watch that re-ran this check's script since its first
    /// rebuild, oldest first: `true` = the script was rebuilt in that watch.
    #[serde(default)]
    pub runs: Vec<bool>,
    #[serde(default)]
    pub log: Vec<RepairLog>,
}

/// `.kantoku/watch/repairs.json`.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct RepairMemory {
    #[serde(default)]
    pub checks: BTreeMap<String, CheckRepairs>,
    #[serde(skip)]
    dirty: bool,
}

pub fn memory_path(state_dir: &Path) -> PathBuf {
    state_dir.join("watch").join("repairs.json")
}

pub fn key(sid: &str, cid: &str) -> String {
    format!("{sid}/{cid}")
}

impl RepairMemory {
    pub fn load(state_dir: &Path) -> Self {
        std::fs::read_to_string(memory_path(state_dir))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    /// Write back when something changed.
    pub fn save(&self, state_dir: &Path) -> std::io::Result<()> {
        if !self.dirty {
            return Ok(());
        }
        let path = memory_path(state_dir);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, serde_json::to_string_pretty(self).unwrap_or_default() + "\n")
    }

    /// The check's script is re-run in this watch (call once per watch).
    pub fn observe(&mut self, key: &str, def_hash: &str, window: u32) {
        let Some(e) = self.checks.get_mut(key) else { return };
        if e.def_hash != def_hash {
            e.def_hash = def_hash.to_string();
            e.runs.clear();
        }
        e.runs.push(false);
        let keep = window.max(1) as usize;
        if e.runs.len() > keep {
            let cut = e.runs.len() - keep;
            e.runs.drain(..cut);
        }
        self.dirty = true;
    }

    /// Rebuilds of this definition in the recent watches (this one included).
    pub fn recent(&self, key: &str, def_hash: &str) -> u32 {
        self.checks
            .get(key)
            .filter(|e| e.def_hash == def_hash)
            .map(|e| e.runs.iter().filter(|r| **r).count() as u32)
            .unwrap_or(0)
    }

    /// May the script be rebuilt in this watch?
    pub fn allowed(&self, key: &str, def_hash: &str, limit: u32) -> bool {
        self.recent(key, def_hash) + 1 < limit.max(1)
    }

    /// Remember an attempt (and, for [`RepairOutcome::Replaced`], count it).
    pub fn remember(&mut self, key: &str, entry: RepairLog) {
        let e = self.checks.entry(key.to_string()).or_default();
        if e.def_hash != entry.def_hash {
            e.def_hash = entry.def_hash.clone();
            e.runs.clear();
        }
        if entry.outcome == RepairOutcome::Replaced {
            match e.runs.last_mut() {
                Some(last) if !*last => *last = true,
                _ => e.runs.push(true),
            }
        }
        e.log.push(entry);
        if e.log.len() > LOG_KEEP {
            let cut = e.log.len() - LOG_KEEP;
            e.log.drain(..cut);
        }
        self.dirty = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log(outcome: RepairOutcome) -> RepairLog {
        RepairLog { at: "t".into(), def_hash: "h".into(), outcome, why: "w".into(), previous: None, actor: None }
    }

    #[test]
    fn one_rebuild_per_window_for_the_same_definition() {
        let mut m = RepairMemory::default();
        let k = key("s", "c");
        // First watch: nothing remembered yet, a rebuild is allowed.
        m.observe(&k, "h", 3);
        assert!(m.allowed(&k, "h", 2));
        m.remember(&k, log(RepairOutcome::Replaced));
        assert_eq!(m.recent(&k, "h"), 1);
        // The next two watches still see that rebuild.
        m.observe(&k, "h", 3);
        assert!(!m.allowed(&k, "h", 2));
        m.observe(&k, "h", 3);
        assert!(!m.allowed(&k, "h", 2));
        // Three watches later it has left the window.
        m.observe(&k, "h", 3);
        assert!(m.allowed(&k, "h", 2));
        // A failed rewrite is logged but not counted.
        m.remember(&k, log(RepairOutcome::RewriteFailed));
        assert_eq!(m.recent(&k, "h"), 0);
        assert_eq!(m.checks[&k].log.len(), 2);
        // A new definition starts over.
        m.remember(&k, log(RepairOutcome::Replaced));
        m.observe(&k, "h2", 3);
        assert!(m.allowed(&k, "h2", 2));
    }
}

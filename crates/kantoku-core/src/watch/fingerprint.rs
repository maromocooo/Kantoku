//! Lightweight "did the product code change?" fingerprint of a repository.
//!
//! Ported from Daihon's `watcher::drift::compute_worktree_fingerprint`: the
//! hash covers `git rev-parse HEAD` plus every dirty path from
//! `git status --porcelain` (with its size and mtime), so a commit or an
//! uncommitted edit both change it. Harness state, agent instruction files and
//! build output are ignored so the watcher's own write-backs never look like
//! code edits:
//!
//! * v2 script: only its `state/` (`daihon/state/` by default) is ignored —
//!   editing the script's content (steps, expectations) does count, so the
//!   watch runs again;
//! * v1 script: the whole scenario directory (`scenarios/`), because the
//!   watch writes its results into those files.
//!
//! Non-Git directories fall back to a shallow (2-level) file scan.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

/// Top-level directories (relative to the repository root) that never count
/// as product code.
pub const IGNORED_DIRS: &[&str] = &[
    ".kantoku",
    ".daihon",
    ".agents",
    ".claude",
    ".git",
    "target",
    "node_modules",
];

/// Single files (relative to the repository root) that never count as
/// product code.
pub const IGNORED_FILES: &[&str] = &[".daihon.toml", "AGENTS.md", "CLAUDE.md", "GEMINI.md", ".gitignore"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fingerprint {
    pub git_head: Option<String>,
    pub value: String,
}

/// Compute the fingerprint of `root`. `state_dir` (when inside `root`) is
/// ignored as well, in addition to [`IGNORED_DIRS`] / [`IGNORED_FILES`].
pub fn compute(root: &Path, state_dir: Option<&Path>) -> Fingerprint {
    let git_head = run_git(root, &["rev-parse", "HEAD"]);
    // Porcelain paths are relative to the work-tree top; `--show-prefix` is
    // where `root` sits inside it (empty at the top), and the `.` pathspec
    // limits the listing to `root`'s subtree.
    let prefix = run_git(root, &["rev-parse", "--show-prefix"]).unwrap_or_default();
    let porcelain = run_git(root, &["status", "--porcelain", "--untracked-files=all", "--", "."]);
    let state_rel = state_dir.and_then(|p| p.strip_prefix(root).ok());
    let script_ignored = script_ignored_dirs(root);
    let is_ignored = |rel: &Path, state_rel: Option<&Path>| {
        is_ignored(rel, state_rel) || script_ignored.iter().any(|d| rel.starts_with(d))
    };

    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    if let Some(head) = &git_head {
        fnv1a_update(&mut hash, b"HEAD:");
        fnv1a_update(&mut hash, head.as_bytes());
    }
    if let Some(status_text) = &porcelain {
        let mut lines: Vec<&str> = status_text.lines().collect();
        lines.sort_unstable();
        for line in lines {
            if line.len() < 4 {
                continue;
            }
            let top_rel = Path::new(line[3..].trim());
            let rel = top_rel.strip_prefix(prefix.trim()).unwrap_or(top_rel);
            if is_ignored(rel, state_rel) {
                continue;
            }
            fnv1a_update(&mut hash, line.as_bytes());
            fnv1a_update(&mut hash, b"|");
            hash_file_stat(&mut hash, &root.join(rel));
        }
    } else {
        let mut entries = BTreeSet::new();
        collect_shallow_files(root, root, 0, &|rel: &Path| is_ignored(rel, state_rel), &mut entries);
        for rel in entries {
            fnv1a_update(&mut hash, rel.to_string_lossy().as_bytes());
            fnv1a_update(&mut hash, b"|");
            hash_file_stat(&mut hash, &root.join(&rel));
        }
    }
    Fingerprint {
        git_head,
        value: format!("{hash:016x}"),
    }
}

/// True when `rel` (relative to the repository root) is harness state or
/// otherwise excluded from the fingerprint.
pub fn is_ignored(rel: &Path, state_rel: Option<&Path>) -> bool {
    if state_rel.is_some_and(|st| !st.as_os_str().is_empty() && rel.starts_with(st)) {
        return true;
    }
    IGNORED_DIRS.iter().any(|d| rel.starts_with(d)) || IGNORED_FILES.iter().any(|f| rel == Path::new(f))
}

fn run_git(root: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(root)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

/// Directories of the Daihon script that the watch itself writes to: the
/// v2 `state/`, or the whole v1 scenario directory (results are written into
/// the scenario files). Without a script, the v1 default `scenarios/`.
pub fn script_ignored_dirs(root: &Path) -> Vec<PathBuf> {
    let src = daihon_core::FsSource::new(root);
    let cfg = daihon_core::CoreConfig::load(&src);
    let dir = match daihon_core::detect(&src, &cfg) {
        daihon_core::Detected::V2 { dir } => Path::new(&dir).join("state"),
        daihon_core::Detected::V1 { dir } => PathBuf::from(dir),
        daihon_core::Detected::None => PathBuf::from(cfg.scenarios_dir),
    };
    let dir: PathBuf = dir.components().filter(|c| !matches!(c, std::path::Component::CurDir)).collect();
    if dir.as_os_str().is_empty() {
        // A v1 script at the root itself: nothing sensible to ignore.
        return Vec::new();
    }
    vec![dir]
}

fn collect_shallow_files(
    root: &Path,
    dir: &Path,
    depth: usize,
    ignored: &dyn Fn(&Path) -> bool,
    out: &mut BTreeSet<PathBuf>,
) {
    if depth > 2 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        if ignored(rel) {
            continue;
        }
        if path.is_dir() {
            collect_shallow_files(root, &path, depth + 1, ignored, out);
        } else if path.is_file() {
            out.insert(rel.to_path_buf());
        }
    }
}

fn hash_file_stat(hash: &mut u64, path: &Path) {
    if let Ok(meta) = fs::metadata(path) {
        fnv1a_update(hash, &meta.len().to_le_bytes());
        if let Ok(Ok(dur)) = meta.modified().map(|m| m.duration_since(UNIX_EPOCH)) {
            fnv1a_update(hash, &dur.as_nanos().to_le_bytes());
        }
    }
}

fn fnv1a_update(hash: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *hash ^= u64::from(b);
        *hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn ignores_harness_state_and_agent_files() {
        assert!(is_ignored(Path::new(".kantoku/watch/state.json"), None));
        assert!(is_ignored(Path::new("CLAUDE.md"), None));
        assert!(is_ignored(Path::new("custom-state/x"), Some(Path::new("custom-state"))));
        assert!(!is_ignored(Path::new("src/main.rs"), None));
        // `.github` is not `.git` (component-wise comparison).
        assert!(!is_ignored(Path::new(".github/workflows/ci.yml"), None));
    }

    /// Make `root` its own Git work tree so the result does not depend on
    /// whether the temp dir happens to sit inside another repository.
    pub(crate) fn git_init(root: &Path) {
        let ok = Command::new("git")
            .args(["init", "-q"])
            .current_dir(root)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        assert!(ok, "git init failed in {}", root.display());
    }

    #[test]
    fn fingerprint_changes_with_code_but_not_with_harness_state() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git_init(root);
        fs::write(root.join("main.rs"), "fn main() {}").unwrap();
        let state = root.join(".kantoku");
        let a = compute(root, Some(&state));
        fs::create_dir_all(&state).unwrap();
        fs::write(state.join("state.json"), "{}").unwrap();
        fs::create_dir_all(root.join("scenarios")).unwrap();
        fs::write(root.join("scenarios/p0.md"), "status: passed").unwrap();
        let b = compute(root, Some(&state));
        assert_eq!(a.value, b.value, "harness state must not change the fingerprint");
        fs::write(root.join("main.rs"), "fn main() { println!(\"hi\"); }").unwrap();
        let c = compute(root, Some(&state));
        assert_ne!(b.value, c.value, "a code edit changes the fingerprint");
    }

    #[test]
    fn subdirectory_roots_only_see_their_own_subtree() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path();
        git_init(top);
        let sub = top.join("app");
        fs::create_dir_all(sub.join(".kantoku")).unwrap();
        fs::write(sub.join("lib.rs"), "x").unwrap();
        let a = compute(&sub, Some(&sub.join(".kantoku")));
        fs::write(top.join("elsewhere.rs"), "y").unwrap();
        fs::write(sub.join(".kantoku/state.json"), "{}").unwrap();
        let b = compute(&sub, Some(&sub.join(".kantoku")));
        assert_eq!(a.value, b.value, "changes outside the root and in its state dir are ignored");
        fs::write(sub.join("lib.rs"), "xx").unwrap();
        assert_ne!(b.value, compute(&sub, Some(&sub.join(".kantoku"))).value);
    }
}

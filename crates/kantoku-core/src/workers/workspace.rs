//! Workspace snapshots used to compute which files a single worker run
//! changed. Git repositories use `git status --porcelain`; other directories
//! are walked. In both cases file contents are hashed, so a run that touches a
//! file that was already dirty is still detected, and a file that stays dirty
//! but unchanged is not attributed to the run.

use std::collections::hash_map::DefaultHasher;
use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::process::Command;

use crate::memory::{ChangedFile, FileChange};

/// Paths never attributed to a worker (harness / orchestrator state).
pub const IGNORED_PREFIXES: &[&str] = &[".git/", ".daihon/", ".kantoku/", "node_modules/", "target/"];
const MAX_WALK_FILES: usize = 20_000;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    /// `Some(hash)` when the file exists.
    hash: Option<u64>,
    /// Porcelain status (`??`, ` M`, `A `, ` D`, ...) or `walk`.
    status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorkspaceSnapshot {
    entries: BTreeMap<String, Entry>,
    git: bool,
}

impl WorkspaceSnapshot {
    pub fn is_git(&self) -> bool {
        self.git
    }

    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.entries.keys().map(String::as_str)
    }
}

fn ignored(path: &str) -> bool {
    IGNORED_PREFIXES.iter().any(|p| path.starts_with(p) || path == p.trim_end_matches('/'))
}

fn hash_file(path: &Path) -> Option<u64> {
    let bytes = std::fs::read(path).ok()?;
    let mut h = DefaultHasher::new();
    bytes.hash(&mut h);
    Some(h.finish())
}

pub fn is_git_repo(dir: &Path) -> bool {
    let path = crate::process::runtime_path();
    let git = crate::process::resolve_program("git", path);
    Command::new(git)
        .env("PATH", path)
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--is-inside-work-tree"])
        .output()
        .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "true")
        .unwrap_or(false)
}

fn git_status(dir: &Path) -> Option<Vec<(String, String)>> {
    let path = crate::process::runtime_path();
    let git = crate::process::resolve_program("git", path);
    let out = Command::new(git)
        .env("PATH", path)
        .arg("-C")
        .arg(dir)
        .args(["status", "--porcelain=v1", "-z", "--untracked-files=all"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut items = Vec::new();
    let mut parts = text.split('\0').filter(|s| !s.is_empty());
    while let Some(rec) = parts.next() {
        if rec.len() < 4 {
            continue;
        }
        let status = rec[..2].to_string();
        let path = rec[3..].to_string();
        if status.starts_with('R') || status.starts_with('C') {
            // `-z` puts the original path in the next record.
            let _orig = parts.next();
        }
        items.push((status, path));
    }
    Some(items)
}

fn walk(dir: &Path, rel: &str, out: &mut BTreeMap<String, Entry>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for entry in rd.flatten() {
        if out.len() >= MAX_WALK_FILES {
            return;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_dir() {
            if !ignored(&format!("{path}/")) {
                walk(&entry.path(), &path, out);
            }
        } else if !ignored(&path) {
            out.insert(
                path,
                Entry {
                    hash: hash_file(&entry.path()),
                    status: "walk".into(),
                },
            );
        }
    }
}

/// Nesting limit for git submodules / nested repositories.
const MAX_SUBMODULE_DEPTH: usize = 8;

/// Dirty files of the git repository `dir` (paths prefixed with `prefix`).
/// A dirty entry that is itself a git repository (a submodule, or a nested
/// repository) is expanded into the dirty files inside it, so a run that
/// edits a file in a submodule is attributed that file, not just the
/// submodule's folder (`git status` of the parent shows only ` M tool`).
fn git_entries(dir: &Path, prefix: &str, depth: usize, out: &mut BTreeMap<String, Entry>) -> Option<()> {
    let items = git_status(dir)?;
    for (status, p) in items {
        let rel = p.trim_end_matches('/');
        let full = format!("{prefix}{rel}");
        if ignored(&full) || ignored(rel) {
            continue;
        }
        let path = dir.join(rel);
        if depth < MAX_SUBMODULE_DEPTH && path.is_dir() && path.join(".git").exists() {
            let before = out.len();
            if git_entries(&path, &format!("{full}/"), depth + 1, out).is_some() && out.len() > before {
                continue;
            }
            // Only the recorded commit moved (or the inner status failed): keep the folder entry.
        }
        let hash = hash_file(&path);
        out.insert(full, Entry { hash, status });
    }
    Some(())
}

/// Capture the current state of `dir`.
pub fn capture(dir: &Path) -> WorkspaceSnapshot {
    if is_git_repo(dir) {
        let mut entries = BTreeMap::new();
        if git_entries(dir, "", 0, &mut entries).is_some() {
            return WorkspaceSnapshot { entries, git: true };
        }
    }
    let mut entries = BTreeMap::new();
    walk(dir, "", &mut entries);
    WorkspaceSnapshot { entries, git: false }
}

/// Files changed between two snapshots of the same directory.
pub fn diff(before: &WorkspaceSnapshot, after: &WorkspaceSnapshot, dir: &Path) -> Vec<ChangedFile> {
    let mut out = Vec::new();
    for (path, a) in &after.entries {
        match before.entries.get(path) {
            Some(b) if b.hash == a.hash => {}
            Some(b) => out.push(ChangedFile {
                path: path.clone(),
                change: match (b.hash, a.hash) {
                    (None, Some(_)) => FileChange::Added,
                    (_, None) => FileChange::Deleted,
                    _ => FileChange::Modified,
                },
            }),
            None => out.push(ChangedFile {
                path: path.clone(),
                change: if a.hash.is_none() || a.status.contains('D') {
                    FileChange::Deleted
                } else if !after.git || a.status == "??" || a.status.starts_with('A') {
                    FileChange::Added
                } else {
                    FileChange::Modified
                },
            }),
        }
    }
    for (path, b) in &before.entries {
        if after.entries.contains_key(path) {
            continue;
        }
        // Dropped out of the dirty set (git) or vanished (walk).
        let exists = dir.join(path).is_file();
        if exists && !after.git {
            continue;
        }
        let change = if exists {
            FileChange::Modified // reverted to HEAD
        } else if b.hash.is_none() {
            continue; // was already deleted
        } else {
            FileChange::Deleted
        };
        out.push(ChangedFile {
            path: path.clone(),
            change,
        });
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

/// Simple glob: `*` (within a segment), `**` (any depth), `?`. A pattern
/// ending in `/` matches everything below that directory.
pub fn glob_match(pattern: &str, path: &str) -> bool {
    let pattern = pattern.trim().trim_start_matches("./");
    if pattern.is_empty() {
        return false;
    }
    if let Some(dir) = pattern.strip_suffix('/') {
        return path == dir || path.starts_with(&format!("{dir}/"));
    }
    let p: Vec<char> = pattern.chars().collect();
    let s: Vec<char> = path.chars().collect();
    glob_rec(&p, &s)
}

fn glob_rec(p: &[char], s: &[char]) -> bool {
    match p.first() {
        None => s.is_empty(),
        Some('*') if p.get(1) == Some(&'*') => {
            let rest = if p.get(2) == Some(&'/') { &p[3..] } else { &p[2..] };
            (0..=s.len()).any(|i| glob_rec(rest, &s[i..]))
        }
        Some('*') => {
            let mut i = 0;
            loop {
                if glob_rec(&p[1..], &s[i..]) {
                    return true;
                }
                if i >= s.len() || s[i] == '/' {
                    return false;
                }
                i += 1;
            }
        }
        Some('?') => !s.is_empty() && s[0] != '/' && glob_rec(&p[1..], &s[1..]),
        Some(c) => !s.is_empty() && s[0] == *c && glob_rec(&p[1..], &s[1..]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_patterns() {
        assert!(glob_match("src/**", "src/a/b.rs"));
        assert!(glob_match("**/*.md", "docs/x/y.md"));
        assert!(glob_match("**/*.md", "README.md"));
        assert!(glob_match("*.sh", "greet.sh"));
        assert!(!glob_match("*.sh", "bin/greet.sh"));
        assert!(glob_match("docs/", "docs/design.md"));
        assert!(glob_match("README.md", "README.md"));
        assert!(!glob_match("README.md", "README.mdx"));
        assert!(glob_match("tests/test_?.sh", "tests/test_a.sh"));
    }

    #[test]
    fn walk_diff_detects_add_modify_delete() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("keep.txt"), "1").unwrap();
        std::fs::write(dir.path().join("mod.txt"), "1").unwrap();
        std::fs::write(dir.path().join("del.txt"), "1").unwrap();
        std::fs::create_dir_all(dir.path().join(".daihon")).unwrap();
        let before = capture(dir.path());
        assert!(!before.is_git());
        std::fs::write(dir.path().join("mod.txt"), "2").unwrap();
        std::fs::remove_file(dir.path().join("del.txt")).unwrap();
        std::fs::write(dir.path().join("new.txt"), "n").unwrap();
        std::fs::write(dir.path().join(".daihon/state.json"), "{}").unwrap();
        let after = capture(dir.path());
        let d = diff(&before, &after, dir.path());
        let got: Vec<_> = d.iter().map(|c| (c.path.as_str(), c.change)).collect();
        assert_eq!(
            got,
            [
                ("del.txt", FileChange::Deleted),
                ("mod.txt", FileChange::Modified),
                ("new.txt", FileChange::Added)
            ]
        );
    }

    #[test]
    fn git_diff_attributes_only_this_runs_changes() {
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let ok = Command::new("git").arg("-C").arg(dir.path()).args(args).output().unwrap();
            assert!(ok.status.success(), "{:?}", String::from_utf8_lossy(&ok.stderr));
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        std::fs::write(dir.path().join("a.txt"), "1").unwrap();
        std::fs::write(dir.path().join("b.txt"), "1").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "init"]);
        std::fs::write(dir.path().join("a.txt"), "dirty before").unwrap();
        let before = capture(dir.path());
        assert!(before.is_git());
        std::fs::write(dir.path().join("b.txt"), "2").unwrap();
        std::fs::write(dir.path().join("c.txt"), "new").unwrap();
        let after = capture(dir.path());
        let d = diff(&before, &after, dir.path());
        let got: Vec<_> = d.iter().map(|c| (c.path.as_str(), c.change)).collect();
        assert_eq!(got, [("b.txt", FileChange::Modified), ("c.txt", FileChange::Added)]);
    }

    #[test]
    fn git_diff_sees_files_inside_a_submodule() {
        let base = tempfile::tempdir().unwrap();
        let tool = base.path().join("tool-src");
        let repo = base.path().join("repo");
        std::fs::create_dir_all(tool.join("examples")).unwrap();
        std::fs::create_dir_all(&repo).unwrap();
        let git = |dir: &Path, args: &[&str]| {
            let ok = Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(["-c", "user.email=t@example.com", "-c", "user.name=t", "-c", "protocol.file.allow=always"])
                .args(args)
                .output()
                .unwrap();
            assert!(ok.status.success(), "{:?}", String::from_utf8_lossy(&ok.stderr));
        };
        std::fs::write(tool.join("examples/sample-cli"), "#!/bin/sh\n").unwrap();
        git(&tool, &["init", "-q"]);
        git(&tool, &["add", "-A"]);
        git(&tool, &["commit", "-qm", "base"]);
        git(&repo, &["init", "-q"]);
        git(&repo, &["submodule", "add", "-q", tool.to_str().unwrap(), "tool"]);
        git(&repo, &["commit", "-qm", "base"]);
        let before = capture(&repo);
        assert!(before.paths().next().is_none(), "clean: {:?}", before.paths().collect::<Vec<_>>());
        std::fs::write(repo.join("tool/examples/sample-cli"), "#!/bin/sh\n# added\n").unwrap();
        std::fs::write(repo.join("tool/examples/new.txt"), "n").unwrap();
        let after = capture(&repo);
        let d = diff(&before, &after, &repo);
        let got: Vec<_> = d.iter().map(|c| (c.path.as_str(), c.change)).collect();
        assert_eq!(
            got,
            [("tool/examples/new.txt", FileChange::Added), ("tool/examples/sample-cli", FileChange::Modified)]
        );
    }
}

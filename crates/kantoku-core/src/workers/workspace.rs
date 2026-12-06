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
    /// HEAD of every git repository in the snapshot: the root (`""`) and each
    /// checked-out submodule (`"tool/"`, nested ones too). Used by [`diff`] to
    /// see changes the run committed (a committed file is clean before and
    /// after, so the dirty sets alone miss it).
    heads: BTreeMap<String, String>,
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

fn git_out(dir: &Path, args: &[&str]) -> Option<String> {
    let path = crate::process::runtime_path();
    let git = crate::process::resolve_program("git", path);
    let out = Command::new(git)
        .env("PATH", path)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn git_status(dir: &Path) -> Option<Vec<(String, String)>> {
    let text = git_out(dir, &["status", "--porcelain=v1", "-z", "--untracked-files=all"])?;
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

/// HEAD of the git repository `dir` (key `prefix`) and of every checked-out
/// submodule below it (gitlinks, mode 160000, whose folder is a repository).
fn git_heads(dir: &Path, prefix: &str, depth: usize, out: &mut BTreeMap<String, String>) {
    let Some(head) = git_out(dir, &["rev-parse", "--verify", "-q", "HEAD"]) else { return };
    let head = head.trim();
    if head.is_empty() {
        return;
    }
    out.insert(prefix.to_string(), head.to_string());
    if depth >= MAX_SUBMODULE_DEPTH {
        return;
    }
    let Some(listing) = git_out(dir, &["ls-files", "-s", "-z"]) else { return };
    for rec in listing.split('\0').filter(|r| r.starts_with("160000 ")) {
        let Some((_, p)) = rec.split_once('\t') else { continue };
        let sub = dir.join(p);
        if sub.join(".git").exists() {
            git_heads(&sub, &format!("{prefix}{p}/"), depth + 1, out);
        }
    }
}

/// Tracked files of the repository `dir` whose working-tree content differs
/// from the commit `head` (status letter and path relative to `dir`).
/// Submodules are left to their own entry in [`WorkspaceSnapshot::heads`].
fn changed_since_head(dir: &Path, head: &str) -> Option<Vec<(char, String)>> {
    let text = git_out(dir, &["diff", "--name-status", "-z", "--no-renames", "--ignore-submodules=all", head, "--"])?;
    let mut out = Vec::new();
    let mut parts = text.split('\0').filter(|s| !s.is_empty());
    while let (Some(st), Some(p)) = (parts.next(), parts.next()) {
        out.push((st.chars().next().unwrap_or('M'), p.to_string()));
    }
    Some(out)
}

/// Capture the current state of `dir`.
pub fn capture(dir: &Path) -> WorkspaceSnapshot {
    if is_git_repo(dir) {
        let mut entries = BTreeMap::new();
        if git_entries(dir, "", 0, &mut entries).is_some() {
            let mut heads = BTreeMap::new();
            git_heads(dir, "", 0, &mut heads);
            return WorkspaceSnapshot { entries, git: true, heads };
        }
    }
    let mut entries = BTreeMap::new();
    walk(dir, "", &mut entries);
    WorkspaceSnapshot { entries, git: false, heads: BTreeMap::new() }
}

/// Files changed between two snapshots of the same directory.
///
/// For git repositories the result compares the content of each file at the
/// time of `before` (its HEAD plus the uncommitted changes then, for the root
/// and each submodule) with the content now, so a file the run changed and
/// committed is listed too, and a change that was already uncommitted before
/// the run and left as it was is not.
pub fn diff(before: &WorkspaceSnapshot, after: &WorkspaceSnapshot, dir: &Path) -> Vec<ChangedFile> {
    let mut out = Vec::new();
    // Changes committed during the run: tracked files whose content now differs
    // from the HEAD they had before the run (per repository).
    let mut seen_repos: Vec<&str> = Vec::new();
    let mut committed: BTreeMap<String, char> = BTreeMap::new();
    if before.git && after.git {
        for (prefix, head) in &before.heads {
            let repo = dir.join(prefix.trim_end_matches('/'));
            let Some(items) = changed_since_head(&repo, head) else { continue };
            seen_repos.push(prefix.as_str());
            for (st, p) in items {
                let full = format!("{prefix}{p}");
                if !ignored(&full) {
                    committed.insert(full, st);
                }
            }
        }
    }
    // A submodule whose inner files were compared shows up as a folder entry
    // (`tool`) when only its recorded commit moved; the inner files cover it.
    let is_seen_repo = |path: &str| !path.is_empty() && seen_repos.iter().any(|p| p.trim_end_matches('/') == path);
    for (path, a) in &after.entries {
        if is_seen_repo(path) {
            continue;
        }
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
        if after.entries.contains_key(path) || is_seen_repo(path) {
            continue;
        }
        // Dropped out of the dirty set (git) or vanished (walk).
        let exists = dir.join(path).is_file();
        if exists && !after.git {
            continue;
        }
        if exists && b.hash.is_some() && hash_file(&dir.join(path)) == b.hash {
            continue; // committed as it was before the run (not this run's change)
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
    for (path, st) in committed {
        if out.iter().any(|c| c.path == path) || after.entries.contains_key(&path) {
            continue; // already decided from the dirty sets
        }
        let now = hash_file(&dir.join(&path));
        let change = match before.entries.get(&path) {
            // Dirty before the run: compare with its content then.
            Some(b) if b.hash == now => continue,
            Some(b) => match (b.hash, now) {
                (None, Some(_)) => FileChange::Added,
                (_, None) => FileChange::Deleted,
                _ => FileChange::Modified,
            },
            // Clean before the run: its content then was the old HEAD's.
            None => match st {
                'A' => FileChange::Added,
                'D' => FileChange::Deleted,
                _ if now.is_none() => FileChange::Deleted,
                _ => FileChange::Modified,
            },
        };
        out.push(ChangedFile { path, change });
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

    fn git_in(dir: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.email=t@example.com", "-c", "user.name=t", "-c", "protocol.file.allow=always"])
            .args(args)
            .output()
            .unwrap();
        assert!(ok.status.success(), "{:?}", String::from_utf8_lossy(&ok.stderr));
    }

    #[test]
    fn git_diff_sees_files_the_run_committed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git_in(root, &["init", "-q"]);
        for f in ["a.txt", "b.txt", "c.txt", "gone.txt"] {
            std::fs::write(root.join(f), "1").unwrap();
        }
        git_in(root, &["add", "."]);
        git_in(root, &["commit", "-qm", "init"]);
        std::fs::write(root.join("c.txt"), "dirty before").unwrap(); // 人の作業中の変更
        let before = capture(root);
        std::fs::write(root.join("a.txt"), "2").unwrap();
        std::fs::write(root.join("new.txt"), "n").unwrap();
        std::fs::remove_file(root.join("gone.txt")).unwrap();
        git_in(root, &["add", "a.txt", "new.txt", "gone.txt"]);
        git_in(root, &["commit", "-qm", "x"]);
        let after = capture(root);
        let got: Vec<_> = diff(&before, &after, root).into_iter().map(|c| (c.path, c.change)).collect();
        assert_eq!(
            got,
            [
                ("a.txt".to_string(), FileChange::Modified),
                ("gone.txt".to_string(), FileChange::Deleted),
                ("new.txt".to_string(), FileChange::Added)
            ],
            "commit した変更は出て、前からの c.txt は出ない"
        );
        // 前からの変更を、そのまま commit しただけなら数えない。中身を変えて commit すれば数える。
        let before = capture(root);
        git_in(root, &["commit", "-qam", "y"]);
        assert!(diff(&before, &capture(root), root).is_empty());
        std::fs::write(root.join("b.txt"), "dirty").unwrap();
        let before = capture(root);
        std::fs::write(root.join("b.txt"), "dirty and more").unwrap();
        git_in(root, &["commit", "-qam", "z"]);
        let got: Vec<_> = diff(&before, &capture(root), root).into_iter().map(|c| (c.path, c.change)).collect();
        assert_eq!(got, [("b.txt".to_string(), FileChange::Modified)]);
    }

    #[test]
    fn git_diff_sees_files_committed_inside_a_submodule() {
        let base = tempfile::tempdir().unwrap();
        let tool = base.path().join("tool-src");
        let repo = base.path().join("repo");
        std::fs::create_dir_all(tool.join("examples")).unwrap();
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(tool.join("examples/sample.txt"), "base\n").unwrap();
        git_in(&tool, &["init", "-q"]);
        git_in(&tool, &["add", "-A"]);
        git_in(&tool, &["commit", "-qm", "base"]);
        git_in(&repo, &["init", "-q"]);
        git_in(&repo, &["submodule", "add", "-q", tool.to_str().unwrap(), "tool"]);
        git_in(&repo, &["commit", "-qm", "base"]);
        let before = capture(&repo);
        std::fs::write(repo.join("tool/examples/sample.txt"), "base\nmore\n").unwrap();
        git_in(&repo.join("tool"), &["commit", "-qam", "x"]);
        let after = capture(&repo);
        let got: Vec<_> = diff(&before, &after, &repo).into_iter().map(|c| (c.path, c.change)).collect();
        assert_eq!(got, [("tool/examples/sample.txt".to_string(), FileChange::Modified)]);
    }
}

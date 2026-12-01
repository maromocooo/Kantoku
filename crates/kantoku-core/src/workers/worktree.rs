//! Isolated `git worktree` workspaces for parallel part development.
//!
//! Each independent part runs inside `<root>/.kantoku/worktrees/<plan>/<part>`
//! on its own temporary branch so parallel agents never clobber each other's
//! files or tests. After a part passes its unit tests (and optional user
//! review), its branch is merged back into `<root>` sequentially and the
//! temporary worktree/branch are cleaned up.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use super::workspace::is_git_repo;

/// An isolated git worktree (or direct fallback when `root` is not a git repo).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartWorktree {
    pub path: PathBuf,
    pub branch: String,
    pub base_commit: String,
    pub isolated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeOutcome {
    Merged { commit: Option<String> },
    Conflict { files: Vec<String>, detail: String },
    NoChanges,
}

fn git_cmd() -> Command {
    let path = crate::process::runtime_path();
    let git = crate::process::resolve_program("git", path);
    let mut cmd = Command::new(git);
    cmd.env("PATH", path);
    cmd
}

fn git_out(dir: &Path, args: &[&str]) -> Result<Output, String> {
    git_cmd()
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map_err(|e| format!("failed to invoke git {:?}: {e}", args))
}

fn git_stdout(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = git_out(dir, args)?;
    if !out.status.success() {
        return Err(format!(
            "git {:?} failed (exit {:?}): {}",
            args,
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn has_git_identity(dir: &Path) -> bool {
    let name = git_stdout(dir, &["config", "user.name"]).ok().filter(|s| !s.is_empty());
    let email = git_stdout(dir, &["config", "user.email"]).ok().filter(|s| !s.is_empty());
    name.is_some() && email.is_some()
}

fn git_commit_cmd(dir: &Path, args: &[&str]) -> Result<Output, String> {
    let mut cmd = git_cmd();
    cmd.arg("-C").arg(dir);
    if !has_git_identity(dir) {
        cmd.args(["-c", "user.name=Kantoku", "-c", "user.email=kantoku@local"]);
    }
    cmd.args(args)
        .output()
        .map_err(|e| format!("failed to invoke git commit {:?}: {e}", args))
}

/// Result of preparing `root` for isolated parallel `git worktree` execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorktreeBootstrap {
    /// Repository already had a Git history (`HEAD`); untouched.
    AlreadyReady,
    /// Ran `git init` and created a safe initial commit so parallel worktrees work immediately.
    InitializedRepo,
    /// Repository existed with an unborn `HEAD`; created an empty initial commit.
    CreatedInitialCommit,
}

/// True when `root` is a git work tree with at least one commit (`HEAD`).
pub fn is_worktree_supported(root: &Path) -> bool {
    is_git_repo(root) && git_stdout(root, &["rev-parse", "--verify", "HEAD"]).is_ok()
}

/// Ensure `root` can create isolated `git worktree`s for parallel part development.
///
/// - If `root` already has a Git repo and `HEAD`, does nothing.
/// - If `root` is not a Git repo yet, runs `git init -b main` (falling back to
///   `git init`), adds `.kantoku/` to `.git/info/exclude`, stages only safe
///   Daihon starter files (`.gitignore`, `.daihon.toml`, `scenarios/`) if
///   present, and creates an initial commit (`--allow-empty`).
/// - If `root` is an empty Git repo with an unborn `HEAD`, creates an empty
///   initial commit (`--only --allow-empty`) without touching staged/untracked
///   user files.
pub fn ensure_worktree_ready(root: &Path) -> Result<WorktreeBootstrap, String> {
    if !root.is_dir() {
        return Err(format!("作業ディレクトリが存在しません: {}", root.display()));
    }
    if is_worktree_supported(root) {
        ensure_git_exclude(root);
        return Ok(WorktreeBootstrap::AlreadyReady);
    }

    let was_repo = is_git_repo(root);
    if !was_repo {
        let init = git_out(root, &["init", "-b", "main"])?;
        if !init.status.success() {
            let fallback = git_out(root, &["init"])?;
            if !fallback.status.success() {
                return Err(format!(
                    "git init に失敗しました: {}",
                    String::from_utf8_lossy(&fallback.stderr).trim()
                ));
            }
        }
    }

    ensure_git_exclude(root);

    if !was_repo {
        // Stage only Kantoku/Daihon starter metadata if present (never arbitrary user files or secrets).
        let mut starter_paths: Vec<&str> = Vec::new();
        for rel in [".gitignore", ".daihon.toml", "scenarios"] {
            if root.join(rel).exists() {
                starter_paths.push(rel);
            }
        }
        if !starter_paths.is_empty() {
            let mut add_args = vec!["add", "--"];
            add_args.extend(starter_paths);
            let _ = git_out(root, &add_args);
        }
        let commit = git_commit_cmd(
            root,
            &[
                "commit",
                "--allow-empty",
                "-m",
                "chore: initial commit for Kantoku parallel worktrees",
            ],
        )?;
        if !commit.status.success() {
            return Err(format!(
                "初回コミットの作成に失敗しました: {} {}",
                String::from_utf8_lossy(&commit.stdout).trim(),
                String::from_utf8_lossy(&commit.stderr).trim()
            ));
        }
        return Ok(WorktreeBootstrap::InitializedRepo);
    }

    // Existing repo with unborn HEAD: create an empty root commit without sweeping user index/files.
    let commit = git_commit_cmd(
        root,
        &[
            "commit",
            "--only",
            "--allow-empty",
            "-m",
            "chore: initial commit for Kantoku parallel worktrees",
        ],
    )?;
    if !commit.status.success() {
        return Err(format!(
            "初回コミットの作成に失敗しました: {} {}",
            String::from_utf8_lossy(&commit.stdout).trim(),
            String::from_utf8_lossy(&commit.stderr).trim()
        ));
    }
    Ok(WorktreeBootstrap::CreatedInitialCommit)
}

/// Sanitize a part key into a safe git branch / directory segment.
pub fn sanitize_part_key(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "part".into()
    } else if trimmed.len() > 48 {
        trimmed[..48].trim_end_matches('-').to_string()
    } else {
        trimmed
    }
}

/// Ensure `.kantoku/` is excluded in `.git/info/exclude` (never mutates tracked `.gitignore`).
pub fn ensure_git_exclude(root: &Path) {
    let Ok(common) = git_stdout(root, &["rev-parse", "--git-common-dir"]) else {
        return;
    };
    let git_dir = if Path::new(&common).is_absolute() {
        PathBuf::from(common)
    } else {
        root.join(common)
    };
    let info_dir = git_dir.join("info");
    let _ = std::fs::create_dir_all(&info_dir);
    let exclude = info_dir.join("exclude");
    let existing = std::fs::read_to_string(&exclude).unwrap_or_default();
    if existing.lines().any(|l| l.trim() == ".kantoku/" || l.trim() == ".kantoku") {
        return;
    }
    let mut content = existing;
    if !content.is_empty() && !content.ends_with('\n') {
        content.push('\n');
    }
    content.push_str(".kantoku/\n");
    let _ = std::fs::write(&exclude, content);
}

fn short_id(plan_id: &str) -> String {
    let clean: String = plan_id.chars().filter(|c| c.is_ascii_alphanumeric()).take(8).collect();
    if clean.is_empty() {
        "plan".into()
    } else {
        clean.to_ascii_lowercase()
    }
}

/// Create (or reuse on revision rounds) an isolated git worktree for one part.
/// Falls back cleanly to non-isolated mode when `root` has no git history yet.
pub fn create_part_worktree(root: &Path, plan_id: &str, part_key: &str) -> Result<PartWorktree, String> {
    if !is_worktree_supported(root) {
        return Ok(PartWorktree {
            path: root.to_path_buf(),
            branch: String::new(),
            base_commit: String::new(),
            isolated: false,
        });
    }
    ensure_git_exclude(root);
    let sid = short_id(plan_id);
    let safe_key = sanitize_part_key(part_key);
    let wt_path = root.join(".kantoku").join("worktrees").join(&sid).join(&safe_key);
    let branch = format!("kantoku/part-{sid}-{safe_key}");

    // Reuse existing worktree on revision / retry rounds so incremental edits keep context.
    if wt_path.exists() && wt_path.join(".git").exists() {
        let base_commit = git_stdout(&wt_path, &["merge-base", "HEAD", "HEAD"])
            .or_else(|_| git_stdout(root, &["rev-parse", "HEAD"]))
            .unwrap_or_default();
        return Ok(PartWorktree {
            path: wt_path,
            branch,
            base_commit,
            isolated: true,
        });
    }

    if let Some(parent) = wt_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create worktree parent {}: {e}", parent.display()))?;
    }
    // Remove any stale registration / leftover branch with the same name.
    let _ = git_out(root, &["worktree", "remove", "--force", &wt_path.to_string_lossy()]);
    let _ = git_out(root, &["branch", "-D", &branch]);
    if wt_path.exists() {
        let _ = std::fs::remove_dir_all(&wt_path);
    }

    let base_commit = git_stdout(root, &["rev-parse", "HEAD"])?;
    let out = git_out(
        root,
        &["worktree", "add", "-b", &branch, &wt_path.to_string_lossy(), &base_commit],
    )?;
    if !out.status.success() {
        return Err(format!(
            "git worktree add failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }

    Ok(PartWorktree {
        path: wt_path,
        branch,
        base_commit,
        isolated: true,
    })
}

/// Commit any staged/unstaged/untracked changes inside the part's worktree so
/// `git merge` can integrate them cleanly into the main working tree.
fn commit_worktree_changes(wt: &PartWorktree, part_key: &str) -> Result<bool, String> {
    if !wt.isolated {
        return Ok(false);
    }
    let status = git_stdout(&wt.path, &["status", "--porcelain"])?;
    if status.trim().is_empty() {
        return Ok(false);
    }
    let add = git_out(&wt.path, &["add", "-A"])?;
    if !add.status.success() {
        return Err(format!(
            "git add failed in worktree: {}",
            String::from_utf8_lossy(&add.stderr).trim()
        ));
    }
    let msg = format!("kantoku(part): {part_key}");
    let commit = git_commit_cmd(&wt.path, &["commit", "-m", &msg])?;
    if !commit.status.success() {
        let stderr = String::from_utf8_lossy(&commit.stderr);
        let stdout = String::from_utf8_lossy(&commit.stdout);
        if stdout.contains("nothing to commit") || stderr.contains("nothing to commit") {
            return Ok(false);
        }
        return Err(format!("git commit in worktree failed: {} {}", stdout.trim(), stderr.trim()));
    }
    Ok(true)
}

/// Files the part branch changed since it left `root`'s history
/// (`git diff --name-only <merge-base> <branch>`).
pub fn part_branch_changed_files(root: &Path, branch: &str) -> Result<Vec<String>, String> {
    let base = git_stdout(root, &["merge-base", "HEAD", branch])?;
    let names = git_stdout(root, &["diff", "--name-only", base.trim(), branch])?;
    Ok(names.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect())
}

/// Merge a completed & approved part branch back into `root`.
/// Callers must serialize calls to this function with a mutex so only one part
/// merges into `root` at a time.
///
/// A branch that changes the Daihon script (its content or its `state/`) is
/// refused with an error and left as it is: work agents cannot mark checks
/// ([`crate::orchestrator::script_guard`]).
pub fn merge_part_worktree(root: &Path, wt: &PartWorktree, part_key: &str) -> Result<MergeOutcome, String> {
    if !wt.isolated {
        return Ok(MergeOutcome::Merged { commit: None });
    }
    commit_worktree_changes(wt, part_key)?;
    let ahead = git_stdout(root, &["rev-list", "--count", &format!("HEAD..{}", wt.branch)])
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(1);
    if ahead == 0 {
        return Ok(MergeOutcome::NoChanges);
    }
    let changed = part_branch_changed_files(root, &wt.branch)
        .map_err(|e| format!("パーツ `{part_key}` の変更ファイルを調べられません: {e}"))?;
    crate::orchestrator::script_guard::check_agent_change(root, &changed)
        .map_err(|e| format!("パーツ `{part_key}`: {e}"))?;

    let msg = format!("kantoku: パーツ統合 ({part_key})");
    let merge = git_commit_cmd(root, &["merge", "--no-ff", "--no-edit", "-m", &msg, &wt.branch])?;
    if merge.status.success() {
        let sha = git_stdout(root, &["rev-parse", "HEAD"]).ok();
        return Ok(MergeOutcome::Merged { commit: sha });
    }

    // Check whether this is a genuine 3-way merge conflict (conflict markers present).
    let conflicted: Vec<String> = git_stdout(root, &["diff", "--name-only", "--diff-filter=U"])
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(ToString::to_string)
        .collect();
    if !conflicted.is_empty() {
        let detail = String::from_utf8_lossy(&merge.stdout).trim().to_string();
        return Ok(MergeOutcome::Conflict {
            files: conflicted,
            detail,
        });
    }

    // Otherwise (e.g. root has pre-existing uncommitted files that blocked `git merge`),
    // try applying the part's patch directly with 3-way fallback.
    let diff_out = git_out(root, &["diff", "--binary", &format!("{}..{}", wt.base_commit, wt.branch)])?;
    if diff_out.status.success() && !diff_out.stdout.is_empty() {
        let mut child = git_cmd()
            .arg("-C")
            .arg(root)
            .args(["apply", "--3way"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("failed to spawn git apply: {e}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(&diff_out.stdout);
        }
        let applied = child
            .wait_with_output()
            .map_err(|e| format!("git apply wait failed: {e}"))?;
        if applied.status.success() {
            return Ok(MergeOutcome::Merged { commit: None });
        }
    }

    Err(format!(
        "git merge failed for part `{part_key}`: {} {}",
        String::from_utf8_lossy(&merge.stdout).trim(),
        String::from_utf8_lossy(&merge.stderr).trim()
    ))
}

/// Complete a merge after a conflict-resolution agent has fixed all conflict markers.
pub fn finalize_merge_after_conflict(root: &Path, part_key: &str) -> Result<String, String> {
    let unmerged: Vec<String> = git_stdout(root, &["diff", "--name-only", "--diff-filter=U"])
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(ToString::to_string)
        .collect();
    // Ensure no conflict markers remain in any previously conflicted file before staging.
    let mut still_marked = Vec::new();
    for rel in &unmerged {
        if let Ok(content) = std::fs::read_to_string(root.join(rel)) {
            let has_marker = content.lines().any(|l| {
                l.starts_with("<<<<<<<") || l.starts_with("=======") || l.starts_with(">>>>>>>")
            });
            if has_marker {
                still_marked.push(rel.clone());
            }
        }
    }
    if !still_marked.is_empty() {
        return Err(format!(
            "未解消のコンフリクトマーカーが残っています: {}",
            still_marked.join(", ")
        ));
    }
    let add = git_out(root, &["add", "-A"])?;
    if !add.status.success() {
        return Err(format!(
            "git add failed after conflict resolution: {}",
            String::from_utf8_lossy(&add.stderr).trim()
        ));
    }
    let msg = format!("kantoku: コンフリクト解消してパーツ統合 ({part_key})");
    let commit = git_commit_cmd(root, &["commit", "-m", &msg])?;
    if !commit.status.success() {
        return Err(format!(
            "git commit failed after conflict resolution: {}",
            String::from_utf8_lossy(&commit.stderr).trim()
        ));
    }
    git_stdout(root, &["rev-parse", "HEAD"])
}

pub fn abort_merge(root: &Path) {
    let _ = git_out(root, &["merge", "--abort"]);
}

/// Remove the temporary worktree directory and branch after a part is merged.
pub fn cleanup_part_worktree(root: &Path, wt: &PartWorktree) {
    if !wt.isolated {
        return;
    }
    let _ = git_out(root, &["worktree", "remove", "--force", &wt.path.to_string_lossy()]);
    if wt.path.exists() {
        let _ = std::fs::remove_dir_all(&wt.path);
    }
    if !wt.branch.is_empty() {
        let _ = git_out(root, &["branch", "-D", &wt.branch]);
    }
    // Remove empty `.kantoku/worktrees/<plan>` directory when last part finishes.
    if let Some(parent) = wt.path.parent() {
        let _ = std::fs::remove_dir(parent);
    }
}

/// Build a concise human-readable diff of a part's worktree (tracked diff + new
/// untracked file previews) for the Parts Board review drawer.
pub fn part_worktree_diff(root: &Path, wt_path: Option<&Path>, branch: Option<&str>, max_bytes: usize) -> String {
    let mut out = String::new();
    if let Some(wt) = wt_path.filter(|p| p.exists()) {
        if let Ok(tracked) = git_stdout(wt, &["diff", "HEAD"]) {
            if !tracked.is_empty() {
                out.push_str(&tracked);
                out.push('\n');
            }
        }
        // Include committed-but-not-yet-merged changes if the branch already has commits ahead of root HEAD.
        if let Some(b) = branch.filter(|s| !s.is_empty()) {
            if let Ok(committed) = git_stdout(root, &["diff", &format!("HEAD..{b}")]) {
                if !committed.is_empty() && out.is_empty() {
                    out.push_str(&committed);
                    out.push('\n');
                }
            }
        }
        // Preview newly created untracked files so reviewers can see them before merge.
        if let Ok(untracked) = git_stdout(wt, &["ls-files", "--others", "--exclude-standard"]) {
            for rel in untracked.lines().map(str::trim).filter(|l| !l.is_empty()).take(15) {
                if rel.starts_with(".kantoku/") || rel.starts_with(".daihon/") {
                    continue;
                }
                let full = wt.join(rel);
                if let Ok(text) = std::fs::read_to_string(&full) {
                    out.push_str(&format!("\n+++ new file: {rel}\n"));
                    for line in text.lines().take(80) {
                        out.push('+');
                        out.push_str(line);
                        out.push('\n');
                    }
                    if text.lines().count() > 80 {
                        out.push_str("... (truncated)\n");
                    }
                }
                if out.len() >= max_bytes {
                    break;
                }
            }
        }
    }
    if out.len() > max_bytes {
        let mut end = max_bytes;
        while !out.is_char_boundary(end) && end > 0 {
            end -= 1;
        }
        out.truncate(end);
        out.push_str("\n…（差分が長いため省略しました）");
    }
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn init_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| {
            let out = Command::new("git").arg("-C").arg(dir.path()).args(args).output().unwrap();
            assert!(out.status.success(), "{:?}: {}", args, String::from_utf8_lossy(&out.stderr));
        };
        run(&["init", "-q"]);
        run(&["config", "user.email", "test@example.com"]);
        run(&["config", "user.name", "Test"]);
        std::fs::write(dir.path().join("README.md"), "# base\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-qm", "init"]);
        dir
    }

    #[test]
    fn parallel_worktrees_isolate_and_merge_cleanly() {
        let repo = init_repo();
        let wt_a = create_part_worktree(repo.path(), "plan-12345678", "part-a").unwrap();
        let wt_b = create_part_worktree(repo.path(), "plan-12345678", "part-b").unwrap();
        assert!(wt_a.isolated && wt_b.isolated);
        assert_ne!(wt_a.path, wt_b.path);

        std::fs::write(wt_a.path.join("a.txt"), "hello A\n").unwrap();
        std::fs::write(wt_b.path.join("b.txt"), "hello B\n").unwrap();
        assert!(!wt_a.path.join("b.txt").exists());
        assert!(!wt_b.path.join("a.txt").exists());

        // Diff preview includes newly created untracked file.
        let preview = part_worktree_diff(repo.path(), Some(&wt_a.path), Some(&wt_a.branch), 16_384);
        assert!(preview.contains("a.txt") && preview.contains("hello A"), "{preview}");

        let m_a = merge_part_worktree(repo.path(), &wt_a, "part-a").unwrap();
        assert!(matches!(m_a, MergeOutcome::Merged { commit: Some(_) }));
        cleanup_part_worktree(repo.path(), &wt_a);

        let m_b = merge_part_worktree(repo.path(), &wt_b, "part-b").unwrap();
        assert!(matches!(m_b, MergeOutcome::Merged { commit: Some(_) }));
        cleanup_part_worktree(repo.path(), &wt_b);

        assert_eq!(std::fs::read_to_string(repo.path().join("a.txt")).unwrap(), "hello A\n");
        assert_eq!(std::fs::read_to_string(repo.path().join("b.txt")).unwrap(), "hello B\n");
        assert!(!wt_a.path.exists() && !wt_b.path.exists());
    }

    #[test]
    fn conflicting_edits_return_conflict_and_can_be_finalized() {
        let repo = init_repo();
        let wt_a = create_part_worktree(repo.path(), "plan-conf", "part-a").unwrap();
        let wt_b = create_part_worktree(repo.path(), "plan-conf", "part-b").unwrap();
        std::fs::write(wt_a.path.join("README.md"), "# from A\n").unwrap();
        std::fs::write(wt_b.path.join("README.md"), "# from B\n").unwrap();

        assert!(matches!(
            merge_part_worktree(repo.path(), &wt_a, "part-a").unwrap(),
            MergeOutcome::Merged { .. }
        ));
        cleanup_part_worktree(repo.path(), &wt_a);

        let m_b = merge_part_worktree(repo.path(), &wt_b, "part-b").unwrap();
        match m_b {
            MergeOutcome::Conflict { files, .. } => assert_eq!(files, ["README.md"]),
            other => panic!("expected conflict, got {other:?}"),
        }
        // Resolve the conflict and finalize.
        std::fs::write(repo.path().join("README.md"), "# from A and B\n").unwrap();
        finalize_merge_after_conflict(repo.path(), "part-b").unwrap();
        cleanup_part_worktree(repo.path(), &wt_b);
        assert_eq!(std::fs::read_to_string(repo.path().join("README.md")).unwrap(), "# from A and B\n");
    }

    #[test]
    fn a_part_that_marks_checks_in_the_script_is_not_merged() {
        let repo = init_repo();
        let run = |args: &[&str]| {
            let out = Command::new("git").arg("-C").arg(repo.path()).args(args).output().unwrap();
            assert!(out.status.success(), "{:?}: {}", args, String::from_utf8_lossy(&out.stderr));
        };
        std::fs::create_dir_all(repo.path().join("daihon/state/scenarios")).unwrap();
        std::fs::write(
            repo.path().join("daihon/spec.md"),
            "---\ndaihon: 2\nproject: x\n---\n\n# x\n\n## 目的\nx\n",
        )
        .unwrap();
        run(&["add", "."]);
        run(&["commit", "-qm", "script"]);

        let wt = create_part_worktree(repo.path(), "plan-guard", "part-a").unwrap();
        std::fs::write(wt.path.join("feature.txt"), "done\n").unwrap();
        std::fs::create_dir_all(wt.path.join("daihon/state/scenarios")).unwrap();
        std::fs::write(
            wt.path.join("daihon/state/scenarios/hello.json"),
            "{\"daihon\": 2, \"scenario\": \"hello\"}\n",
        )
        .unwrap();
        let err = merge_part_worktree(repo.path(), &wt, "part-a").unwrap_err();
        assert!(err.contains("agent-cannot-check") && err.contains("daihon/state/scenarios/hello.json"), "{err}");
        assert!(!repo.path().join("feature.txt").exists(), "nothing was integrated");
        assert!(wt.path.join("feature.txt").exists(), "the part's work is left for inspection");

        // A part that leaves the script alone merges as before.
        let ok = create_part_worktree(repo.path(), "plan-guard", "part-b").unwrap();
        std::fs::write(ok.path.join("other.txt"), "x\n").unwrap();
        assert!(matches!(
            merge_part_worktree(repo.path(), &ok, "part-b").unwrap(),
            MergeOutcome::Merged { .. }
        ));
    }

    #[test]
    fn non_git_dir_falls_back_gracefully() {
        let dir = tempfile::tempdir().unwrap();
        let wt = create_part_worktree(dir.path(), "p1", "ui").unwrap();
        assert!(!wt.isolated);
        assert_eq!(wt.path, dir.path());
    }

    #[test]
    fn ensure_worktree_ready_initializes_non_git_dir_and_keeps_secrets_untracked() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".daihon.toml"), "scenarios = \"scenarios\"\n").unwrap();
        std::fs::write(dir.path().join(".env"), "API_SECRET=do_not_commit\n").unwrap();

        assert!(!is_worktree_supported(dir.path()));
        let outcome = ensure_worktree_ready(dir.path()).unwrap();
        assert_eq!(outcome, WorktreeBootstrap::InitializedRepo);
        assert!(is_worktree_supported(dir.path()));

        // Starter file was committed so worktrees see it, while secrets remain untracked.
        let tracked = git_stdout(dir.path(), &["ls-files"]).unwrap();
        assert!(tracked.lines().any(|l| l == ".daihon.toml"), "tracked={tracked}");
        assert!(!tracked.lines().any(|l| l == ".env"), "secret must not be tracked: {tracked}");

        // Parallel isolated worktrees now work immediately.
        let wt = create_part_worktree(dir.path(), "plan-boot", "alpha").unwrap();
        assert!(wt.isolated);
        assert!(wt.path.join(".daihon.toml").is_file());
        cleanup_part_worktree(dir.path(), &wt);
    }

    #[test]
    fn ensure_worktree_ready_handles_unborn_head_without_sweeping_staged_files_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let init = Command::new("git").arg("-C").arg(dir.path()).args(["init", "-q"]).output().unwrap();
        assert!(init.status.success());

        // Stage a user file in the empty repo before Kantoku runs.
        std::fs::write(dir.path().join("user_staged.txt"), "keep staged\n").unwrap();
        let add = Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(["add", "user_staged.txt"])
            .output()
            .unwrap();
        assert!(add.status.success());
        assert!(!is_worktree_supported(dir.path()));

        let outcome = ensure_worktree_ready(dir.path()).unwrap();
        assert_eq!(outcome, WorktreeBootstrap::CreatedInitialCommit);
        assert!(is_worktree_supported(dir.path()));

        // Root commit must be empty — user's staged file must NOT have been swept into HEAD.
        let committed = git_stdout(dir.path(), &["ls-tree", "-r", "--name-only", "HEAD"]).unwrap();
        assert!(committed.trim().is_empty(), "expected empty root commit, got: {committed}");
        let staged_status = git_stdout(dir.path(), &["status", "--porcelain"]).unwrap();
        assert!(
            staged_status.contains("A  user_staged.txt"),
            "user staged file should remain staged: {staged_status}"
        );

        // Calling a second time is a no-op (`AlreadyReady`, commit count unchanged).
        let before = git_stdout(dir.path(), &["rev-list", "--count", "HEAD"]).unwrap();
        assert_eq!(ensure_worktree_ready(dir.path()).unwrap(), WorktreeBootstrap::AlreadyReady);
        let after = git_stdout(dir.path(), &["rev-list", "--count", "HEAD"]).unwrap();
        assert_eq!(before, after);
    }
}

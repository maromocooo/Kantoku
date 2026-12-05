//! 開発役の作業のあいだの git の動き（HEAD・stash・HEAD の reflog）。
//!
//! 修正ループは、開発役の各試行の前と後に、リポジトリのルートの git と、その中のサブモジュールごとに、
//! HEAD の commit・stash の数・HEAD の reflog の件数を控える。前と後で違えば、締めに出す
//! （知らせるだけで、判定は変えず、試行も失格にしない）。

use std::path::Path;

use serde::Serialize;

/// 1 つのリポジトリの、ある時点の git の状態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoState {
    /// ルートは `.`、サブモジュールは親（ルート）からの場所。
    pub repo: String,
    /// HEAD の commit（40 桁）。commit が無ければ空。
    pub head: String,
    pub stash: usize,
    /// HEAD の reflog の行の文（新しい順）。
    pub reflog: Vec<String>,
}

/// 試行の前か後の、ルートとサブモジュールの git の状態。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitSnapshot {
    pub repos: Vec<RepoState>,
}

/// 開発役の作業のあいだに動いたリポジトリ 1 つ分（試行ごと）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GitMove {
    pub attempt: u32,
    pub repo: String,
    pub head_before: String,
    pub head_after: String,
    pub stash_before: usize,
    pub stash_after: usize,
    /// 増えた HEAD の reflog の行の文（古い順）。
    pub reflog: Vec<String>,
}

impl GitMove {
    /// 締めに出す 1 行。
    pub fn render_line(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if self.head_before != self.head_after {
            parts.push(format!("HEAD {} → {}", short(&self.head_before), short(&self.head_after)));
        }
        if self.stash_before != self.stash_after {
            parts.push(format!("stash の数 {} → {}", self.stash_before, self.stash_after));
        }
        if !self.reflog.is_empty() {
            parts.push(format!("増えた reflog: {}", self.reflog.join(" / ")));
        }
        format!(
            "git の動き（試行 {}、{}）: 開発役の作業のあいだに {}（判定は変えていません）",
            self.attempt,
            self.repo,
            parts.join("、")
        )
    }
}

fn short(head: &str) -> String {
    if head.is_empty() {
        "（commit なし）".into()
    } else {
        head.chars().take(7).collect()
    }
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).to_string())
}

fn repo_state(dir: &Path, repo: &str) -> RepoState {
    let head = git(dir, &["rev-parse", "--verify", "-q", "HEAD"]).map(|s| s.trim().to_string()).unwrap_or_default();
    let stash = git(dir, &["stash", "list"]).map(|s| s.lines().filter(|l| !l.trim().is_empty()).count()).unwrap_or(0);
    let reflog = git(dir, &["reflog", "show", "--format=%gs", "HEAD", "--"])
        .map(|s| s.lines().map(|l| l.to_string()).collect())
        .unwrap_or_default();
    RepoState { repo: repo.to_string(), head, stash, reflog }
}

impl GitSnapshot {
    /// `root` の git（ルート）と、その中の初期化されたサブモジュール（入れ子も）の状態を控える。
    /// `root` が git の管理下になければ空。
    pub fn capture(root: &Path) -> GitSnapshot {
        if git(root, &["rev-parse", "--is-inside-work-tree"]).map(|s| s.trim() == "true") != Some(true) {
            return GitSnapshot::default();
        }
        let mut repos = vec![repo_state(root, ".")];
        let subs = git(root, &["submodule", "foreach", "--quiet", "--recursive", "echo \"$displaypath\""]).unwrap_or_default();
        for p in subs.lines().map(str::trim).filter(|p| !p.is_empty()) {
            repos.push(repo_state(&root.join(p), p));
        }
        GitSnapshot { repos }
    }

    /// `self`（前）と `after`（後）を比べて、動いたリポジトリを返す。
    pub fn moves(&self, after: &GitSnapshot, attempt: u32) -> Vec<GitMove> {
        let mut out = Vec::new();
        for a in &after.repos {
            let empty = RepoState { repo: a.repo.clone(), head: String::new(), stash: 0, reflog: Vec::new() };
            let b = self.repos.iter().find(|b| b.repo == a.repo).unwrap_or(&empty);
            let added = a.reflog.len().saturating_sub(b.reflog.len());
            if a.head == b.head && a.stash == b.stash && added == 0 {
                continue;
            }
            // reflog は新しい順。増えた分を古い順に並べる。
            let reflog: Vec<String> = a.reflog.iter().take(added).rev().cloned().collect();
            out.push(GitMove {
                attempt,
                repo: a.repo.clone(),
                head_before: b.head.clone(),
                head_after: a.head.clone(),
                stash_before: b.stash,
                stash_after: a.stash,
                reflog,
            });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn run(dir: &Path, args: &[&str]) {
        let st = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "protocol.file.allow=always"])
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .unwrap();
        assert!(st.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&st.stderr));
    }

    fn repo() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("notes.txt"), "base\n").unwrap();
        run(d.path(), &["init", "-q"]);
        run(d.path(), &["add", "-A"]);
        run(d.path(), &["commit", "-qm", "base"]);
        d
    }

    #[test]
    fn nothing_moved_gives_no_moves() {
        let d = repo();
        let before = GitSnapshot::capture(d.path());
        std::fs::write(d.path().join("fixed.txt"), "").unwrap();
        let after = GitSnapshot::capture(d.path());
        assert!(before.moves(&after, 1).is_empty());
    }

    #[test]
    fn stash_and_pop_shows_reset_in_reflog() {
        let d = repo();
        let before = GitSnapshot::capture(d.path());
        std::fs::write(d.path().join("notes.txt"), "base\nmore\n").unwrap();
        run(d.path(), &["stash", "-q"]);
        run(d.path(), &["stash", "pop", "-q"]);
        let m = before.moves(&GitSnapshot::capture(d.path()), 1);
        assert_eq!(m.len(), 1);
        assert_eq!((m[0].repo.as_str(), m[0].stash_before, m[0].stash_after), (".", 0, 0));
        assert!(m[0].reflog.iter().any(|l| l.contains("reset: moving to HEAD")), "{m:?}");
        assert!(m[0].render_line().contains("reset: moving to HEAD"));
    }

    #[test]
    fn stash_left_shows_counts() {
        let d = repo();
        let before = GitSnapshot::capture(d.path());
        std::fs::write(d.path().join("notes.txt"), "base\nmore\n").unwrap();
        run(d.path(), &["stash", "-q"]);
        let m = before.moves(&GitSnapshot::capture(d.path()), 2);
        assert_eq!((m[0].stash_before, m[0].stash_after, m[0].attempt), (0, 1, 2));
        assert!(m[0].render_line().contains("stash の数 0 → 1"));
    }

    #[test]
    fn submodule_head_move_is_shown_by_its_path() {
        let sub = repo();
        let d = repo();
        run(d.path(), &["submodule", "add", "-q", sub.path().to_str().unwrap(), "tool"]);
        run(d.path(), &["commit", "-qm", "sub"]);
        let before = GitSnapshot::capture(d.path());
        run(&d.path().join("tool"), &["commit", "-q", "--allow-empty", "-m", "x"]);
        let m = before.moves(&GitSnapshot::capture(d.path()), 1);
        assert_eq!(m.len(), 1, "{m:?}");
        assert_eq!(m[0].repo, "tool");
        assert_eq!(m[0].head_before.len(), 40);
        assert_ne!(m[0].head_before, m[0].head_after);
        assert!(m[0].render_line().contains("HEAD "));
    }
}

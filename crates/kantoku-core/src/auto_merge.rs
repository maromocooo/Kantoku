//! デーモンが回した 1 本の直しを、シナリオごとのブランチに残し、締めの一覧が空なら `dev` に入れる
//! （Gekidan の `daemon-auto-merge`）。
//!
//! * 直しは `dev` の先頭から切ったブランチ `auto-fix/<シナリオ>`（あれば `-2`・`-3`…）に commit する。
//!   commit は一時の index で作るので、作業中のフォルダと本物の index は、残すと決めたファイルの分しか変えない。
//! * 残したあと、作業中のフォルダのそのファイルを `dev` の先頭に戻す。回し始める時点で commit して
//!   いなかった変更（ページで人が押した記録など）は commit に入れず、戻しもしない。
//! * `dev` に入れるときは、作業中のフォルダが `dev` のまま `git merge --no-ff` で入れる。
//! * push はしない。`main` には触らない。サブモジュールのあるリポジトリと、作業中のフォルダのブランチが
//!   `dev` でないリポジトリでは、git を書き換えない（[`eligibility`]）。ブランチは消さない。

use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// デーモンが入れてよい、作業用のブランチ。
pub const DEV_BRANCH: &str = "dev";
/// シナリオごとのブランチの頭。
pub const BRANCH_PREFIX: &str = "auto-fix/";

/// 判断待ちの選択肢の文。
pub const CHOICE_MERGE: &str = "dev に入れる";
pub const CHOICE_REQUEUE: &str = "修正ループの順番待ちに戻す";
pub const CHOICE_STOP: &str = "このシナリオを止める";

/// 判断待ちの発見に持たせる選択肢（daihon-core の発見の `choices`）。
pub fn decision_choices(branch: &str) -> serde_json::Value {
    serde_json::json!([
        {
            "label": CHOICE_MERGE,
            "hint": format!("差分を読んで入れてよいと決めて、デーモンが {branch} を dev に入れる（push も main への merge もしない）"),
            "suggestion": "Kantoku のデーモンが、残したブランチを dev に早送りでない merge で入れる（台本は書き換えない）",
        },
        {
            "label": CHOICE_REQUEUE,
            "hint": format!("入れずに、このシナリオをまた修正ループで回す（{branch} は残る）"),
            "suggestion": "Kantoku のデーモンが、このシナリオをまた回す対象に戻す（台本は書き換えない）",
        },
        {
            "label": CHOICE_STOP,
            "hint": format!("入れずに、このシナリオを自動では回さない（{branch} は残る。kantoku auto-fix --release で外れる）"),
            "suggestion": "Kantoku のデーモンが、このシナリオを止める（台本は書き換えない）",
        },
    ])
}

fn git(top: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(top)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_LITERAL_PATHSPECS", "1")
        .stdin(Stdio::null());
    cmd
}

/// git を打って、成功すれば標準出力（前後の空白を除く）を返す。
fn run(mut cmd: Command) -> Result<String, String> {
    let out = cmd.output().map_err(|e| format!("git を起動できません: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// パスの並びを NUL 区切りで標準入力に渡して git を打つ（`--pathspec-from-file=- --pathspec-file-nul`）。
fn run_with_paths(mut cmd: Command, paths: &[String]) -> Result<String, String> {
    cmd.arg("--pathspec-from-file=-").arg("--pathspec-file-nul").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("git を起動できません: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let mut buf = Vec::new();
        for p in paths {
            buf.extend_from_slice(p.as_bytes());
            buf.push(0);
        }
        let _ = stdin.write_all(&buf);
    }
    let out = child.wait_with_output().map_err(|e| format!("git を待てません: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// `root` を含むリポジトリのルート。
pub fn toplevel(root: &Path) -> Option<PathBuf> {
    let mut cmd = git(root);
    cmd.args(["rev-parse", "--show-toplevel"]).stderr(Stdio::null());
    let top = PathBuf::from(run(cmd).ok()?);
    Some(std::fs::canonicalize(&top).unwrap_or(top))
}

/// デーモンが git を書き換えないわけ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotEligible {
    /// git の管理下にない。
    NoGit,
    /// 作業中のフォルダのブランチが `dev` でない（いまのブランチ。無ければ空）。
    NotDev(String),
    /// サブモジュールがある。
    Submodule,
}

impl NotEligible {
    pub fn code(&self) -> &'static str {
        match self {
            NotEligible::NoGit => "no_git",
            NotEligible::NotDev(_) => "not_dev",
            NotEligible::Submodule => "submodule",
        }
    }

    /// 知らせに書く、入れなかったわけ。
    pub fn describe(&self) -> String {
        match self {
            NotEligible::NoGit => "git の管理下にないので、デーモンは直しをブランチに残しも dev に入れもしませんでした".into(),
            NotEligible::NotDev(b) => format!(
                "作業中のフォルダのブランチが dev でない（{}）ので、デーモンは git を書き換えず、直しをブランチに残しも dev に入れもしませんでした",
                if b.is_empty() { "ブランチなし".to_string() } else { b.clone() }
            ),
            NotEligible::Submodule => {
                "サブモジュールのあるリポジトリなので、デーモンは git を書き換えず、直しをブランチに残しも dev に入れもしませんでした（サブモジュールの指す先も動かしません）".into()
            }
        }
    }
}

/// デーモンが git を書き換えてよいリポジトリなら、そのルートを返す。
pub fn eligibility(root: &Path) -> Result<PathBuf, NotEligible> {
    let top = toplevel(root).ok_or(NotEligible::NoGit)?;
    let mut cmd = git(&top);
    cmd.args(["symbolic-ref", "-q", "--short", "HEAD"]).stderr(Stdio::null());
    let branch = run(cmd).unwrap_or_default();
    if branch != DEV_BRANCH {
        return Err(NotEligible::NotDev(branch));
    }
    if top.join(".gitmodules").exists() {
        return Err(NotEligible::Submodule);
    }
    let mut cmd = git(&top);
    cmd.args(["ls-files", "-s"]).stderr(Stdio::null());
    if run(cmd).unwrap_or_default().lines().any(|l| l.starts_with("160000 ")) {
        return Err(NotEligible::Submodule);
    }
    Ok(top)
}

/// 作業中のフォルダの commit していない変更（追跡していないファイルを含む）の、リポジトリのルートからの場所。
/// 名前を変えたものは、新旧の両方。
pub fn changed_paths(top: &Path) -> BTreeSet<String> {
    let mut cmd = git(top);
    cmd.env("GIT_OPTIONAL_LOCKS", "0")
        .args(["--no-optional-locks", "status", "--porcelain=v1", "-z", "--untracked-files=all"])
        .stderr(Stdio::null());
    let Ok(out) = cmd.output() else { return BTreeSet::new() };
    if !out.status.success() {
        return BTreeSet::new();
    }
    let mut set = BTreeSet::new();
    let mut parts = out.stdout.split(|b| *b == 0).filter(|p| !p.is_empty());
    while let Some(entry) = parts.next() {
        if entry.len() < 4 {
            continue;
        }
        let code = &entry[..2];
        set.insert(String::from_utf8_lossy(&entry[3..]).into_owned());
        if code[0] == b'R' || code[0] == b'C' {
            if let Some(orig) = parts.next() {
                set.insert(String::from_utf8_lossy(orig).into_owned());
            }
        }
    }
    set
}

/// 残すファイル: いまの変更から、回し始める時点で変わっていたものと、`.kantoku/` の中を除いたもの。
/// `root_rel` は台本のルートの、リポジトリのルートからの場所（同じなら空）。
pub fn paths_to_keep(top: &Path, before: &BTreeSet<String>, root_rel: &str) -> Vec<String> {
    let kantoku = if root_rel.is_empty() { ".kantoku/".to_string() } else { format!("{}/.kantoku/", root_rel.trim_end_matches('/')) };
    changed_paths(top).into_iter().filter(|p| !before.contains(p) && !p.starts_with(&kantoku)).collect()
}

fn branch_exists(top: &Path, name: &str) -> bool {
    let mut cmd = git(top);
    cmd.args(["rev-parse", "--verify", "-q", &format!("refs/heads/{name}")]).stdout(Stdio::null()).stderr(Stdio::null());
    cmd.status().is_ok_and(|s| s.success())
}

/// まだ無いブランチの名前（`auto-fix/<シナリオ>`、あれば `-2`・`-3`…）。
pub fn free_branch_name(top: &Path, scenario: &str) -> String {
    let base = format!("{BRANCH_PREFIX}{scenario}");
    if !branch_exists(top, &base) {
        return base;
    }
    (2..).map(|n| format!("{base}-{n}")).find(|b| !branch_exists(top, b)).unwrap_or(base)
}

/// `paths` の作業中のフォルダの中身を、いまの HEAD から切ったブランチに commit し、作業中のフォルダの
/// そのファイルを HEAD に戻す。作ったブランチの名前を返す。ブランチを作れなければ何も変えずに誤りを返す。
pub fn keep_on_branch(top: &Path, scenario: &str, paths: &[String], message: &str) -> Result<String, String> {
    if paths.is_empty() {
        return Err("残すファイルがありません".into());
    }
    let head = {
        let mut cmd = git(top);
        cmd.args(["rev-parse", "--verify", "HEAD"]);
        run(cmd).map_err(|e| format!("HEAD を読めません: {e}"))?
    };
    let git_dir = {
        let mut cmd = git(top);
        cmd.args(["rev-parse", "--absolute-git-dir"]);
        PathBuf::from(run(cmd).map_err(|e| format!("git のフォルダを読めません: {e}"))?)
    };
    let index = git_dir.join(format!("kantoku-auto-fix-{}.index", std::process::id()));
    let _ = std::fs::remove_file(&index);
    let with_index = |args: &[&str]| {
        let mut cmd = git(top);
        cmd.env("GIT_INDEX_FILE", &index).args(args);
        cmd
    };
    let result = (|| {
        run(with_index(&["read-tree", &head])).map_err(|e| format!("一時の index を作れません: {e}"))?;
        run_with_paths(with_index(&["add", "-A", "-f"]), paths).map_err(|e| format!("一時の index に足せません: {e}"))?;
        let tree = run(with_index(&["write-tree"])).map_err(|e| format!("tree を作れません: {e}"))?;
        let mut cmd = git(top);
        cmd.args(["commit-tree", &tree, "-p", &head, "-m", message]);
        run(cmd).map_err(|e| format!("commit を作れません: {e}"))
    })();
    let _ = std::fs::remove_file(&index);
    let commit = result?;
    // 名前が先に取られていたら、次の番号で取り直す（update-ref の空の古い値は「まだ無いこと」を求める）。
    let mut branch = String::new();
    for _ in 0..5 {
        let name = free_branch_name(top, scenario);
        let mut cmd = git(top);
        cmd.args(["update-ref", "-m", "kantoku auto-fix", &format!("refs/heads/{name}"), &commit, ""]);
        if run(cmd).is_ok() {
            branch = name;
            break;
        }
    }
    if branch.is_empty() {
        return Err("ブランチを作れません".into());
    }
    restore_to_head(top, &head, paths)?;
    Ok(branch)
}

/// `paths` を作業中のフォルダと index の両方で `head` の中身に戻す（`head` に無いファイルは消す）。
fn restore_to_head(top: &Path, head: &str, paths: &[String]) -> Result<(), String> {
    let (tracked, new): (Vec<String>, Vec<String>) = paths.iter().cloned().partition(|p| {
        let mut cmd = git(top);
        cmd.args(["cat-file", "-e", &format!("{head}:{p}")]).stdout(Stdio::null()).stderr(Stdio::null());
        cmd.status().is_ok_and(|s| s.success())
    });
    if !tracked.is_empty() {
        let mut cmd = git(top);
        cmd.args(["restore", &format!("--source={head}"), "--staged", "--worktree"]);
        run_with_paths(cmd, &tracked).map_err(|e| format!("作業中のフォルダを戻せません: {e}"))?;
    }
    if !new.is_empty() {
        let mut cmd = git(top);
        cmd.args(["rm", "-q", "--cached", "--ignore-unmatch", "-r"]);
        let _ = run_with_paths(cmd, &new);
        for p in &new {
            let abs = top.join(p);
            if abs.is_dir() {
                let _ = std::fs::remove_dir_all(&abs);
            } else {
                let _ = std::fs::remove_file(&abs);
            }
            // 空になったフォルダも片づける（リポジトリのルートまで）。
            let mut dir = abs.parent().map(Path::to_path_buf);
            while let Some(d) = dir {
                if d == top || !d.starts_with(top) || std::fs::remove_dir(&d).is_err() {
                    break;
                }
                dir = d.parent().map(Path::to_path_buf);
            }
        }
    }
    Ok(())
}

/// ブランチ `branch` を、作業中のフォルダの `dev` に早送りでない merge で入れる。入れられなければ、
/// merge を取り消して誤りを返す。
pub fn merge_into_dev(top: &Path, branch: &str, message: &str) -> Result<String, String> {
    let mut cmd = git(top);
    cmd.args(["symbolic-ref", "-q", "--short", "HEAD"]);
    let cur = run(cmd).unwrap_or_default();
    if cur != DEV_BRANCH {
        return Err(format!("作業中のフォルダのブランチが dev でない（{cur}）"));
    }
    let mut cmd = git(top);
    cmd.args(["merge", "--no-ff", "--no-edit", "-q", "-m", message, branch]);
    match run(cmd) {
        Ok(_) => {
            let mut cmd = git(top);
            cmd.args(["rev-parse", "HEAD"]);
            run(cmd).map_err(|e| format!("merge のあとの HEAD を読めません: {e}"))
        }
        Err(e) => {
            let mut cmd = git(top);
            cmd.args(["merge", "--abort"]).stdout(Stdio::null()).stderr(Stdio::null());
            let _ = cmd.status();
            Err(format!("{branch} を dev に入れられません: {e}"))
        }
    }
}

/// 締めの一覧（`kantoku fix --json` の出力から）。どれも空なら、デーモンは自分で `dev` に入れてよい。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClosingList {
    /// 今回足した・変えたチェックのうち、着手前から通っていたもの。
    pub passed_before_new: Vec<String>,
    /// 開発役が変えた、前からある文書とテスト。
    pub changed_existing: Vec<String>,
    /// 修正ループの前からあった変更（前からある文書とテスト）。
    pub changed_before_loop: Vec<String>,
    /// git の動き（リポジトリの場所）。
    pub git_moves: Vec<String>,
    /// いまのソースと「違う」か「比べられない」道具。
    pub tools: Vec<String>,
}

impl ClosingList {
    pub fn from_fix_json(v: &serde_json::Value) -> Self {
        let strings = |k: &str| -> Vec<String> {
            v.get(k).and_then(|a| a.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default()
        };
        let files = |k: &str| -> Vec<String> {
            v.get(k)
                .and_then(|a| a.as_array())
                .map(|a| a.iter().filter_map(|x| x.get("path").and_then(|p| p.as_str()).map(str::to_string)).collect())
                .unwrap_or_default()
        };
        let git_moves = v
            .get("git_moves")
            .and_then(|a| a.as_array())
            .map(|a| {
                a.iter()
                    .map(|x| {
                        let repo = x.get("repo").and_then(|r| r.as_str()).unwrap_or_default();
                        let n = x.get("attempt").and_then(|r| r.as_u64()).unwrap_or_default();
                        format!("試行 {n}、{}", if repo.is_empty() { "ルート" } else { repo })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let tools = v
            .get("tools")
            .and_then(|a| a.as_array())
            .map(|a| {
                a.iter()
                    .filter(|x| x.get("source_check").and_then(|c| c.as_str()) != Some("same"))
                    .map(|x| {
                        let name = x.get("name").and_then(|n| n.as_str()).unwrap_or("?");
                        let check = x.get("source_check").and_then(|c| c.as_str()).unwrap_or("unknown");
                        format!("{name}（{}）", if check == "different" { "違う" } else { "比べられない" })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self {
            passed_before_new: strings("passed_before_new"),
            changed_existing: files("changed_existing"),
            changed_before_loop: files("changed_before_loop"),
            git_moves,
            tools,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.passed_before_new.is_empty()
            && self.changed_existing.is_empty()
            && self.changed_before_loop.is_empty()
            && self.git_moves.is_empty()
            && self.tools.is_empty()
    }

    /// 出たものの行（`<欄>: <名前>, …`）。
    pub fn lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut push = |label: &str, v: &[String]| {
            if !v.is_empty() {
                out.push(format!("{label}: {}", v.join(", ")));
            }
        };
        push("今回足した・変えたチェックのうち着手前から通っていたもの", &self.passed_before_new);
        push("開発役が変えた前からある文書とテスト", &self.changed_existing);
        push("修正ループの前からあった変更", &self.changed_before_loop);
        push("git の動き", &self.git_moves);
        push("いまのソースと違う・比べられない道具", &self.tools);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(dir: &Path, args: &[&str]) {
        let st = Command::new("git").arg("-C").arg(dir).args(args).status().unwrap();
        assert!(st.success(), "git {args:?}");
    }

    fn repo(branch: &str) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        sh(d.path(), &["init", "-q", "-b", branch]);
        sh(d.path(), &["config", "user.name", "t"]);
        sh(d.path(), &["config", "user.email", "t@example.invalid"]);
        std::fs::write(d.path().join("a.txt"), "a\n").unwrap();
        std::fs::create_dir_all(d.path().join("daihon/state/findings")).unwrap();
        std::fs::write(d.path().join("daihon/state/q.json"), "{}\n").unwrap();
        sh(d.path(), &["add", "-A"]);
        sh(d.path(), &["commit", "-qm", "base"]);
        d
    }

    fn top(d: &tempfile::TempDir) -> PathBuf {
        std::fs::canonicalize(d.path()).unwrap()
    }

    #[test]
    fn only_dev_without_submodules_is_eligible() {
        let d = repo("dev");
        assert_eq!(eligibility(d.path()), Ok(top(&d)));
        let m = repo("main");
        assert_eq!(eligibility(m.path()), Err(NotEligible::NotDev("main".into())));
        std::fs::write(d.path().join(".gitmodules"), "").unwrap();
        assert_eq!(eligibility(d.path()), Err(NotEligible::Submodule));
    }

    #[test]
    fn keep_commits_new_changes_to_a_numbered_branch_and_restores_the_worktree() {
        let d = repo("dev");
        let t = top(&d);
        // 回し始める前からあった人の記録。
        std::fs::write(t.join("daihon/state/findings/human.json"), "{}\n").unwrap();
        let before = changed_paths(&t);
        std::fs::write(t.join("fixed.txt"), "x\n").unwrap();
        std::fs::write(t.join("a.txt"), "b\n").unwrap();
        std::fs::remove_file(t.join("daihon/state/q.json")).unwrap();
        std::fs::create_dir_all(t.join("new/deep")).unwrap();
        std::fs::write(t.join("new/deep/f.txt"), "f\n").unwrap();
        let keep = paths_to_keep(&t, &before, "");
        assert_eq!(keep, vec!["a.txt", "daihon/state/q.json", "fixed.txt", "new/deep/f.txt"]);
        let b = keep_on_branch(&t, "s", &keep, "keep").unwrap();
        assert_eq!(b, "auto-fix/s");
        assert!(!t.join("fixed.txt").exists());
        assert!(!t.join("new").exists());
        assert_eq!(std::fs::read_to_string(t.join("a.txt")).unwrap(), "a\n");
        assert!(t.join("daihon/state/q.json").exists());
        assert!(t.join("daihon/state/findings/human.json").exists());
        assert_eq!(changed_paths(&t), before);
        // 2 回目は -2。
        std::fs::write(t.join("fixed.txt"), "y\n").unwrap();
        let b2 = keep_on_branch(&t, "s", &paths_to_keep(&t, &before, ""), "keep").unwrap();
        assert_eq!(b2, "auto-fix/s-2");
        let files = |b: &str| {
            let mut c = git(&t);
            c.args(["ls-tree", "-r", "--name-only", b]);
            run(c).unwrap()
        };
        assert!(files(&b).contains("fixed.txt"));
        assert!(!files(&b).contains("human.json"));
        assert!(!files(&b).contains("q.json"));
        // dev に入れる。
        let merged = merge_into_dev(&t, &b, "Merge").unwrap();
        let mut c = git(&t);
        c.args(["log", "-1", "--format=%P", &merged]);
        assert_eq!(run(c).unwrap().split_whitespace().count(), 2);
        assert_eq!(std::fs::read_to_string(t.join("fixed.txt")).unwrap(), "x\n");
        assert_eq!(changed_paths(&t), before, "人の記録はそのまま残る");
    }

    #[test]
    fn closing_list_reads_the_fix_json() {
        let empty: serde_json::Value =
            serde_json::json!({"passed_before":["s/c1"],"passed_before_new":[],"changed_existing":[],"changed_before_loop":[],"git_moves":[],"tools":[{"name":"daihon","source_check":"same"}]});
        assert!(ClosingList::from_fix_json(&empty).is_empty());
        let v = serde_json::json!({"changed_existing":[{"path":"notes.md","kind":"doc","added":1,"removed":0}],"tools":[{"name":"sakka","source_check":"unknown"}]});
        let c = ClosingList::from_fix_json(&v);
        assert!(!c.is_empty());
        let text = c.lines().join("\n");
        assert!(text.contains("notes.md") && text.contains("sakka（比べられない）"), "{text}");
    }
}

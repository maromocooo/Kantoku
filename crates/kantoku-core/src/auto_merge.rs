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
//! * 締めの一覧に出たのが「開発役が変えた前からある文書とテスト」だけで、どれも聞かずに入れてよい
//!   もの（文書は必ず聞く文書でなければ、テストは行を足しただけなら）なら、既定では聞かずに入れる
//!   （Gekidan の `daemon-merge-doc-edits`。[`Policy`]・[`ClosingList::route`]）。

use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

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
    let branch = create_branch(top, scenario, &commit)?;
    restore_to_head(top, &head, paths)?;
    Ok(branch)
}

/// `commit` を指す、まだ無い名前のシナリオごとのブランチを作り、その名前を返す。
fn create_branch(top: &Path, scenario: &str, commit: &str) -> Result<String, String> {
    // 名前が先に取られていたら、次の番号で取り直す（update-ref の空の古い値は「まだ無いこと」を求める）。
    for _ in 0..5 {
        let name = free_branch_name(top, scenario);
        let mut cmd = git(top);
        cmd.args(["update-ref", "-m", "kantoku auto-fix", &format!("refs/heads/{name}"), commit, ""]);
        if run(cmd).is_ok() {
            return Ok(name);
        }
    }
    Err("ブランチを作れません".into())
}

/// 修正ループのあいだに開発役が `dev` に commit した（HEAD が `base` から先に動いた）とき、その commit と
/// `paths` の commit していない変更を、シナリオごとのブランチに残し、`dev` を `base` に戻す
/// （`git reset --keep`。回し始める時点からあった commit していない変更は、そのまま残る）。
/// 作ったブランチの名前を返す。ブランチを作れたあとに `dev` を戻せなかったときは、`Err((Some(ブランチ), 誤り))`。
pub fn keep_commits_off_dev(
    top: &Path,
    scenario: &str,
    base: &str,
    paths: &[String],
    message: &str,
) -> Result<String, (Option<String>, String)> {
    let mut cmd = git(top);
    cmd.args(["symbolic-ref", "-q", "--short", "HEAD"]);
    let cur = run(cmd).unwrap_or_default();
    if cur != DEV_BRANCH {
        return Err((None, format!("作業中のフォルダのブランチが dev でない（{cur}）")));
    }
    let head = {
        let mut cmd = git(top);
        cmd.args(["rev-parse", "--verify", "HEAD"]);
        run(cmd).map_err(|e| (None, format!("HEAD を読めません: {e}")))?
    };
    let mut cmd = git(top);
    cmd.args(["merge-base", "--is-ancestor", base, &head]).stdout(Stdio::null()).stderr(Stdio::null());
    if !cmd.status().is_ok_and(|s| s.success()) {
        return Err((None, format!("回し始めた時点の commit {base} が、いまの dev の先頭の祖先でない")));
    }
    let branch = if paths.is_empty() {
        create_branch(top, scenario, &head).map_err(|e| (None, e))?
    } else {
        keep_on_branch(top, scenario, paths, message).map_err(|e| (None, e))?
    };
    let mut cmd = git(top);
    cmd.args(["reset", "-q", "--keep", base]);
    run(cmd).map_err(|e| (Some(branch.clone()), format!("dev を回し始めた時点の commit に戻せません: {e}")))?;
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

// ---------------------------------------------------------------------------
// 行ごとの作業場所（Gekidan の daemon-parallel）
// ---------------------------------------------------------------------------

/// `rev` の commit の id（読めなければ `None`）。
pub fn rev_parse(top: &Path, rev: &str) -> Option<String> {
    let mut cmd = git(top);
    cmd.args(["rev-parse", "--verify", "-q", &format!("{rev}^{{commit}}")]).stderr(Stdio::null());
    run(cmd).ok().filter(|s| !s.is_empty())
}

/// ブランチ `branch` の先頭が、いまの `dev` の先頭の祖先か（人が手で `dev` に入れたか）。
/// どちらかが読めなければ `None`。git は書き換えない。
pub fn branch_in_dev(top: &Path, branch: &str) -> Option<bool> {
    let tip = rev_parse(top, &format!("refs/heads/{branch}"))?;
    let dev = rev_parse(top, &format!("refs/heads/{DEV_BRANCH}"))?;
    let mut cmd = git(top);
    cmd.args(["merge-base", "--is-ancestor", &tip, &dev]).stdout(Stdio::null()).stderr(Stdio::null());
    let status = cmd.status().ok()?;
    match status.code() {
        Some(0) => Some(true),
        Some(1) => Some(false),
        _ => None,
    }
}

/// `base` から切った、まだ無い名前のシナリオごとのブランチ（`auto-fix/<シナリオ>`、あれば `-2`…）を作り、
/// それを `dir` に作業場所（`git worktree`）として出す。作ったブランチの名前を返す。
/// 登録したフォルダの作業中のファイル・`HEAD`・索引は変えない。
pub fn add_worktree(top: &Path, scenario: &str, base: &str, dir: &Path) -> Result<String, String> {
    let mut last = String::new();
    // 名前が先に取られていたら、次の番号で取り直す。
    for _ in 0..5 {
        let name = free_branch_name(top, scenario);
        let mut cmd = git(top);
        cmd.args(["worktree", "add", "-q", "-b", &name]).arg(dir).arg(base);
        match run(cmd) {
            Ok(_) => return Ok(name),
            Err(e) => {
                last = e;
                if branch_exists(top, &name) && !dir.exists() {
                    continue;
                }
                break;
            }
        }
    }
    Err(format!("作業場所を作れません: {last}"))
}

/// 作業場所 `dir` を消す（中の変更も捨てる）。ブランチは残す。
pub fn remove_worktree(top: &Path, dir: &Path) {
    let mut cmd = git(top);
    cmd.args(["worktree", "remove", "--force", "--force"]).arg(dir).stdout(Stdio::null()).stderr(Stdio::null());
    let _ = cmd.status();
    let _ = std::fs::remove_dir_all(dir);
    let mut cmd = git(top);
    cmd.args(["worktree", "prune"]).stdout(Stdio::null()).stderr(Stdio::null());
    let _ = cmd.status();
}

/// デーモンがその回に作ったブランチを消す（何も残さなかった回だけに使う）。
pub fn delete_branch(top: &Path, branch: &str) -> Result<(), String> {
    let mut cmd = git(top);
    cmd.args(["branch", "-q", "-D", branch]);
    run(cmd).map(|_| ())
}

/// 作業場所 `wt` の `paths` の変更を、作業場所のブランチに 1 つの commit として入れる。
pub fn commit_in_worktree(wt: &Path, paths: &[String], message: &str) -> Result<(), String> {
    if paths.is_empty() {
        return Ok(());
    }
    let mut cmd = git(wt);
    cmd.args(["add", "-A", "-f"]);
    run_with_paths(cmd, paths).map_err(|e| format!("作業場所の変更を足せません: {e}"))?;
    let mut cmd = git(wt);
    cmd.args(["commit", "-q", "--no-verify", "-m", message]);
    run(cmd).map_err(|e| format!("作業場所の変更を commit できません: {e}"))?;
    Ok(())
}

/// 台本の `state/` の、リポジトリのルートからの場所の頭（`<台本のルート>/<script_dir>/state/`）。
pub fn state_prefix(root_rel: &str, script_dir: &str) -> String {
    let dir = script_dir.trim_matches('/');
    let rel = root_rel.trim_matches('/');
    if rel.is_empty() {
        format!("{dir}/state/")
    } else {
        format!("{rel}/{dir}/state/")
    }
}

/// `branch` を `dev` に入れるとき、`state` の外（製品のファイル）でぶつかるファイル（並べ替え済み）。
/// 作業中のフォルダも index も変えない（`git merge-tree --write-tree`）。台本の `state/` の下は、
/// 文字で merge しない（[`merge_with_recheck`]）ので、ぶつかりに数えない。
pub fn product_conflicts(top: &Path, branch: &str, state_prefix: &str) -> Result<Vec<String>, String> {
    let mut cmd = git(top);
    cmd.args(["merge-tree", "--write-tree", "--name-only", "--no-messages", "-z", DEV_BRANCH, branch]);
    let out = cmd.output().map_err(|e| format!("git を起動できません: {e}"))?;
    match out.status.code() {
        Some(0) => return Ok(Vec::new()),
        Some(1) => {}
        _ => {
            return Err(format!(
                "{branch} が dev にきれいに入るか確かめられません: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ))
        }
    }
    let mut set = BTreeSet::new();
    for p in out.stdout.split(|b| *b == 0).skip(1) {
        if p.is_empty() {
            break;
        }
        let p = String::from_utf8_lossy(p).into_owned();
        if !p.starts_with(state_prefix) {
            set.insert(p);
        }
    }
    Ok(set.into_iter().collect())
}

/// [`merge_with_recheck`] で入れなかったわけ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeError {
    /// `state/` の外のファイルがぶつかった（ぶつかったファイル）。`dev` も作業中のフォルダも変えていない。
    Conflict(Vec<String>),
    /// 入れたあとの中身で見張り直すと、担当のシナリオの自動のチェックが通らない（`unpassed`）か、
    /// `dev` で通っていたチェックが落ちた（`regressed`）。どちらも `<シナリオ>/<チェック>`。
    Recheck { unpassed: Vec<String>, regressed: Vec<String> },
    /// ぶつかり以外で入れられない（`dev` でない・git の誤り・見張り直せないなど）。
    Other(String),
}

impl MergeError {
    pub fn describe(&self) -> String {
        match self {
            MergeError::Conflict(files) => format!("dev と次のファイルでぶつかった: {}", files.join(", ")),
            MergeError::Recheck { unpassed, regressed } => {
                let mut v: Vec<String> = unpassed.clone();
                for r in regressed {
                    if !v.contains(r) {
                        v.push(r.clone());
                    }
                }
                format!("入れたあとの中身で見張り直すと通らないチェックがある: {}", v.join(", "))
            }
            MergeError::Other(e) => e.clone(),
        }
    }
}

/// 一時の作業コピー（`git worktree`）。落とすときに片づける。
struct TempWorktree {
    top: PathBuf,
    dir: PathBuf,
}

impl TempWorktree {
    fn add(top: &Path, commit: &str) -> Result<Self, String> {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let base = std::env::temp_dir();
        let base = std::fs::canonicalize(&base).unwrap_or(base);
        let dir = base.join(format!("kantoku-merge-{}-{stamp}", std::process::id()));
        let mut cmd = git(top);
        cmd.args(["worktree", "add", "-q", "--detach"]).arg(&dir).arg(commit);
        run(cmd).map_err(|e| format!("入れたあとの中身を確かめる一時の作業コピーを作れません: {e}"))?;
        Ok(Self { top: top.to_path_buf(), dir })
    }
}

impl Drop for TempWorktree {
    fn drop(&mut self) {
        let mut cmd = git(&self.top);
        cmd.args(["worktree", "remove", "--force"]).arg(&self.dir).stdout(Stdio::null()).stderr(Stdio::null());
        let _ = cmd.status();
        let _ = std::fs::remove_dir_all(&self.dir);
        let mut cmd = git(&self.top);
        cmd.args(["worktree", "prune"]).stdout(Stdio::null()).stderr(Stdio::null());
        let _ = cmd.status();
    }
}

/// `base` と `rev` のあいだで変わった、`prefix` の下のファイル。
fn changed_under(top: &Path, base: &str, rev: &str, prefix: &str) -> Result<BTreeSet<String>, String> {
    let mut cmd = git(top);
    cmd.args(["diff", "--no-renames", "--name-only", "-z", base, rev, "--", prefix]);
    let out = cmd.output().map_err(|e| format!("git を起動できません: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(out.stdout.split(|b| *b == 0).filter(|p| !p.is_empty()).map(|p| String::from_utf8_lossy(p).into_owned()).collect())
}

fn exists_in(top: &Path, rev: &str, path: &str) -> bool {
    let mut cmd = git(top);
    cmd.args(["cat-file", "-e", &format!("{rev}:{path}")]).stdout(Stdio::null()).stderr(Stdio::null());
    cmd.status().is_ok_and(|s| s.success())
}

/// `paths` を、作業コピー `wt` の作業中のフォルダと index の両方で `rev` の中身にする（無いファイルは消す）。
fn take_from(wt: &Path, rev: &str, paths: &[String]) -> Result<(), String> {
    let (there, gone): (Vec<String>, Vec<String>) = paths.iter().cloned().partition(|p| exists_in(wt, rev, p));
    if !there.is_empty() {
        let mut cmd = git(wt);
        cmd.args(["checkout", rev]);
        run_with_paths(cmd, &there).map_err(|e| format!("状態の記録を取れません: {e}"))?;
    }
    if !gone.is_empty() {
        let mut cmd = git(wt);
        cmd.args(["rm", "-q", "-f", "--ignore-unmatch"]);
        run_with_paths(cmd, &gone).map_err(|e| format!("状態の記録を消せません: {e}"))?;
        for p in &gone {
            let _ = std::fs::remove_file(wt.join(p));
        }
    }
    Ok(())
}

/// 入れたあとの中身で見張り直した結果（[`merge_with_recheck`] の `recheck` が返す）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Recheck {
    /// 担当のシナリオの自動のチェックで、通っていないもの（落ちた・検証待ち）。
    pub unpassed: Vec<String>,
    /// 入れる前の `dev` で通っていて、見張り直すと落ちたチェック。
    pub regressed: Vec<String>,
}

/// ブランチ `branch` を、作業中のフォルダの `dev` に入れる（Gekidan の `auto-fix-branches-merge`）。
///
/// * 台本の `state/`（`state_prefix`）の下は文字で merge しない。ブランチを切った時点（`dev` との
///   merge-base）と比べて、ブランチだけが変えたファイルはブランチのもの、`dev` だけか両方が変えた
///   ファイルは `dev` のものを取る。`state/` の外は今までどおり merge する。
/// * `state/` の外でぶつかったら、何も変えずに [`MergeError::Conflict`]。
/// * 入れたあとの中身を一時の作業コピーに作り、`recheck`（作業コピーのルートを受け取り、台本全体を
///   見張り直して結果を返す）で確かめる。通らなければ、何も変えずに [`MergeError::Recheck`]。
/// * 通ったら、見張り直した `state/` の記録を同じ merge の commit（親が `dev` と `branch` の 2 つ）に入れ、
///   作業中のフォルダの `dev` をその commit に早送りする。merge の commit の id を返す。
pub fn merge_with_recheck(
    top: &Path,
    branch: &str,
    state_prefix: &str,
    message: &str,
    recheck: &dyn Fn(&Path) -> Result<Recheck, String>,
) -> Result<String, MergeError> {
    let other = MergeError::Other;
    let mut cmd = git(top);
    cmd.args(["symbolic-ref", "-q", "--short", "HEAD"]);
    let cur = run(cmd).unwrap_or_default();
    if cur != DEV_BRANCH {
        return Err(other(format!("作業中のフォルダのブランチが dev でない（{cur}）")));
    }
    let rev = |r: &str| {
        let mut cmd = git(top);
        cmd.args(["rev-parse", "--verify", "-q", &format!("{r}^{{commit}}")]);
        run(cmd)
    };
    let dev = rev(DEV_BRANCH).map_err(|e| other(format!("dev を読めません: {e}")))?;
    let br = rev(branch).map_err(|_| other(format!("ブランチ {branch} がありません")))?;
    let base = {
        let mut cmd = git(top);
        cmd.args(["merge-base", &dev, &br]);
        run(cmd).map_err(|_| other(format!("{branch} と dev の分かれた時点が見つかりません")))?
    };
    let conflicts = product_conflicts(top, &br, state_prefix).map_err(other)?;
    if !conflicts.is_empty() {
        return Err(MergeError::Conflict(conflicts));
    }
    let wt = TempWorktree::add(top, &dev).map_err(other)?;
    let w = wt.dir.as_path();
    let mut cmd = git(w);
    cmd.args(["merge", "--no-ff", "--no-commit", "-q", &br]).stdout(Stdio::null()).stderr(Stdio::null());
    let _ = cmd.status();
    // 状態の記録は、ブランチだけが変えたものはブランチ、ほかは dev から取る。
    let on_dev = changed_under(top, &base, &dev, state_prefix).map_err(other)?;
    let on_branch = changed_under(top, &base, &br, state_prefix).map_err(other)?;
    let from_branch: Vec<String> = on_branch.iter().filter(|p| !on_dev.contains(*p)).cloned().collect();
    let from_dev: Vec<String> = on_dev.iter().cloned().collect();
    take_from(w, &br, &from_branch).map_err(other)?;
    take_from(w, &dev, &from_dev).map_err(other)?;
    let unmerged = {
        let mut cmd = git(w);
        cmd.args(["diff", "--name-only", "--diff-filter=U"]);
        run(cmd).map_err(|e| other(format!("merge の様子を読めません: {e}")))?
    };
    let unmerged: Vec<String> = unmerged.lines().filter(|l| !l.is_empty()).map(str::to_string).collect();
    if !unmerged.is_empty() {
        return Err(MergeError::Conflict(unmerged));
    }
    let r = recheck(w).map_err(other)?;
    if !r.unpassed.is_empty() || !r.regressed.is_empty() {
        return Err(MergeError::Recheck { unpassed: r.unpassed, regressed: r.regressed });
    }
    let mut cmd = git(w);
    cmd.args(["add", "-A", "--", state_prefix]);
    run(cmd).map_err(|e| other(format!("見張り直した記録を入れられません: {e}")))?;
    let mut cmd = git(w);
    cmd.args(["commit", "-q", "--no-edit", "-m", message]);
    run(cmd).map_err(|e| other(format!("merge の commit を作れません: {e}")))?;
    let merged = {
        let mut cmd = git(w);
        cmd.args(["rev-parse", "HEAD"]);
        run(cmd).map_err(|e| other(format!("merge の commit を読めません: {e}")))?
    };
    drop(wt);
    // 確かめているあいだに dev が動いていたら入れない。
    if rev(DEV_BRANCH).ok().as_deref() != Some(dev.as_str()) {
        return Err(other("確かめているあいだに dev が動いた".into()));
    }
    let mut cmd = git(top);
    cmd.args(["merge", "--ff-only", "-q", &merged]);
    run(cmd).map_err(|e| other(format!("{branch} を dev に入れられません: {e}")))?;
    Ok(merged)
}

/// 設定の表（`.daihon.toml` の `[auto_merge]`）。
pub const POLICY_TABLE: &str = "auto_merge";

/// 変わったら必ず聞く文書の既定（エージェント向けの決まりを書く文書）。
pub const DEFAULT_ASK_DOCS: &[&str] = &["CLAUDE.md", "AGENTS.md"];

/// テストを飛ばす・止める印の既定。
pub const DEFAULT_SKIP_MARKS: &[&str] = &[
    // 印そのものの文字列を差分に足さないよう、つないで作る。
    concat!("#[", "ignore"),
    "@pytest.mark.skip",
    "@pytest.mark.xfail",
    "pytest.skip(",
    "pytest.xfail(",
    "@unittest.skip",
    "@unittest.expectedFailure",
    ".skipTest(",
    "it.skip(",
    "test.skip(",
    "describe.skip(",
    "it.only(",
    "test.only(",
    "describe.only(",
    "xit(",
    "xtest(",
    "xdescribe(",
    "fit(",
    "fdescribe(",
    "t.Skip(",
    "t.SkipNow(",
    "@Disabled",
    "@Ignore",
];

/// デーモンが聞かずに `dev` に入れてよい直しの決まり（`.daihon.toml` の `[auto_merge]`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    /// 文書を変えただけの直しと、足しただけのテストを、聞かずに入れるか（`doc_edits`。既定は真。
    /// 真偽値でない値は偽と同じ）。
    pub doc_edits: bool,
    /// 変わったら必ず聞く文書（既定の 2 つに `ask_docs` を足したもの）。
    pub ask_docs: Vec<String>,
    /// テストを飛ばす・止める印（既定の一覧に `skip_marks` を足したもの）。
    pub skip_marks: Vec<String>,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            doc_edits: true,
            ask_docs: DEFAULT_ASK_DOCS.iter().map(|s| s.to_string()).collect(),
            skip_marks: DEFAULT_SKIP_MARKS.iter().map(|s| s.to_string()).collect(),
        }
    }
}

impl Policy {
    /// `.daihon.toml` の中身から読む。読めない中身や、表でない `auto_merge` は、聞くほうに倒す
    /// （`doc_edits` を偽にする）。
    pub fn parse(text: &str) -> Self {
        let mut p = Self::default();
        let Ok(value) = toml::from_str::<toml::Value>(text) else {
            p.doc_edits = false;
            return p;
        };
        let t = match value.get(POLICY_TABLE) {
            None => return p,
            Some(toml::Value::Table(t)) => t,
            Some(_) => {
                p.doc_edits = false;
                return p;
            }
        };
        p.doc_edits = match t.get("doc_edits") {
            None => true,
            Some(toml::Value::Boolean(b)) => *b,
            Some(_) => false,
        };
        let strings = |k: &str| -> Vec<String> {
            match t.get(k) {
                Some(toml::Value::Array(a)) => {
                    a.iter().filter_map(|x| x.as_str()).filter(|s| !s.is_empty()).map(str::to_string).collect()
                }
                _ => Vec::new(),
            }
        };
        for s in strings("ask_docs") {
            if !p.ask_docs.contains(&s) {
                p.ask_docs.push(s);
            }
        }
        for s in strings("skip_marks") {
            if !p.skip_marks.contains(&s) {
                p.skip_marks.push(s);
            }
        }
        p
    }

    /// `root` の `.daihon.toml` から読む（ファイルが無ければ既定）。
    pub fn load(root: &Path) -> Self {
        match std::fs::read_to_string(root.join(daihon_core::config::CONFIG_FILE)) {
            Ok(text) => Self::parse(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(_) => Self { doc_edits: false, ..Self::default() },
        }
    }

    /// `path`（リポジトリのルートからの場所）が、変わったら必ず聞く文書に当たるか。
    /// `/` を含まない名前はどのフォルダの下でもファイルの名前に、`/` を含む名前はルートからの場所に当たる。
    pub fn asks_doc(&self, path: &str) -> bool {
        let path = path.trim_start_matches("./");
        let file = path.rsplit('/').next().unwrap_or(path);
        self.ask_docs.iter().any(|name| {
            let name = name.trim_start_matches("./");
            if name.contains('/') {
                path == name
            } else {
                file == name
            }
        })
    }
}

/// 開発役が変えた前からある文書とテストのファイル 1 つ（締めの一覧の `changed_existing` の行）。
/// デーモンが聞かずに入れたときは、知らせとデーモンの様子の `doc_edits` に並ぶ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocEdit {
    pub path: String,
    /// `doc`・`test`・`source_test`（ソースの中のテスト）。
    pub kind: String,
    pub added: u64,
    pub removed: u64,
}

impl DocEdit {
    /// `path +足した -消した` の形。
    pub fn short_line(&self) -> String {
        format!("{} +{} -{}", self.path, self.added, self.removed)
    }
}

/// 締めの一覧から決めた、直しの行き先。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    /// 聞かずに `dev` に入れてよい（入れる文書とテストのファイル。何も変えていなければ空）。
    Merge(Vec<DocEdit>),
    /// オーナーの判断を待つ（出たものの行）。
    Ask(Vec<String>),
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
    /// `changed_existing` の行の中身（種類と行数）。聞かずに入れてよいかの見分けに使う。
    pub changed_existing_files: Vec<DocEdit>,
    /// 足した行にテストを飛ばす・止める印があるファイル（`<場所>（<印>）`）。
    pub skip_marks_added: Vec<String>,
    /// 前からあるテストの関数の中に行を足したファイル（`<場所>（<関数>）`）。
    pub lines_added_in_tests: Vec<String>,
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
        let changed_existing_files = v
            .get("changed_existing")
            .and_then(|a| a.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| {
                        Some(DocEdit {
                            path: x.get("path")?.as_str()?.to_string(),
                            kind: x.get("kind").and_then(|k| k.as_str()).unwrap_or("").to_string(),
                            added: x.get("added").and_then(|n| n.as_u64()).unwrap_or(0),
                            removed: x.get("removed").and_then(|n| n.as_u64()).unwrap_or(0),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        // 同じファイルの中の、名前（印・関数）の違うものは 1 つずつ。
        let pairs = |k: &str, name: &str| -> Vec<String> {
            let mut out: Vec<String> = Vec::new();
            for x in v.get(k).and_then(|a| a.as_array()).into_iter().flatten() {
                let Some(path) = x.get("path").and_then(|p| p.as_str()) else { continue };
                let n = x.get(name).and_then(|p| p.as_str()).unwrap_or("?");
                let s = format!("{path}（{n}）");
                if !out.contains(&s) {
                    out.push(s);
                }
            }
            out
        };
        Self {
            passed_before_new: strings("passed_before_new"),
            changed_existing: files("changed_existing"),
            changed_before_loop: files("changed_before_loop"),
            git_moves,
            tools,
            changed_existing_files,
            skip_marks_added: pairs("skip_marks_added", "mark"),
            lines_added_in_tests: pairs("lines_added_in_tests", "test"),
        }
    }

    /// 聞かずに `dev` に入れてよいか（`policy` は `.daihon.toml` の `[auto_merge]`）。
    ///
    /// 締めの一覧のほかの 4 つ（着手前から通っていたチェック・修正ループの前からあった変更・git の動き・
    /// 道具）と、印の項目と、前からあるテストの関数の中に足した行の項目が空で、「開発役が変えた前からある
    /// 文書とテスト」に出たファイルがどれも聞かずに入れてよいもの（必ず聞く文書でない文書か、行を
    /// 足しただけのテスト）なら入れる。`doc_edits` が偽なら、今までどおり（[`ClosingList::is_empty`] のとき
    /// だけ入れる）。
    pub fn route(&self, policy: &Policy) -> Route {
        let guard_empty = self.skip_marks_added.is_empty() && self.lines_added_in_tests.is_empty();
        if self.is_empty() && guard_empty {
            return Route::Merge(Vec::new());
        }
        let others_empty = self.passed_before_new.is_empty()
            && self.changed_before_loop.is_empty()
            && self.git_moves.is_empty()
            && self.tools.is_empty();
        let ok = |f: &DocEdit| match f.kind.as_str() {
            "doc" => !policy.asks_doc(&f.path),
            "test" => f.removed == 0 && f.added > 0,
            _ => false,
        };
        let files_known = self.changed_existing_files.len() == self.changed_existing.len()
            && self.changed_existing_files.iter().zip(&self.changed_existing).all(|(f, p)| &f.path == p);
        if policy.doc_edits && others_empty && guard_empty && files_known && self.changed_existing_files.iter().all(ok) {
            return Route::Merge(self.changed_existing_files.clone());
        }
        Route::Ask(self.lines())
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
        push("足した行にテストを飛ばす・止める印があるファイル", &self.skip_marks_added);
        push("前からあるテストの関数の中に足した行があるファイル", &self.lines_added_in_tests);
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
    fn commits_made_on_dev_during_the_loop_move_to_the_branch_and_dev_goes_back() {
        let d = repo("dev");
        let t = top(&d);
        let rev = |r: &str| {
            let mut c = git(&t);
            c.args(["rev-parse", r]);
            run(c).unwrap()
        };
        let base = rev("HEAD");
        // 回し始める前からあった人の記録は、そのまま残る。
        std::fs::write(t.join("daihon/state/findings/human.json"), "{}\n").unwrap();
        let before = changed_paths(&t);
        // 開発役が途中で commit し、そのあとにも commit していない変更を残す。
        std::fs::write(t.join("a.txt"), "wip\n").unwrap();
        sh(&t, &["add", "a.txt"]);
        sh(&t, &["commit", "-qm", "wip"]);
        let wip = rev("HEAD");
        std::fs::write(t.join("fixed.txt"), "x\n").unwrap();
        let keep = paths_to_keep(&t, &before, "");
        let b = keep_commits_off_dev(&t, "s", &base, &keep, "keep").unwrap();
        assert_eq!(b, "auto-fix/s");
        assert_eq!(rev("dev"), base, "dev は回し始めた時点に戻る");
        assert_eq!(rev(&format!("{b}^")), wip, "開発役の commit はブランチに残る");
        assert_eq!(std::fs::read_to_string(t.join("a.txt")).unwrap(), "a\n");
        assert!(!t.join("fixed.txt").exists());
        assert_eq!(changed_paths(&t), before);
        // 変更が残っていなくても、commit だけでブランチに残す。
        std::fs::write(t.join("a.txt"), "wip2\n").unwrap();
        sh(&t, &["commit", "-qam", "wip2"]);
        let wip2 = rev("HEAD");
        let b2 = keep_commits_off_dev(&t, "s", &base, &[], "keep").unwrap();
        assert_eq!(b2, "auto-fix/s-2");
        assert_eq!(rev(&b2), wip2);
        assert_eq!(rev("dev"), base);
        // 回し始めた時点が祖先でなければ、何も変えない。
        let other = rev("auto-fix/s");
        assert!(keep_commits_off_dev(&t, "s", &other, &[], "keep").is_err());
        assert_eq!(rev("dev"), base);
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

    /// 印の文字列（差分に印そのものの行を足さないよう、つないで作る）。
    const IGN: &str = concat!("#[", "ignore");

    #[test]
    fn policy_reads_the_auto_merge_table_and_leans_to_asking() {
        let d = Policy::parse("script_dir = \"daihon\"\n");
        assert!(d.doc_edits);
        assert_eq!(d.ask_docs, vec!["CLAUDE.md", "AGENTS.md"]);
        assert!(d.skip_marks.iter().any(|m| m == IGN));
        assert!(!Policy::parse("[auto_merge]\ndoc_edits = false\n").doc_edits);
        assert!(!Policy::parse("[auto_merge]\ndoc_edits = \"yes\"\n").doc_edits, "真偽値でない値は false と同じ");
        assert!(!Policy::parse("auto_merge = 1\n").doc_edits);
        let p = Policy::parse("[auto_merge]\nask_docs = [\"docs/usage.md\", 3]\nskip_marks = \"@flaky\"\n");
        assert!(p.doc_edits);
        assert_eq!(p.ask_docs, vec!["CLAUDE.md", "AGENTS.md", "docs/usage.md"]);
        assert_eq!(p.skip_marks.len(), DEFAULT_SKIP_MARKS.len(), "並びでない値は無視する");
        let p = Policy::parse("[auto_merge]\nskip_marks = [\"@flaky\"]\n");
        assert_eq!(p.skip_marks.last().map(String::as_str), Some("@flaky"));
    }

    #[test]
    fn ask_docs_match_by_name_anywhere_or_by_place_from_the_root() {
        let p = Policy::parse("[auto_merge]\nask_docs = [\"docs/usage.md\"]\n");
        assert!(p.asks_doc("AGENTS.md"));
        assert!(p.asks_doc("desk/AGENTS.md"));
        assert!(p.asks_doc("Sakka/CLAUDE.md"));
        assert!(!p.asks_doc("agents.md"), "大文字と小文字は区別する");
        assert!(!p.asks_doc("MY_AGENTS.md"));
        assert!(p.asks_doc("docs/usage.md"));
        assert!(!p.asks_doc("x/docs/usage.md"));
        assert!(!p.asks_doc("notes.md"));
    }

    #[test]
    fn doc_edits_and_append_only_tests_route_to_merge() {
        let p = Policy::default();
        let row = |path: &str, kind: &str, a: u64, r: u64| serde_json::json!({"path":path,"kind":kind,"added":a,"removed":r});
        let list = |rows: Vec<serde_json::Value>| ClosingList::from_fix_json(&serde_json::json!({ "changed_existing": rows }));
        assert_eq!(ClosingList::default().route(&p), Route::Merge(vec![]));
        // 文書を足した・消した、テストに足した。
        let c = list(vec![row("docs/usage.md", "doc", 1, 0), row("notes.md", "doc", 0, 1), row("tests/test_cli.sh", "test", 1, 0)]);
        match c.route(&p) {
            Route::Merge(d) => assert_eq!(d.iter().map(|x| x.path.as_str()).collect::<Vec<_>>(), ["docs/usage.md", "notes.md", "tests/test_cli.sh"]),
            r => panic!("{r:?}"),
        }
        // doc_edits = false なら今までどおり聞く。
        assert!(matches!(c.route(&Policy::parse("[auto_merge]\ndoc_edits = false\n")), Route::Ask(_)));
        // 必ず聞く文書・行を消したテスト・ソースの中のテスト。
        for bad in [row("desk/AGENTS.md", "doc", 1, 0), row("CLAUDE.md", "doc", 0, 3), row("tests/t.sh", "test", 1, 1), row("src/lib.rs", "source_test", 1, 1)] {
            let c = list(vec![row("notes.md", "doc", 1, 0), bad.clone()]);
            match c.route(&p) {
                Route::Ask(items) => assert!(items.join(" ").contains(bad["path"].as_str().unwrap()), "{items:?}"),
                r => panic!("{bad} {r:?}"),
            }
        }
        // ほかの 4 つ・印・関数の中の行が出たら聞く。
        let more = |k: &str, v: serde_json::Value| {
            ClosingList::from_fix_json(&serde_json::json!({ "changed_existing": [row("notes.md", "doc", 1, 0)], k: v }))
        };
        for (k, v) in [
            ("passed_before_new", serde_json::json!(["a/s1-c1"])),
            ("changed_before_loop", serde_json::json!([row("README.md", "doc", 1, 0)])),
            ("git_moves", serde_json::json!([{"attempt":1,"repo":""}])),
            ("tools", serde_json::json!([{"name":"daihon","source_check":"different"}])),
            ("skip_marks_added", serde_json::json!([{"path":"src/lib.rs","mark":IGN,"line":"x"}])),
            ("lines_added_in_tests", serde_json::json!([{"path":"src/lib.rs","test":"one","line":"return;"}])),
        ] {
            assert!(matches!(more(k, v).route(&p), Route::Ask(_)), "{k}");
        }
        // 印だけ（文書もテストも変えていない）でも聞き、発見の文にファイルと印が入る。
        let c = ClosingList::from_fix_json(
            &serde_json::json!({"skip_marks_added":[{"path":"src/lib.rs","mark":IGN,"line":"x"}],"lines_added_in_tests":[{"path":"tests/test_math.py","test":"test_one","line":"return"}]}),
        );
        assert!(c.is_empty(), "今の欄の「空か」の意味は変えない");
        match c.route(&p) {
            Route::Ask(items) => {
                let t = items.join("\n");
                assert!(t.contains(&format!("src/lib.rs（{IGN}）")) && t.contains("tests/test_math.py（test_one）"), "{t}");
            }
            r => panic!("{r:?}"),
        }
    }
}

#[cfg(test)]
mod branches_merge_tests {
    use super::*;

    fn sh(dir: &Path, args: &[&str]) {
        let st = Command::new("git").arg("-C").arg(dir).args(args).status().unwrap();
        assert!(st.success(), "git {args:?}");
    }

    fn out(dir: &Path, args: &[&str]) -> String {
        let o = Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    }

    fn write(dir: &Path, p: &str, text: &str) {
        let f = dir.join(p);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, text).unwrap();
    }

    /// dev と、同じ dev から切ったブランチ。どちらも状態の記録 `d/state/s.json` を書き換える。
    fn repo() -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let t = std::fs::canonicalize(d.path()).unwrap();
        sh(&t, &["init", "-q", "-b", "dev"]);
        sh(&t, &["config", "user.name", "t"]);
        sh(&t, &["config", "user.email", "t@example.invalid"]);
        write(&t, "notes.md", "# notes\n");
        write(&t, "d/state/s.json", "{\"v\":0}\n");
        write(&t, "d/state/b.json", "{\"v\":0}\n");
        write(&t, "d/state/o.json", "{\"v\":0}\n");
        sh(&t, &["add", "-A"]);
        sh(&t, &["commit", "-qm", "base"]);
        sh(&t, &["checkout", "-q", "-b", "auto-fix/s"]);
        write(&t, "fixed.txt", "x\n");
        write(&t, "d/state/s.json", "{\"v\":\"branch\"}\n");
        write(&t, "d/state/b.json", "{\"v\":\"branch\"}\n");
        sh(&t, &["add", "-A"]);
        sh(&t, &["commit", "-qm", "fix"]);
        sh(&t, &["checkout", "-q", "dev"]);
        write(&t, "other.txt", "other\n");
        write(&t, "d/state/s.json", "{\"v\":\"dev\"}\n");
        write(&t, "d/state/o.json", "{\"v\":\"dev\"}\n");
        sh(&t, &["add", "-A"]);
        sh(&t, &["commit", "-qm", "other"]);
        (d, t)
    }

    fn no_worktrees_left(t: &Path) {
        assert_eq!(out(t, &["worktree", "list", "--porcelain"]).lines().filter(|l| l.starts_with("worktree ")).count(), 1);
    }

    #[test]
    fn state_files_are_taken_by_rule_and_rechecked_records_go_into_the_merge() {
        let (_d, t) = repo();
        assert!(product_conflicts(&t, "auto-fix/s", "d/state/").unwrap().is_empty());
        let recheck = |w: &Path| -> Result<Recheck, String> {
            // 入れたあとの中身: 状態の記録は決まりのとおり、製品のファイルは両方。
            assert_eq!(std::fs::read_to_string(w.join("d/state/s.json")).unwrap(), "{\"v\":\"dev\"}\n");
            assert_eq!(std::fs::read_to_string(w.join("d/state/b.json")).unwrap(), "{\"v\":\"branch\"}\n");
            assert_eq!(std::fs::read_to_string(w.join("d/state/o.json")).unwrap(), "{\"v\":\"dev\"}\n");
            assert!(w.join("fixed.txt").exists() && w.join("other.txt").exists());
            std::fs::write(w.join("d/state/s.json"), "{\"v\":\"rechecked\"}\n").unwrap();
            std::fs::write(w.join("stray.txt"), "x\n").unwrap();
            Ok(Recheck::default())
        };
        let m = merge_with_recheck(&t, "auto-fix/s", "d/state/", "Merge", &recheck).unwrap();
        assert_eq!(out(&t, &["rev-parse", "dev"]), m);
        assert_eq!(out(&t, &["log", "-1", "--format=%P", "dev"]).split_whitespace().count(), 2);
        assert_eq!(out(&t, &["show", "dev:d/state/s.json"]), "{\"v\":\"rechecked\"}");
        let files = out(&t, &["ls-tree", "-r", "--name-only", "dev"]);
        assert!(files.contains("fixed.txt") && files.contains("other.txt") && !files.contains("stray.txt"), "{files}");
        assert_eq!(out(&t, &["status", "--porcelain"]), "");
        assert_eq!(std::fs::read_to_string(t.join("d/state/s.json")).unwrap(), "{\"v\":\"rechecked\"}\n");
        no_worktrees_left(&t);
    }

    #[test]
    fn a_failing_recheck_leaves_dev_and_the_worktree_as_they_were() {
        let (_d, t) = repo();
        let dev = out(&t, &["rev-parse", "dev"]);
        let recheck = |_: &Path| -> Result<Recheck, String> {
            Ok(Recheck { unpassed: vec!["s/s2-c1".into()], regressed: vec![] })
        };
        let e = merge_with_recheck(&t, "auto-fix/s", "d/state/", "Merge", &recheck).unwrap_err();
        assert_eq!(e, MergeError::Recheck { unpassed: vec!["s/s2-c1".into()], regressed: vec![] });
        assert_eq!(out(&t, &["rev-parse", "dev"]), dev);
        assert_eq!(out(&t, &["status", "--porcelain"]), "");
        assert!(!t.join(".git/MERGE_HEAD").exists());
        no_worktrees_left(&t);
    }

    #[test]
    fn product_conflicts_are_reported_without_touching_anything() {
        let (_d, t) = repo();
        std::fs::write(t.join("notes.md"), "# notes\nother\n").unwrap();
        sh(&t, &["commit", "-qam", "same line"]);
        sh(&t, &["checkout", "-q", "auto-fix/s"]);
        std::fs::write(t.join("notes.md"), "# notes\nmore\n").unwrap();
        sh(&t, &["commit", "-qam", "more"]);
        sh(&t, &["checkout", "-q", "dev"]);
        let dev = out(&t, &["rev-parse", "dev"]);
        assert_eq!(product_conflicts(&t, "auto-fix/s", "d/state/").unwrap(), vec!["notes.md"]);
        let called = std::cell::Cell::new(false);
        let recheck = |_: &Path| -> Result<Recheck, String> {
            called.set(true);
            Ok(Recheck::default())
        };
        let e = merge_with_recheck(&t, "auto-fix/s", "d/state/", "Merge", &recheck).unwrap_err();
        assert_eq!(e, MergeError::Conflict(vec!["notes.md".into()]));
        assert!(!called.get());
        assert_eq!(out(&t, &["rev-parse", "dev"]), dev);
        assert_eq!(out(&t, &["status", "--porcelain"]), "");
        no_worktrees_left(&t);
    }

    #[test]
    fn state_prefix_joins_the_root_and_the_script_dir() {
        assert_eq!(state_prefix("", "daihon"), "daihon/state/");
        assert_eq!(state_prefix("sub/", "/docs/daihon/"), "sub/docs/daihon/state/");
    }
}

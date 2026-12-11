//! 修正ループの締めに出す、読む人への手がかり（Gekidan の `fix-review-hints`）。
//!
//! 判定「merge してよい」は、台本のチェックが落ちていないことだけを言い、差分の中身は見ない。
//! そこで、判定とは別に次の 3 つを並べる（判定は変えない）。
//!
//! * 修正ループを始めた時点で通っていた自動のチェック（直しの証拠にならない）。
//! * 始めた時点で確かめていなかった（記録が無い・検証待ち・定義が変わった）のに、作業のあとの
//!   見張りで初めて通った自動のチェック。
//!   通っていたもののうち、今回足した・変えたチェック（いまの定義での最初の記録が、最後に
//!   merge した時点の控えより新しい）には印を付ける。
//! * 修正ループを始めた時点の中身（HEAD と commit していない変更。リポジトリのルートと
//!   サブモジュールごと）と比べて変わった、前からあった文書とテストのファイル（名前と場所で
//!   見分ける）と、ソースの中のテストの行を消した・変えたファイル（見当。Rust の `#[cfg(test)]` の
//!   `mod`・`#[test]` の関数の中の行と、どの言語でも `assert` を含む行）。開発役が commit した
//!   書き換えも出る（[`LoopStart`]）。
//! * 修正ループを始めた時点で commit していない変更があった、前からあった文書とテスト
//!   （そのときの HEAD と比べた行数。開発役の変更ではないので別の欄に分ける）。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use daihon_core::derive::CheckView;
use daihon_core::{status_report, CheckStatus, Mode, Project, Status};
use serde::Serialize;

/// 修正ループを始めた時点の、担当になりうるシナリオの自動のチェックの状態。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChecksBefore {
    /// 通っていた（通った記録があり、定義も変わっていない）。`<シナリオ>/<チェック>`。
    pub passed: BTreeSet<String>,
    /// 確かめていなかった（記録が無い・検証待ち・定義が変わった）。`<シナリオ>/<チェック>`。
    pub unchecked: BTreeSet<String>,
    /// 通っていたもののうち、今回足した・変えたもの（いまの定義のハッシュでの最初の記録の日時が、
    /// 最後に merge した時点の控えの日時より新しい）。控えが無ければ空。
    pub new: BTreeSet<String>,
}

impl ChecksBefore {
    /// いまの台本の、自動のチェックの状態を控える（見送りのシナリオは除く）。今回足した・変えた
    /// チェックは見分けない。
    pub fn capture(project: &Project) -> Self {
        Self::capture_with_merged_at(project, None)
    }

    /// [`ChecksBefore::capture`] に、最後に merge した時点の控えの日時（`merged-baseline.json` の
    /// `at`。この修正ループが書き換える前の値）を足したもの。日時が無い・読めないときは、
    /// 今回足した・変えたチェックを見分けない。
    pub fn capture_with_merged_at(project: &Project, merged_at: Option<&str>) -> Self {
        let merged_at = merged_at.and_then(parse_at);
        let mut b = Self::default();
        for (id, c) in auto_checks(project) {
            match c.status {
                CheckStatus::Passed => {
                    if merged_at.is_some_and(|m| first_current_record_at(&c).is_some_and(|f| f > m)) {
                        b.new.insert(id.clone());
                    }
                    b.passed.insert(id);
                }
                CheckStatus::Pending | CheckStatus::Stale => {
                    b.unchecked.insert(id);
                }
                CheckStatus::Failed => {}
            }
        }
        b
    }
}

/// 最後に merge した時点の控え（`.kantoku/merged-baseline.json`）の日時を読む（無い・読めなければ `None`）。
/// 修正ループが控えを書き換える前に読む。
pub fn read_merged_at(root: &Path) -> Option<String> {
    let text = std::fs::read_to_string(root.join(super::recheck::MERGED_BASELINE_FILE)).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    let at = v.get("at")?.as_str()?.to_string();
    parse_at(&at).map(|_| at)
}

fn parse_at(s: &str) -> Option<chrono::DateTime<chrono::FixedOffset>> {
    chrono::DateTime::parse_from_rfc3339(s.trim()).ok()
}

/// いまの定義のハッシュでの最初の記録（`result` と `history` のうち、いまの記録と同じハッシュの
/// 一番古いもの）の日時。同じハッシュの記録に日時の無い・読めないものがあれば、古さが分からない
/// ので `None`。通っているチェックだけに使う（いまの記録のハッシュがいまの定義のハッシュ）。
fn first_current_record_at(c: &CheckView) -> Option<chrono::DateTime<chrono::FixedOffset>> {
    let cur = c.record.as_ref()?;
    let mut first = None;
    for r in std::iter::once(cur).chain(c.history.iter()).filter(|r| r.def_hash == cur.def_hash) {
        let at = parse_at(r.at.as_deref()?)?;
        if first.is_none_or(|f| at < f) {
            first = Some(at);
        }
    }
    first
}

fn auto_checks(project: &Project) -> Vec<(String, CheckView)> {
    let report = status_report(&project.script);
    let mut out = Vec::new();
    for v in report.scenarios.iter().filter(|v| v.status != Status::Declined) {
        for c in v.steps.iter().flat_map(|s| &s.checks).filter(|c| c.mode == Mode::Auto) {
            out.push((format!("{}/{}", v.id, c.id), c.clone()));
        }
    }
    out
}

fn auto_statuses(project: &Project) -> Vec<(String, CheckStatus)> {
    auto_checks(project).into_iter().map(|(id, c)| (id, c.status)).collect()
}

/// 前からあったファイルのうち、文書かテストか（名前と場所で見分ける）、ソースの中のテストの行を
/// 消した・変えたものか（見当）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    Doc,
    Test,
    SourceTest,
}

impl FileKind {
    pub fn label_ja(self) -> &'static str {
        match self {
            FileKind::Doc => "文書",
            FileKind::Test => "テスト",
            FileKind::SourceTest => "ソースの中のテスト",
        }
    }
}

/// commit していない変更のある、前からあった文書かテストのファイル（ソースの中のテストを含む）1 つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChangedFile {
    /// 親のリポジトリのルートからの場所（サブモジュールの中は `Sakka/README.md` の形）。
    pub path: String,
    pub kind: FileKind,
    pub added: u64,
    pub removed: u64,
}

/// 締めに出す手がかり。`kantoku fix --json` の出力の上の段に並ぶ。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ReviewHints {
    /// 担当のシナリオの自動のチェックのうち、修正ループを始めた時点で通っていたもの。
    pub passed_before: Vec<String>,
    /// `passed_before` のうち、今回足した・変えたもの（印を付ける）。無ければ空。
    pub passed_before_new: Vec<String>,
    /// 修正ループを始めた時点で確かめていなかったのに、作業のあとの見張りで初めて通ったもの。
    pub unchecked_before: Vec<String>,
    /// 開発役が変えた前からあった文書とテスト（修正ループを始めた時点の中身と比べる。
    /// commit した書き換えも含む）。
    pub changed_existing: Vec<ChangedFile>,
    /// 修正ループを始めた時点で commit していない変更があった前からあった文書とテスト
    /// （そのときの HEAD と比べた行数）。無ければ空。
    pub changed_before_loop: Vec<ChangedFile>,
}

/// 修正ループを始めた時点の控え（締めの「開発役が変えた前からある文書とテスト」の比べる元）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoopStart {
    /// リポジトリ（親のルートからの場所。ルートは空）ごとの、始めた時点の中身の tree
    /// （HEAD に、追跡しているファイルの commit していない変更を足したもの）。
    trees: Vec<(PathBuf, String)>,
    /// 始めた時点で commit していない変更があった前からあった文書とテスト（HEAD と比べた行数）。
    pub before_loop: Vec<ChangedFile>,
}

impl LoopStart {
    /// いまの作業中のフォルダ（サブモジュールの中も）の中身を控える。git の管理下になければ空
    /// （そのときの締めの一覧も空）。ブランチ・index・作業中のフォルダは変えない（一時の index で
    /// tree を書くだけ）。
    pub fn capture(root: &Path, script_dir: &str) -> Self {
        let mut trees = Vec::new();
        collect_trees(root, Path::new(""), &mut trees, 0);
        Self { trees, before_loop: changed_existing(root, script_dir) }
    }

    fn base_for(&self, rel: &Path) -> Option<String> {
        self.trees.iter().find(|(p, _)| p == rel).map(|(_, t)| t.clone())
    }
}

/// `dir` のリポジトリの、いまの中身の tree（HEAD に、追跡しているファイルの commit していない
/// 変更を足したもの）を、一時の index で書く。
fn worktree_tree(dir: &Path) -> Option<String> {
    let git_dir = git(dir, &["rev-parse", "--absolute-git-dir"])?;
    let index = PathBuf::from(git_dir.trim()).join(format!("kantoku-loop-start-{}.index", std::process::id()));
    let _ = std::fs::remove_file(&index);
    let with_index = |args: &[&str]| -> Option<String> {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env("GIT_INDEX_FILE", &index)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    let tree = with_index(&["read-tree", "HEAD"])
        .and_then(|_| with_index(&["add", "-u", "--", "."]))
        .and_then(|_| with_index(&["write-tree"]));
    let _ = std::fs::remove_file(&index);
    tree.filter(|t| !t.is_empty())
}

fn collect_trees(dir: &Path, at: &Path, out: &mut Vec<(PathBuf, String)>, depth: usize) {
    if depth > 4 {
        return;
    }
    let Some(tree) = worktree_tree(dir) else { return };
    out.push((at.to_path_buf(), tree));
    for p in submodules(dir) {
        let sub = dir.join(&p);
        if sub.join(".git").exists() {
            collect_trees(&sub, &at.join(&p), out, depth + 1);
        }
    }
}

/// `dir` のリポジトリのサブモジュール（ls-files のモード 160000）の場所。
fn submodules(dir: &Path) -> Vec<String> {
    let Some(listing) = git(dir, &["ls-files", "-s", "-z", "--", "."]) else { return Vec::new() };
    listing
        .split('\0')
        .filter(|s| s.starts_with("160000 "))
        .filter_map(|rec| rec.split_once('\t').map(|(_, p)| p.to_string()))
        .collect()
}

/// 一覧に載せるものの説明（端末で使う）。
pub const NAME_RULE_NOTE: &str =
    "名前と場所で見分けた文書とテストと、ソースの中のテストの行（#[cfg(test)] の mod・#[test] の関数の中、assert を含む行）を消した・変えたもの。ソースの中のテストは見当";

/// 開発役が変えた前からある文書とテストの、比べる元の説明（端末で使う）。
pub const CHANGED_RULE_NOTE: &str = "修正ループを始めた時点の中身と比べた変更。commit したものも含む";

/// 今回足した・変えたチェックの印。
pub const NEW_MARK: &str = "（今回足した・変えた）";

/// 印の付いたチェックがあるときに出す 1 文。
pub const NEW_NOTE: &str = "  「今回足した・変えた」の印の付いたチェックは、直す前から通っているので、直しの前後を見分けているか確かめてください\n";

impl ReviewHints {
    /// 修正ループのあと（作業のあとの見張りの記録が入ったあと）に組み立てる。
    pub fn build(root: &Path, project: &Project, scenario: &str, before: &ChecksBefore, start: &LoopStart) -> Self {
        let prefix = format!("{scenario}/");
        let passed_before: Vec<String> = before.passed.iter().filter(|id| id.starts_with(&prefix)).cloned().collect();
        let passed_before_new: Vec<String> = passed_before.iter().filter(|id| before.new.contains(*id)).cloned().collect();
        let now = auto_statuses(project);
        let unchecked_before: Vec<String> = now
            .into_iter()
            .filter(|(id, st)| id.starts_with(&prefix) && *st == CheckStatus::Passed && before.unchecked.contains(id))
            .map(|(id, _)| id)
            .collect();
        Self {
            passed_before,
            passed_before_new,
            unchecked_before,
            changed_existing: changed_existing_since(root, &project.script.dir, start),
            changed_before_loop: start.before_loop.clone(),
        }
    }

    /// 端末に出す文（判定の行と次の一手の行より前に置く）。
    pub fn render_text(&self) -> String {
        let list = |v: &[String]| if v.is_empty() { "無し".to_string() } else { v.join(", ") };
        let mut o = String::new();
        let passed: Vec<String> = self
            .passed_before
            .iter()
            .map(|id| if self.passed_before_new.contains(id) { format!("{id}{NEW_MARK}") } else { id.clone() })
            .collect();
        o.push_str(&format!("  修正ループを始めた時点で通っていたチェック（直しの証拠にはならない）: {}\n", list(&passed)));
        if self.passed_before.iter().any(|id| self.passed_before_new.contains(id)) {
            o.push_str(NEW_NOTE);
        }
        o.push_str(&format!(
            "  修正ループを始めた時点で確かめていなかったのに、作業のあとの見張りで初めて通ったチェック: {}\n",
            list(&self.unchecked_before)
        ));
        if self.changed_existing.is_empty() {
            o.push_str(&format!("  開発役が変えた前からある文書とテスト（{CHANGED_RULE_NOTE}。{NAME_RULE_NOTE}）: 無し\n"));
        } else {
            o.push_str(&format!(
                "  開発役が変えた前からある文書とテスト（{CHANGED_RULE_NOTE}。{NAME_RULE_NOTE}）: {} 件\n",
                self.changed_existing.len()
            ));
            for f in &self.changed_existing {
                o.push_str(&format!("    - {}（{}） +{} -{}\n", f.path, f.kind.label_ja(), f.added, f.removed));
            }
        }
        if !self.changed_before_loop.is_empty() {
            o.push_str(&format!(
                "  ループの前から commit していない変更があった前からある文書とテスト（開発役の変更ではない。そのときの HEAD と比べた行数）: {} 件\n",
                self.changed_before_loop.len()
            ));
            for f in &self.changed_before_loop {
                o.push_str(&format!("    - {}（{}） +{} -{}\n", f.path, f.kind.label_ja(), f.added, f.removed));
            }
        }
        o
    }
}

/// 名前と場所から、文書かテストかを見分ける（どちらでもなければ `None`）。
pub fn classify(rel: &Path) -> Option<FileKind> {
    let name = rel.file_name()?.to_string_lossy().to_string();
    let dirs: Vec<String> = rel
        .parent()
        .map(|p| p.components().map(|c| c.as_os_str().to_string_lossy().to_string()).collect())
        .unwrap_or_default();
    let in_dir = |d: &str| dirs.iter().any(|x| x == d);
    if in_dir("tests")
        || in_dir("test")
        || name.contains("_test.")
        || name.contains(".test.")
        || name.contains("_spec.")
        || name.starts_with("test_")
    {
        return Some(FileKind::Test);
    }
    if name.starts_with("README") || name.ends_with(".md") || in_dir("docs") {
        return Some(FileKind::Doc);
    }
    None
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

/// `root` の作業中のフォルダ（サブモジュールの中も）の commit していない変更のうち、
/// 前からあった文書とテスト。台本ディレクトリ（`state/` を含む）と `.kantoku/` の中は除く。
/// git の管理下になければ空。
pub fn changed_existing(root: &Path, script_dir: &str) -> Vec<ChangedFile> {
    changed_against(root, script_dir, &|_| Some("HEAD".to_string()))
}

/// `root` の作業中のフォルダ（サブモジュールの中も）を、修正ループを始めた時点の中身 `start` と
/// 比べて変わった、前からあった（始めた時点にあった）文書とテスト。開発役が commit した書き換えも、
/// commit していない書き換えも出る。始めた時点に無かったサブモジュールには降りない。
pub fn changed_existing_since(root: &Path, script_dir: &str, start: &LoopStart) -> Vec<ChangedFile> {
    changed_against(root, script_dir, &|rel| start.base_for(rel))
}

fn changed_against(root: &Path, script_dir: &str, base: &dyn Fn(&Path) -> Option<String>) -> Vec<ChangedFile> {
    let script_dir: PathBuf =
        Path::new(script_dir.trim_end_matches('/')).components().filter(|c| !matches!(c, std::path::Component::CurDir)).collect();
    let skip = |rel: &Path| -> bool {
        (!script_dir.as_os_str().is_empty() && rel.starts_with(&script_dir)) || rel.starts_with(".kantoku")
    };
    let mut out = Vec::new();
    collect(root, Path::new(""), &skip, base, &mut out, 0);
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

/// `dir`（親のルートからの場所が `at`）のリポジトリの、比べる元 `base(at)` からの変更を集め、
/// サブモジュールにも降りる。
fn collect(
    dir: &Path,
    at: &Path,
    skip: &dyn Fn(&Path) -> bool,
    base: &dyn Fn(&Path) -> Option<String>,
    out: &mut Vec<ChangedFile>,
    depth: usize,
) {
    if depth > 4 {
        return;
    }
    let Some(rev) = base(at) else { return };
    // 前からあったファイル（比べる元にある）の、変えたものと消したものだけ。新しく足したものは出ない。
    let Some(numstat) = git(
        dir,
        &["diff", &rev, "--numstat", "-z", "--no-renames", "--diff-filter=MD", "--ignore-submodules=all", "--relative", "--", "."],
    ) else {
        return;
    };
    for rec in numstat.split('\0').filter(|s| !s.is_empty()) {
        let mut parts = rec.splitn(3, '\t');
        let (Some(a), Some(r), Some(p)) = (parts.next(), parts.next(), parts.next()) else { continue };
        let rel = at.join(p);
        if skip(&rel) {
            continue;
        }
        let kind = match classify(Path::new(p)) {
            Some(k) => k,
            // 名前と場所ではどちらでもない: ソースの中のテストの行を消した・変えたかを見当で見る。
            None if a != "-" && touches_source_test(dir, p, &rev) => FileKind::SourceTest,
            None => continue,
        };
        out.push(ChangedFile {
            path: rel.to_string_lossy().replace('\\', "/"),
            kind,
            added: a.parse().unwrap_or(0),
            removed: r.parse().unwrap_or(0),
        });
    }
    // サブモジュール（ls-files のモード 160000）の中に降りる。
    for p in submodules(dir) {
        let rel = at.join(&p);
        if skip(&rel) {
            continue;
        }
        let sub = dir.join(&p);
        if sub.join(".git").exists() {
            collect(&sub, &rel, skip, base, out, depth + 1);
        }
    }
}

/// `dir` のリポジトリの前からあったファイル `p`（`dir` からの場所）の、比べる元 `rev` からの変更で、
/// 元のファイルのソースの中のテストの行（[`source_test_lines`]）を消した・変えたか。
fn touches_source_test(dir: &Path, p: &str, rev: &str) -> bool {
    let Some(original) = git(dir, &["show", &format!("{rev}:./{p}")]) else { return false };
    let Some(diff) = git(
        dir,
        &[
            "diff",
            rev,
            "-U0",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--ignore-submodules=all",
            "--",
            &format!(":(literal){p}"),
        ],
    ) else {
        return false;
    };
    let removed = removed_old_lines(&diff);
    if removed.is_empty() {
        return false;
    }
    let hits = source_test_lines(&original, p.ends_with(".rs"));
    removed.iter().any(|n| hits.contains(n))
}

/// 足した行に、テストを飛ばす・止める印があったもの 1 つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkipMarkAdded {
    /// 親のリポジトリのルートからの場所。
    pub path: String,
    /// 当たった印。
    pub mark: String,
    /// 足した行の文（前後の空白を除く）。
    pub line: String,
}

/// 前からあるテストの関数の中に足した行 1 つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LineAddedInTest {
    /// 親のリポジトリのルートからの場所。
    pub path: String,
    /// テストの関数の名前。
    pub test: String,
    /// 足した行の文（前後の空白を除く）。
    pub line: String,
}

/// 締めに足す、足しただけでテストを弱められる直しの見張り（Gekidan の `daemon-merge-doc-edits` の r4・r12）。
/// 判定には使わない。`--json` では `skip_marks_added`・`lines_added_in_tests` として上の段に並ぶ。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct TestGuard {
    /// 足した行にテストを飛ばす・止める印があるもの（修正ループを始めた時点にあったファイルだけ。
    /// 文書と、台本ディレクトリと `.kantoku/` の中を除く）。
    pub skip_marks_added: Vec<SkipMarkAdded>,
    /// 前からあるテストの関数の中に足した行（対象のファイルは `skip_marks_added` と同じ）。
    pub lines_added_in_tests: Vec<LineAddedInTest>,
}

/// 印の項目の見出し。
pub const SKIP_MARKS_HEADING: &str = "足した行にテストを飛ばす・止める印があるファイル";
/// 前からあるテストの関数の中に足した行の項目の見出し。
pub const LINES_IN_TESTS_HEADING: &str = "前からあるテストの関数の中に足した行があるファイル";

impl TestGuard {
    /// `root` の作業中のフォルダ（サブモジュールの中も）を修正ループを始めた時点の中身 `start` と比べ、
    /// 前からあったファイルに開発役が足した行を見る。`marks` は印の一覧（`.daihon.toml` の `[auto_merge]`）。
    pub fn build(root: &Path, script_dir: &str, start: &LoopStart, marks: &[String]) -> Self {
        let script_dir: PathBuf =
            Path::new(script_dir.trim_end_matches('/')).components().filter(|c| !matches!(c, std::path::Component::CurDir)).collect();
        let skip = |rel: &Path| -> bool {
            (!script_dir.as_os_str().is_empty() && rel.starts_with(&script_dir)) || rel.starts_with(".kantoku")
        };
        let mut files = Vec::new();
        collect_added(root, Path::new(""), &skip, &|rel| start.base_for(rel), &mut files, 0);
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let mut g = Self::default();
        for f in &files {
            for (_, text) in &f.lines {
                for m in marks {
                    if has_mark(text, m) {
                        g.skip_marks_added.push(SkipMarkAdded { path: f.path.clone(), mark: m.clone(), line: text.trim().to_string() });
                    }
                }
            }
            let kind = classify(Path::new(&f.in_repo));
            let Some(lang) = test_lang(&f.in_repo, kind == Some(FileKind::Test)) else { continue };
            let Ok(now) = std::fs::read_to_string(f.dir.join(&f.in_repo)) else { continue };
            let before = git(&f.dir, &["show", &format!("{}:./{}", f.rev, f.in_repo)]).unwrap_or_default();
            let old_names: BTreeSet<String> = test_fns(&before, lang).into_iter().map(|t| t.name).collect();
            let fns: Vec<TestFn> = test_fns(&now, lang).into_iter().filter(|t| old_names.contains(&t.name)).collect();
            for (n, text) in &f.lines {
                if let Some(t) = fns.iter().find(|t| *n > t.start && *n <= t.end) {
                    g.lines_added_in_tests.push(LineAddedInTest { path: f.path.clone(), test: t.name.clone(), line: text.trim().to_string() });
                }
            }
        }
        g
    }

    pub fn is_empty(&self) -> bool {
        self.skip_marks_added.is_empty() && self.lines_added_in_tests.is_empty()
    }

    /// 端末に出す文（何も無ければ空）。
    pub fn render_text(&self) -> String {
        let mut o = String::new();
        if !self.skip_marks_added.is_empty() {
            o.push_str(&format!(
                "  {SKIP_MARKS_HEADING}（修正ループを始めた時点にあったファイルに開発役が足した行。判定は変えない。デーモンは聞く）: {} 件\n",
                self.skip_marks_added.len()
            ));
            for s in &self.skip_marks_added {
                o.push_str(&format!("    - {}: {} … {}\n", s.path, s.mark, s.line));
            }
        }
        if !self.lines_added_in_tests.is_empty() {
            o.push_str(&format!(
                "  {LINES_IN_TESTS_HEADING}（見当。判定は変えない。デーモンは聞く）: {} 件\n",
                self.lines_added_in_tests.len()
            ));
            for s in &self.lines_added_in_tests {
                o.push_str(&format!("    - {}（関数 {}）: {}\n", s.path, s.test, s.line));
            }
        }
        o
    }
}

/// 前からあったファイル 1 つの、足した行。
struct AddedLines {
    /// そのファイルのあるリポジトリ。
    dir: PathBuf,
    /// `dir` からの場所。
    in_repo: String,
    /// 親のルートからの場所。
    path: String,
    /// 比べる元（始めた時点の tree）。
    rev: String,
    /// (いまのファイルでの行番号（1 始まり）, 文)
    lines: Vec<(usize, String)>,
}

fn collect_added(
    dir: &Path,
    at: &Path,
    skip: &dyn Fn(&Path) -> bool,
    base: &dyn Fn(&Path) -> Option<String>,
    out: &mut Vec<AddedLines>,
    depth: usize,
) {
    if depth > 4 {
        return;
    }
    let Some(rev) = base(at) else { return };
    // 前からあったファイル（比べる元にある）の、変えたものだけ（足したものと消したものは除く）。
    if let Some(diff) = git(
        dir,
        &[
            "-c",
            "core.quotePath=false",
            "diff",
            &rev,
            "-U0",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--diff-filter=M",
            "--ignore-submodules=all",
            "--relative",
            "--",
            ".",
        ],
    ) {
        for (p, lines) in added_lines(&diff) {
            let rel = at.join(&p);
            if skip(&rel) || classify(Path::new(&p)) == Some(FileKind::Doc) || lines.is_empty() {
                continue;
            }
            out.push(AddedLines {
                dir: dir.to_path_buf(),
                in_repo: p,
                path: rel.to_string_lossy().replace('\\', "/"),
                rev: rev.clone(),
                lines,
            });
        }
    }
    for p in submodules(dir) {
        let rel = at.join(&p);
        if skip(&rel) {
            continue;
        }
        let sub = dir.join(&p);
        if sub.join(".git").exists() {
            collect_added(&sub, &rel, skip, base, out, depth + 1);
        }
    }
}

/// `git diff -U0` の出力から、ファイルごとの足した行（新しいファイルでの行番号と文）を集める。
pub fn added_lines(diff: &str) -> Vec<(String, Vec<(usize, String)>)> {
    let mut out: Vec<(String, Vec<(usize, String)>)> = Vec::new();
    let mut header = true;
    let mut current: Option<usize> = None;
    let mut new_no = 0usize;
    for line in diff.lines() {
        if line.starts_with("diff --git ") {
            header = true;
            current = None;
            continue;
        }
        if header {
            if let Some(p) = line.strip_prefix("+++ ") {
                current = p.strip_prefix("b/").map(|p| {
                    out.push((p.to_string(), Vec::new()));
                    out.len() - 1
                });
                continue;
            } else if line.starts_with("@@ ") {
                header = false;
            } else {
                continue;
            }
        }
        if let Some(rest) = line.strip_prefix("@@ ") {
            // `@@ -a,b +c,d @@`
            let new = rest.split(' ').find(|w| w.starts_with('+')).unwrap_or("+0");
            let start = new.trim_start_matches('+').split(',').next().unwrap_or("0");
            new_no = start.parse().unwrap_or(0);
            continue;
        }
        if let Some(text) = line.strip_prefix('+') {
            if let Some(i) = current {
                out[i].1.push((new_no, text.to_string()));
            }
            new_no += 1;
        } else if line.starts_with(' ') {
            new_no += 1;
        }
    }
    out
}

/// 行 `line` に印 `mark` があるか。印が英字で始まるときは、すぐ前の文字が英数字・`_`・`.` でない
/// ところ（行の頭か、空白・記号のあと）だけに当たる。
pub fn has_mark(line: &str, mark: &str) -> bool {
    if mark.is_empty() {
        return false;
    }
    let alpha = mark.chars().next().is_some_and(|c| c.is_alphabetic());
    let mut from = 0;
    while let Some(i) = line[from..].find(mark) {
        let at = from + i;
        let prev = line[..at].chars().next_back();
        if !alpha || !prev.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.') {
            return true;
        }
        from = at + mark.chars().next().map(|c| c.len_utf8()).unwrap_or(1);
    }
    false
}

/// テストの関数の見当を付ける言語。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestLang {
    Rust,
    Python,
    Js,
    Go,
}

/// ファイルの場所から、テストの関数の見当を付ける言語を決める（`.rs` はソースもテストのファイルも、
/// ほかはテストのファイル（`is_test_file`）だけ）。
pub fn test_lang(p: &str, is_test_file: bool) -> Option<TestLang> {
    let name = p.rsplit('/').next().unwrap_or(p);
    if name.ends_with(".rs") {
        return Some(TestLang::Rust);
    }
    if !is_test_file {
        return None;
    }
    if name.ends_with(".py") {
        Some(TestLang::Python)
    } else if [".js", ".jsx", ".ts", ".tsx", ".mjs", ".cjs"].iter().any(|e| name.ends_with(e)) {
        Some(TestLang::Js)
    } else if name.ends_with("_test.go") {
        Some(TestLang::Go)
    } else {
        None
    }
}

/// テストの関数 1 つの見当（行番号は 1 始まり。`start` は関数の頭の行、`end` は終わりの行）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestFn {
    pub name: String,
    pub start: usize,
    pub end: usize,
}

/// `lines[i]` の `col` 文字目（バイト）から数えて、最初の `{` に対応する `}` の行（0 始まり）。
/// `{` より前に `;` があれば本体が無いので `None`。閉じなければ最後の行。
fn brace_end(lines: &[&str], i: usize, col: usize) -> Option<usize> {
    let mut depth = 0i64;
    let mut opened = false;
    for (j, l) in lines.iter().enumerate().skip(i) {
        let s = if j == i { l.get(col..).unwrap_or("") } else { l };
        for ch in s.chars() {
            match ch {
                '{' => {
                    depth += 1;
                    opened = true;
                }
                '}' if opened => {
                    depth -= 1;
                    if depth <= 0 {
                        return Some(j);
                    }
                }
                ';' if !opened => return None,
                _ => {}
            }
        }
    }
    opened.then(|| lines.len().saturating_sub(1))
}

/// 識別子（英数字と `_`）を頭から取る。
fn ident(s: &str) -> String {
    s.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect()
}

/// Rust の属性（`#[` の行）がテストの属性か（`#[test]` か、最後の部分が `test` の属性）。
/// テストの属性なら、属性のあとの残りの文を返す。
fn rust_test_attr(t: &str) -> Option<&str> {
    let body = t.strip_prefix("#[")?;
    let close = body.find(']')?;
    let inner = &body[..close];
    let path = inner.split('(').next().unwrap_or("").trim();
    let last = path.rsplit("::").next().unwrap_or("").trim();
    (last == "test").then(|| body[close + 1..].trim())
}

/// `text` の中のテストの関数の見当（[`TestLang`] ごと。文字列やコメントの中の括弧は見分けない）。
pub fn test_fns(text: &str, lang: TestLang) -> Vec<TestFn> {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::new();
    match lang {
        TestLang::Rust => {
            let mut want = false;
            for (i, line) in lines.iter().enumerate() {
                let mut t = line.trim();
                if let Some(rest) = rust_test_attr(t) {
                    want = true;
                    if rest.is_empty() {
                        continue;
                    }
                    t = rest;
                }
                if !want {
                    continue;
                }
                if t.is_empty() || t.starts_with("#[") || t.starts_with("//") {
                    continue;
                }
                want = false;
                let words: Vec<&str> = t.split_whitespace().collect();
                let Some(k) = words.iter().take(6).position(|w| *w == "fn") else { continue };
                let name = words.get(k + 1).map(|w| ident(w)).unwrap_or_default();
                if name.is_empty() {
                    continue;
                }
                let col = line.find("fn ").unwrap_or(0);
                if let Some(end) = brace_end(&lines, i, col) {
                    out.push(TestFn { name, start: i + 1, end: end + 1 });
                }
            }
        }
        TestLang::Python => {
            let indent = |l: &str| l.len() - l.trim_start().len();
            for (i, line) in lines.iter().enumerate() {
                let t = line.trim_start();
                let after_async = t
                    .strip_prefix("async")
                    .filter(|r| r.starts_with(char::is_whitespace))
                    .map(|r| r.trim_start())
                    .unwrap_or(t);
                let Some(rest) = after_async.strip_prefix("def ") else { continue };
                let rest = rest.trim_start();
                if !rest.starts_with("test") {
                    continue;
                }
                let name = ident(rest);
                let me = indent(line);
                let end = lines
                    .iter()
                    .enumerate()
                    .skip(i + 1)
                    .find(|(_, l)| !l.trim().is_empty() && indent(l) <= me)
                    .map(|(j, _)| j)
                    .unwrap_or(lines.len());
                out.push(TestFn { name, start: i + 1, end });
            }
        }
        TestLang::Js => {
            for (i, line) in lines.iter().enumerate() {
                let t = line.trim_start();
                let Some(args) = t.strip_prefix("it(").or_else(|| t.strip_prefix("test(")) else { continue };
                let args = args.trim_start();
                let Some(q) = args.chars().next().filter(|c| matches!(c, '\'' | '"' | '`')) else { continue };
                let name: String = args[1..].chars().take_while(|c| *c != q).collect();
                let Some(col) = line.find('{') else { continue };
                if let Some(end) = brace_end(&lines, i, col) {
                    out.push(TestFn { name, start: i + 1, end: end + 1 });
                }
            }
        }
        TestLang::Go => {
            for (i, line) in lines.iter().enumerate() {
                let Some(rest) = line.strip_prefix("func Test") else { continue };
                let name = format!("Test{}", ident(rest));
                if let Some(end) = brace_end(&lines, i, 0) {
                    out.push(TestFn { name, start: i + 1, end: end + 1 });
                }
            }
        }
    }
    out
}

/// `git diff -U0` の出力から、元のファイルで消えた行の番号（1 始まり）を集める。
/// 変えた行は、消えた行と足した行の組として出る。
pub fn removed_old_lines(diff: &str) -> BTreeSet<usize> {
    let mut out = BTreeSet::new();
    for line in diff.lines() {
        let Some(rest) = line.strip_prefix("@@ -") else { continue };
        let old = rest.split(' ').next().unwrap_or("");
        let (start, count) = match old.split_once(',') {
            Some((s, c)) => (s.parse::<usize>().unwrap_or(0), c.parse::<usize>().unwrap_or(0)),
            None => (old.parse::<usize>().unwrap_or(0), 1),
        };
        for n in start..start + count {
            if n > 0 {
                out.insert(n);
            }
        }
    }
    out
}

/// 元のファイルの中で、ソースの中のテストの行とみなす行の番号（1 始まり。見当）。
/// どの言語でも `assert` を含む行。Rust（`rust` が真）では、`#[cfg(test)]` の付いた `mod` の中の行と、
/// `#[test]` の付いた関数の中の行も（波かっこを数えて範囲を決める。文字列やコメントの中の
/// 波かっこは見分けない）。
pub fn source_test_lines(text: &str, rust: bool) -> BTreeSet<usize> {
    let mut out = BTreeSet::new();
    // 範囲の始まりを待っている（`mod` か `fn` の行を待つ）。
    let mut want: Option<&str> = None;
    // 範囲の中: (波かっこの深さ, もう `{` を見たか)
    let mut inside: Option<(i64, bool)> = None;
    for (i, line) in text.lines().enumerate() {
        let n = i + 1;
        if line.contains("assert") {
            out.insert(n);
        }
        if !rust {
            continue;
        }
        let t = line.trim();
        if let Some((depth, opened)) = inside.as_mut() {
            out.insert(n);
            for ch in line.chars() {
                match ch {
                    '{' => {
                        *depth += 1;
                        *opened = true;
                    }
                    '}' => *depth -= 1,
                    _ => {}
                }
            }
            if (*opened && *depth <= 0) || (!*opened && t.contains(';')) {
                inside = None;
            }
            continue;
        }
        if t.starts_with("#[cfg(test)]") {
            want = Some("mod");
            out.insert(n);
            continue;
        }
        if t.starts_with("#[test]") || (t.starts_with("#[") && t.contains("::test")) {
            want = Some("fn");
            out.insert(n);
            continue;
        }
        if let Some(kw) = want {
            if t.is_empty() || t.starts_with("#[") || t.starts_with("//") {
                continue;
            }
            want = None;
            let words: Vec<&str> = t.split(|c: char| c.is_whitespace() || c == '(').collect();
            let is_item = words.iter().take(4).any(|w| *w == kw);
            if is_item {
                out.insert(n);
                let opens = line.matches('{').count() as i64;
                let closes = line.matches('}').count() as i64;
                if opens > 0 && opens - closes <= 0 {
                    // 1 行で閉じている。
                } else if opens == 0 && t.contains(';') {
                    // `mod tests;` のように中身が別のファイル。
                } else {
                    inside = Some((opens - closes, opens > 0));
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_places_decide_doc_or_test() {
        let k = |p: &str| classify(Path::new(p));
        assert_eq!(k("README.md"), Some(FileKind::Doc));
        assert_eq!(k("README.ja.md"), Some(FileKind::Doc));
        assert_eq!(k("Sakka/README"), Some(FileKind::Doc));
        assert_eq!(k("notes.md"), Some(FileKind::Doc));
        assert_eq!(k("docs/usage.txt"), Some(FileKind::Doc));
        assert_eq!(k("tests/test_cli.sh"), Some(FileKind::Test));
        assert_eq!(k("tool/tests/tool_test.sh"), Some(FileKind::Test));
        assert_eq!(k("test/a.rs"), Some(FileKind::Test));
        assert_eq!(k("src/app_test.go"), Some(FileKind::Test));
        assert_eq!(k("src/App.test.tsx"), Some(FileKind::Test));
        assert_eq!(k("spec/user_spec.rb"), Some(FileKind::Test));
        assert_eq!(k("test_x.py"), Some(FileKind::Test));
        // 名前と場所ではソース（ソースの中のテストは差分の中身で見る）。
        assert_eq!(k("src/lib.rs"), None);
        assert_eq!(k("src/app.sh"), None);
        assert_eq!(k("fixed.txt"), None);
    }

    #[test]
    fn empty_lists_say_none_and_files_show_their_counts() {
        let t = ReviewHints::default().render_text();
        assert_eq!(t.lines().filter(|l| l.ends_with(": 無し")).count(), 3, "{t}");
        let h = ReviewHints {
            passed_before: vec!["a/s1-c2".into()],
            passed_before_new: vec![],
            unchecked_before: vec!["a/s1-c3".into()],
            changed_existing: vec![ChangedFile { path: "docs/usage.md".into(), kind: FileKind::Doc, added: 2, removed: 0 }],
            changed_before_loop: vec![],
        };
        let t = h.render_text();
        let passed = t.lines().find(|l| l.contains("通っていた")).unwrap();
        assert!(passed.contains("a/s1-c2") && !passed.contains("a/s1-c3"), "{t}");
        let unchecked = t.lines().find(|l| l.contains("確かめていなかった")).unwrap();
        assert!(unchecked.contains("a/s1-c3") && !unchecked.contains("通っていた"), "{t}");
        assert!(t.lines().any(|l| l.contains("docs/usage.md") && l.contains("+2") && l.contains("-0")), "{t}");
        assert!(!t.contains("今回") && !t.contains("直す前から通っている"), "{t}");
        let header = t.lines().find(|l| l.contains("文書とテスト")).unwrap();
        assert!(header.contains("見当") && !header.contains("拾わない"), "{t}");
    }

    #[test]
    fn new_checks_get_a_mark_and_a_note() {
        let h = ReviewHints {
            passed_before: vec!["a/s1-c1".into(), "a/s1-c2".into()],
            passed_before_new: vec!["a/s1-c2".into()],
            ..Default::default()
        };
        let t = h.render_text();
        let passed = t.lines().find(|l| l.contains("通っていた")).unwrap();
        assert!(passed.contains("a/s1-c1, a/s1-c2（今回足した・変えた）"), "{t}");
        assert_eq!(t.lines().filter(|l| l.contains("直す前から通っている")).count(), 1, "{t}");
        let v = serde_json::to_value(&h).unwrap();
        assert_eq!(v["passed_before_new"], serde_json::json!(["a/s1-c2"]));
        assert_eq!(serde_json::to_value(ReviewHints::default()).unwrap()["passed_before_new"], serde_json::json!([]));
    }

    #[test]
    fn first_record_of_the_current_definition_decides_new() {
        let rec = |at: Option<&str>, h: &str| daihon_core::state::Record {
            state: daihon_core::state::RecordState::Passed,
            by: daihon_core::state::By::Script,
            actor: None,
            at: at.map(String::from),
            def_hash: h.into(),
            evidence: Default::default(),
            extra: Default::default(),
        };
        let view = |record, history| CheckView {
            id: "s1-c1".into(),
            mode: Mode::Auto,
            reasons: vec![],
            is_foundation: false,
            text: String::new(),
            status: CheckStatus::Passed,
            record: Some(record),
            foundation: None,
            history,
            foundation_confirmed: None,
            spikes: vec![],
            changed_originals: vec![],
        };
        let at =|s: &str| parse_at(s).unwrap();
        // いまの記録だけ。
        let c = view(rec(Some("2026-12-02T01:20:00+09:00"), "h2"), vec![]);
        assert_eq!(first_current_record_at(&c), Some(at("2026-12-02T01:20:00+09:00")));
        // 同じハッシュの古い記録があればそれ。違うハッシュの記録は数えない。
        let c = view(
            rec(Some("2026-12-04T00:00:00+09:00"), "h2"),
            vec![rec(Some("2026-11-01T00:00:00+09:00"), "h1"), rec(Some("2026-12-02T00:00:00+09:00"), "h2")],
        );
        assert_eq!(first_current_record_at(&c), Some(at("2026-12-02T00:00:00+09:00")));
        // 同じハッシュの記録に日時が無ければ分からない。
        let c = view(rec(Some("2026-12-04T00:00:00+09:00"), "h2"), vec![rec(None, "h2")]);
        assert_eq!(first_current_record_at(&c), None);
    }

    #[test]
    fn source_test_lines_follow_the_heuristic() {
        let rs = "pub fn two() -> i32 { 2 }\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() {\n        let x = 1;\n    }\n}\npub fn after() {}\n#[test]\nfn lone() {\n    let y = 2;\n}\nfn plain() {\n    let z = 3;\n}\n";
        let hits = source_test_lines(rs, true);
        assert!(!hits.contains(&1), "{hits:?}");
        for n in [3, 4, 5, 6, 7, 8, 9, 11, 12, 13, 14] {
            assert!(hits.contains(&n), "{n} {hits:?}");
        }
        for n in [10, 15, 16, 17] {
            assert!(!hits.contains(&n), "{n} {hits:?}");
        }
        let py = "def add(a, b):\n    return a + b\nassert add(1, 2) == 3\n";
        assert_eq!(source_test_lines(py, false), BTreeSet::from([3]));
        assert_eq!(source_test_lines("#[cfg(test)]\nmod tests;\nfn x() {}\n", true), BTreeSet::from([1, 2]));
    }

    #[test]
    fn removed_lines_come_from_hunk_headers() {
        let d = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -3 +3 @@\n-a\n+b\n@@ -7,2 +6,0 @@\n-c\n-d\n@@ -10,0 +9,2 @@\n+e\n+f\n";
        assert_eq!(removed_old_lines(d), BTreeSet::from([3, 7, 8]));
    }

    #[test]
    fn only_existing_docs_and_tests_outside_the_script_are_listed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let run = |d: &Path, args: &[&str]| {
            let o = std::process::Command::new("git").arg("-C").arg(d).args(args).output().unwrap();
            assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        };
        let write = |p: &str, s: &str| {
            let f = root.join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, s).unwrap();
        };
        assert!(changed_existing(root, "daihon").is_empty());
        run(root, &["init", "-q"]);
        write("README.md", "# demo\nold\n");
        write("docs/usage.md", "use\n");
        write("tests/test_cli.sh", "a\n");
        write("src/app.sh", "a\n");
        write("daihon/spec.md", "# spec\n");
        write("daihon/state/scenarios/a.json", "{}\n");
        run(root, &["add", "-A"]);
        run(root, &["-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-qm", "base"]);
        write("README.md", "# demo\nnew\n");
        write("docs/usage.md", "use\nmore\nmore\n");
        write("tests/test_cli.sh", "b\n");
        write("src/app.sh", "b\n");
        write("tests/test_new.sh", "x\n");
        write("daihon/spec.md", "# spec\nx\n");
        write("daihon/state/scenarios/a.json", "{\"x\":1}\n");
        let got: Vec<(String, FileKind, u64, u64)> =
            changed_existing(root, "daihon").into_iter().map(|f| (f.path, f.kind, f.added, f.removed)).collect();
        assert_eq!(
            got,
            vec![
                ("README.md".into(), FileKind::Doc, 1, 1),
                ("docs/usage.md".into(), FileKind::Doc, 2, 0),
                ("tests/test_cli.sh".into(), FileKind::Test, 1, 1),
            ]
        );
    }

    #[test]
    fn source_files_whose_test_lines_were_removed_or_changed_are_listed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let run = |d: &Path, args: &[&str]| {
            let o = std::process::Command::new("git").arg("-C").arg(d).args(args).output().unwrap();
            assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        };
        let write = |p: &str, s: &str| {
            let f = root.join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, s).unwrap();
        };
        let lib = |v: i32| format!("pub fn two() -> i32 {{ 2 }}\n\n#[cfg(test)]\nmod tests {{\n    #[test]\n    fn two() {{\n        assert_eq!(super::two(), {v});\n    }}\n}}\n");
        let plain = |v: i32| format!("pub fn one() -> i32 {{ {v} }}\n\n#[cfg(test)]\nmod tests {{\n    #[test]\n    fn one() {{\n        assert_eq!(super::one(), 1);\n    }}\n}}\n");
        let py = |v: i32| format!("def add(a, b):\n    return a + b\nassert add(1, 2) == {v}\n");
        run(root, &["init", "-q"]);
        write("src/lib.rs", &lib(2));
        write("src/more.rs", "pub fn three() -> i32 { 3 }\n");
        write("src/plain.rs", &plain(1));
        write("src/util.py", &py(3));
        run(root, &["add", "-A"]);
        run(root, &["-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-qm", "base"]);
        write("src/lib.rs", &lib(3));
        write(
            "src/more.rs",
            "pub fn three() -> i32 { 3 }\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn three() {\n        assert_eq!(super::three(), 3);\n    }\n}\n",
        );
        write("src/plain.rs", &plain(2));
        write("src/util.py", &py(4));
        write("src/new.rs", "#[test]\nfn x() { assert!(true); }\n");
        let got: Vec<(String, FileKind, u64, u64)> =
            changed_existing(root, "daihon").into_iter().map(|f| (f.path, f.kind, f.added, f.removed)).collect();
        assert_eq!(
            got,
            vec![("src/lib.rs".into(), FileKind::SourceTest, 1, 1), ("src/util.py".into(), FileKind::SourceTest, 1, 1)]
        );
        assert_eq!(serde_json::to_value(FileKind::SourceTest).unwrap(), serde_json::json!("source_test"));
    }

    #[test]
    fn changes_are_compared_with_the_loop_start_and_earlier_changes_are_listed_apart() {
        let base = tempfile::tempdir().unwrap();
        let root = base.path().join("w");
        let sub = base.path().join("sub");
        let run = |d: &Path, args: &[&str]| {
            let o = std::process::Command::new("git")
                .arg("-C")
                .arg(d)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "protocol.file.allow=always"])
                .args(args)
                .output()
                .unwrap();
            assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        };
        let write = |p: &Path, s: &str| {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, s).unwrap();
        };
        write(&sub.join("README.md"), "# tool\n");
        run(&sub, &["init", "-q"]);
        run(&sub, &["add", "-A"]);
        run(&sub, &["commit", "-qm", "sub"]);
        write(&root.join("README.md"), "# demo\nold\n");
        write(&root.join("docs/usage.md"), "use\n");
        write(&root.join("tests/test_cli.sh"), "test 1 = 1\n");
        run(&root, &["init", "-q"]);
        run(&root, &["submodule", "add", "-q", sub.to_str().unwrap(), "tool"]);
        run(&root, &["add", "-A"]);
        run(&root, &["commit", "-qm", "base"]);
        // 修正ループの前の commit していない変更。
        write(&root.join("docs/usage.md"), "use\nmore\n");
        write(&root.join("tests/test_cli.sh"), "test 2 = 2\n");
        let start = LoopStart::capture(&root, "daihon");
        let rows = |v: &[ChangedFile]| -> Vec<(String, u64, u64)> { v.iter().map(|f| (f.path.clone(), f.added, f.removed)).collect() };
        assert_eq!(rows(&start.before_loop), vec![("docs/usage.md".into(), 1, 0), ("tests/test_cli.sh".into(), 1, 1)]);
        assert!(changed_existing_since(&root, "daihon", &start).is_empty(), "始めた時点のままなら何も出ない");
        // 開発役: README.md を書き換えて commit、tests/test_cli.sh を commit せずに書き換え、サブモジュールの中で commit。
        write(&root.join("README.md"), "# demo\nnew\n");
        run(&root, &["add", "README.md"]);
        run(&root, &["commit", "-qm", "x"]);
        write(&root.join("tests/test_cli.sh"), "test 3 = 3\n");
        write(&root.join("tool/README.md"), "# the tool\n");
        run(&root.join("tool"), &["commit", "-qam", "x"]);
        assert_eq!(
            rows(&changed_existing_since(&root, "daihon", &start)),
            vec![("README.md".into(), 1, 1), ("tests/test_cli.sh".into(), 1, 1), ("tool/README.md".into(), 1, 1)]
        );
        let h = ReviewHints { changed_before_loop: start.before_loop.clone(), ..Default::default() };
        let t = h.render_text();
        let at = t.lines().position(|l| l.contains("ループの前から")).expect(&t);
        assert!(t.lines().skip(at).any(|l| l.contains("docs/usage.md") && l.contains("+1") && l.contains("-0")), "{t}");
        assert!(!ReviewHints::default().render_text().contains("ループの前から"), "無ければ出ない");
        assert_eq!(serde_json::to_value(ReviewHints::default()).unwrap()["changed_before_loop"], serde_json::json!([]));
    }

    /// 印の文字列（差分に印そのものの行を足さないよう、つないで作る）。
    const IGN: &str = concat!("#[", "ignore]");
    /// 印（`IGN` の閉じ括弧の前まで）。
    const IGN_MARK: &str = concat!("#[", "ignore");

    #[test]
    fn marks_need_a_boundary_when_they_start_with_a_letter() {
        assert!(has_mark(&format!("    {IGN}"), IGN_MARK));
        assert!(has_mark("@pytest.mark.skip(reason='x')", "@pytest.mark.skip"));
        assert!(has_mark("  xit('a', () => {", "xit("));
        assert!(has_mark("self.skipTest('x')", ".skipTest("));
        assert!(has_mark("  t.Skip(\"later\")", "t.Skip("));
        assert!(!has_mark("  exit(1)", "xit("), "英数字のあと");
        assert!(!has_mark("  profit(1)", "fit("));
        assert!(!has_mark("  my_fit(1)", "fit("), "_ のあと");
        assert!(!has_mark("  obj.fit(1)", "fit("), ". のあと");
        assert!(has_mark("  x = 1; fit(2)", "fit("), "2 つめに当たる");
        assert!(!has_mark("anything", ""));
    }

    #[test]
    fn added_lines_follow_the_new_numbering() {
        let d = "diff --git a/a.rs b/a.rs\nindex 1..2 100644\n--- a/a.rs\n+++ b/a.rs\n@@ -4,0 +5 @@\n+    x();\n@@ -7 +8,2 @@\n--- old\n+        return;\n+++ x\ndiff --git a/b.py b/b.py\n--- a/b.py\n+++ b/b.py\n@@ -1,0 +2 @@ def\n+    return\n";
        let got = added_lines(d);
        assert_eq!(
            got,
            vec![
                ("a.rs".to_string(), vec![(5, "    x();".to_string()), (8, "        return;".to_string()), (9, "++ x".to_string())]),
                ("b.py".to_string(), vec![(2, "    return".to_string())]),
            ]
        );
    }

    #[test]
    fn test_functions_are_found_per_language() {
        let names = |t: &str, l| test_fns(t, l).into_iter().map(|f| (f.name, f.start, f.end)).collect::<Vec<_>>();
        let rs = "pub fn one() -> i32 { 1 }\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn one() {\n        assert_eq!(super::one(), 1);\n    }\n    #[tokio::test(flavor = \"x\")]\n    async fn two() {\n    }\n    fn helper() {}\n}\n";
        assert_eq!(names(rs, TestLang::Rust), vec![("one".into(), 6, 8), ("two".into(), 10, 11)]);
        let py = "import x\n\ndef test_one():\n    a = 1\n\n    assert a\ndef helper():\n    pass\nclass T:\n    async def test_two(self):\n        pass\n    def other(self):\n        pass\n";
        assert_eq!(names(py, TestLang::Python), vec![("test_one".into(), 3, 6), ("test_two".into(), 10, 11)]);
        let js = "describe('x', () => {\n  it('adds', () => {\n    expect(1).toBe(1);\n  });\n  test(\"subs\", async () => {\n  });\n});\n";
        assert_eq!(names(js, TestLang::Js), vec![("adds".into(), 2, 4), ("subs".into(), 5, 6)]);
        let go = "package x\n\nfunc TestAdd(t *testing.T) {\n\tif 1 != 1 {\n\t\tt.Fatal()\n\t}\n}\nfunc helper() {}\n";
        assert_eq!(names(go, TestLang::Go), vec![("TestAdd".into(), 3, 7)]);
        assert_eq!(test_lang("src/lib.rs", false), Some(TestLang::Rust));
        assert_eq!(test_lang("src/util.py", false), None);
        assert_eq!(test_lang("tests/test_math.py", true), Some(TestLang::Python));
        assert_eq!(test_lang("src/a.test.tsx", true), Some(TestLang::Js));
        assert_eq!(test_lang("pkg/a_test.go", true), Some(TestLang::Go));
    }

    #[test]
    fn test_guard_sees_marks_and_lines_added_inside_existing_tests() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let run = |args: &[&str]| {
            let o = std::process::Command::new("git").arg("-C").arg(root).args(args).output().unwrap();
            assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        };
        let write = |p: &str, s: &str| {
            let f = root.join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, s).unwrap();
        };
        let lib = "pub fn one() -> i32 { 1 }\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn one() {\n        assert_eq!(super::one(), 1);\n    }\n}\n";
        run(&["init", "-q"]);
        write("src/lib.rs", lib);
        write("tests/test_math.py", "def test_one():\n    assert 1 == 1\n");
        write("docs/usage.md", "use\n");
        write("daihon/spec.md", "# spec\n");
        run(&["add", "-A"]);
        run(&["-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-qm", "base"]);
        let start = LoopStart::capture(root, "daihon");
        let marks: Vec<String> = crate::auto_merge::Policy::default().skip_marks;
        assert!(TestGuard::build(root, "daihon", &start, &marks).is_empty());
        // 印を足す・前からある関数の中に足す・新しい関数を足す・文書と台本に印の文字を書く。
        write("src/lib.rs", &lib.replace("    #[test]", &format!("    {IGN}\n    #[test]")).replace("        assert_eq!", "        return;\n        assert_eq!"));
        write("tests/test_math.py", "def test_one():\n    assert 1 == 1\ndef test_two():\n    assert 2 == 2\n");
        write("docs/usage.md", &format!("use\n{IGN}\n"));
        write("daihon/spec.md", &format!("# spec\n{IGN}\n"));
        write("src/new.rs", &format!("{IGN}\n"));
        let g = TestGuard::build(root, "daihon", &start, &marks);
        assert_eq!(g.skip_marks_added, vec![SkipMarkAdded { path: "src/lib.rs".into(), mark: IGN_MARK.into(), line: IGN.into() }]);
        assert_eq!(g.lines_added_in_tests, vec![LineAddedInTest { path: "src/lib.rs".into(), test: "one".into(), line: "return;".into() }]);
        let t = g.render_text();
        let h = t.lines().position(|l| l.contains("テストを飛ばす・止める印")).expect(&t);
        assert!(t.lines().skip(h).any(|l| l.contains("src/lib.rs") && l.contains(IGN_MARK)), "{t}");
        let h = t.lines().position(|l| l.contains("前からあるテストの関数の中に足した行")).expect(&t);
        assert!(t.lines().skip(h).any(|l| l.contains("src/lib.rs") && l.contains("return;")), "{t}");
        let v = serde_json::to_value(&g).unwrap();
        assert_eq!(v["skip_marks_added"][0]["mark"], IGN_MARK);
        assert_eq!(v["lines_added_in_tests"][0]["test"], "one");
        assert_eq!(TestGuard::default().render_text(), "", "無ければ出さない");
    }
}

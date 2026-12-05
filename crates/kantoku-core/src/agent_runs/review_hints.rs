//! 修正ループの締めに出す、読む人への手がかり（Gekidan の `fix-review-hints`）。
//!
//! 判定「merge してよい」は、台本のチェックが落ちていないことだけを言い、差分の中身は見ない。
//! そこで、判定とは別に次の 3 つを並べる（判定は変えない）。
//!
//! * 修正ループを始めた時点で通っていた自動のチェック（直しの証拠にならない）。
//! * 始めた時点で確かめていなかった（記録が無い・検証待ち・定義が変わった）のに、作業のあとの
//!   見張りで初めて通った自動のチェック。
//! * 作業中のフォルダの commit していない変更のうち、前からあった文書とテストのファイル
//!   （名前と場所で見分ける。ソースの中に書いた単体テストは拾わない）。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use daihon_core::{status_report, CheckStatus, Mode, Project, Status};
use serde::Serialize;

/// 修正ループを始めた時点の、担当になりうるシナリオの自動のチェックの状態。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChecksBefore {
    /// 通っていた（通った記録があり、定義も変わっていない）。`<シナリオ>/<チェック>`。
    pub passed: BTreeSet<String>,
    /// 確かめていなかった（記録が無い・検証待ち・定義が変わった）。`<シナリオ>/<チェック>`。
    pub unchecked: BTreeSet<String>,
}

impl ChecksBefore {
    /// いまの台本の、自動のチェックの状態を控える（見送りのシナリオは除く）。
    pub fn capture(project: &Project) -> Self {
        let mut b = Self::default();
        for (id, st) in auto_statuses(project) {
            match st {
                CheckStatus::Passed => {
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

fn auto_statuses(project: &Project) -> Vec<(String, CheckStatus)> {
    let report = status_report(&project.script);
    let mut out = Vec::new();
    for v in report.scenarios.iter().filter(|v| v.status != Status::Declined) {
        for c in v.steps.iter().flat_map(|s| &s.checks).filter(|c| c.mode == Mode::Auto) {
            out.push((format!("{}/{}", v.id, c.id), c.status));
        }
    }
    out
}

/// 前からあったファイルのうち、文書かテストか。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    Doc,
    Test,
}

impl FileKind {
    pub fn label_ja(self) -> &'static str {
        match self {
            FileKind::Doc => "文書",
            FileKind::Test => "テスト",
        }
    }
}

/// commit していない変更のある、前からあった文書かテストのファイル 1 つ。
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
    /// 修正ループを始めた時点で確かめていなかったのに、作業のあとの見張りで初めて通ったもの。
    pub unchecked_before: Vec<String>,
    /// 開発役が変えた（commit していない変更のある）前からあった文書とテスト。
    pub changed_existing: Vec<ChangedFile>,
}

/// 名前と場所から見分けを付けるときの説明（端末と README で使う）。
pub const NAME_RULE_NOTE: &str = "名前と場所で見分けたもの。ソースの中に書いた単体テストなどは拾わない";

impl ReviewHints {
    /// 修正ループのあと（作業のあとの見張りの記録が入ったあと）に組み立てる。
    pub fn build(root: &Path, project: &Project, scenario: &str, before: &ChecksBefore) -> Self {
        let prefix = format!("{scenario}/");
        let passed_before: Vec<String> = before.passed.iter().filter(|id| id.starts_with(&prefix)).cloned().collect();
        let now = auto_statuses(project);
        let unchecked_before: Vec<String> = now
            .into_iter()
            .filter(|(id, st)| id.starts_with(&prefix) && *st == CheckStatus::Passed && before.unchecked.contains(id))
            .map(|(id, _)| id)
            .collect();
        Self { passed_before, unchecked_before, changed_existing: changed_existing(root, &project.script.dir) }
    }

    /// 端末に出す文（判定の行と次の一手の行より前に置く）。
    pub fn render_text(&self) -> String {
        let list = |v: &[String]| if v.is_empty() { "無し".to_string() } else { v.join(", ") };
        let mut o = String::new();
        o.push_str(&format!(
            "  修正ループを始めた時点で通っていたチェック（直しの証拠にはならない）: {}\n",
            list(&self.passed_before)
        ));
        o.push_str(&format!(
            "  修正ループを始めた時点で確かめていなかったのに、作業のあとの見張りで初めて通ったチェック: {}\n",
            list(&self.unchecked_before)
        ));
        if self.changed_existing.is_empty() {
            o.push_str("  開発役が変えた前からある文書とテスト（commit していない変更）: 無し\n");
        } else {
            o.push_str(&format!(
                "  開発役が変えた前からある文書とテスト（commit していない変更。{NAME_RULE_NOTE}）: {} 件\n",
                self.changed_existing.len()
            ));
            for f in &self.changed_existing {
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
    let script_dir: PathBuf =
        Path::new(script_dir.trim_end_matches('/')).components().filter(|c| !matches!(c, std::path::Component::CurDir)).collect();
    let skip = |rel: &Path| -> bool {
        (!script_dir.as_os_str().is_empty() && rel.starts_with(&script_dir)) || rel.starts_with(".kantoku")
    };
    let mut out = Vec::new();
    collect(root, Path::new(""), &skip, &mut out, 0);
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

/// `dir`（親のルートからの場所が `at`）のリポジトリの変更を集め、サブモジュールにも降りる。
fn collect(dir: &Path, at: &Path, skip: &dyn Fn(&Path) -> bool, out: &mut Vec<ChangedFile>, depth: usize) {
    if depth > 4 {
        return;
    }
    // 前からあったファイル（HEAD にある）の、変えたものと消したものだけ。新しく足したものは出ない。
    let Some(numstat) = git(
        dir,
        &["diff", "HEAD", "--numstat", "-z", "--no-renames", "--diff-filter=MD", "--ignore-submodules=all", "--relative", "--", "."],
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
        let Some(kind) = classify(Path::new(p)) else { continue };
        out.push(ChangedFile {
            path: rel.to_string_lossy().replace('\\', "/"),
            kind,
            added: a.parse().unwrap_or(0),
            removed: r.parse().unwrap_or(0),
        });
    }
    // サブモジュール（ls-files のモード 160000）の中に降りる。
    if let Some(listing) = git(dir, &["ls-files", "-s", "-z", "--", "."]) {
        for rec in listing.split('\0').filter(|s| s.starts_with("160000 ")) {
            let Some((_, p)) = rec.split_once('\t') else { continue };
            let rel = at.join(p);
            if skip(&rel) {
                continue;
            }
            let sub = dir.join(p);
            if sub.join(".git").exists() {
                collect(&sub, &rel, skip, out, depth + 1);
            }
        }
    }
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
        // ソースの中に書いた単体テストは拾わない。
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
            unchecked_before: vec!["a/s1-c3".into()],
            changed_existing: vec![ChangedFile { path: "docs/usage.md".into(), kind: FileKind::Doc, added: 2, removed: 0 }],
        };
        let t = h.render_text();
        let passed = t.lines().find(|l| l.contains("通っていた")).unwrap();
        assert!(passed.contains("a/s1-c2") && !passed.contains("a/s1-c3"), "{t}");
        let unchecked = t.lines().find(|l| l.contains("確かめていなかった")).unwrap();
        assert!(unchecked.contains("a/s1-c3") && !unchecked.contains("通っていた"), "{t}");
        assert!(t.lines().any(|l| l.contains("docs/usage.md") && l.contains("+2") && l.contains("-0")), "{t}");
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
}

//! 状態に書く前の伏せ字。
//!
//! 台本の `state/`（チェックの記録の根拠・要約・診断、通し稽古、先行調査、
//! 発見）と知らせの本文は公開リポジトリに載ることがあるので、書く直前に
//! 個人の情報になりうる絶対パスを置き換える。
//!
//! * リポジトリのルートの絶対パス → `.`
//! * 一時フォルダ（`$TMPDIR`、`/var/folders/<x>/<y>/T`、`/private/var/folders/...`）→ `$TMPDIR`
//! * ホームディレクトリ（`$HOME`、`/Users/<名前>`、`/home/<名前>`。ほかのユーザーのホームも）→ `~`
//!
//! 置き換えは決定的で、何度かけても結果は変わらない（置き換えた後の文字列は
//! どの規則にも当たらない）。`.kantoku/` の中の作業用の記録（git に載らないもの）は
//! 対象外。
//!
//! 台本の状態への書き込みは [`RedactedWrites`] を通す（daihon-core の
//! `record_check` などを直接呼ばない）。再実行用スクリプトは書き換えずに、
//! [`Redactor::has_private_path`] で絶対パスが入っていないかだけを確かめる。

use std::path::{Path, PathBuf};

use daihon_core::{CheckRecord, CoreResult, Evidence, Finding, Project, RecordState, Rehearsal, SpikeResultInput, VirtualGap};
use serde::de::DeserializeOwned;
use serde::Serialize;

/// リポジトリのルートの置き換え先。
pub const REPO: &str = ".";
/// ホームディレクトリの置き換え先。
pub const HOME: &str = "~";
/// 一時フォルダの置き換え先。
pub const TMP: &str = "$TMPDIR";

/// 置き換えの規則（決まった文字列 → 置き換え先）と、一般の形
/// （`/Users/<名前>` など）を持つ。
#[derive(Debug, Clone, Default)]
pub struct Redactor {
    /// 長い順。
    literals: Vec<(String, &'static str)>,
}

impl Redactor {
    /// このリポジトリ用（`$HOME`・`$TMPDIR` は今の環境から読む）。
    pub fn for_repo(root: &Path) -> Self {
        let home = std::env::var("HOME").ok();
        let tmp = std::env::var("TMPDIR").ok();
        let mut r = Self::with(Some(root), home.as_deref(), tmp.as_deref());
        // 見張り・先行調査・通し稽古が確かめている写し（作業中のフォルダの写し）も `.` にする。
        r.add_repo_copies(&crate::watch::snapshot::active());
        r
    }

    /// `copies`（作業中のフォルダの写し）の絶対パスも、リポジトリのルートと同じく `.` に置き換える。
    pub fn add_repo_copies(&mut self, copies: &[PathBuf]) {
        for c in copies {
            for v in variants(&c.to_string_lossy()) {
                if !self.literals.iter().any(|(l, _)| *l == v) {
                    self.literals.push((v, REPO));
                }
            }
        }
        self.literals.sort_by_key(|a| std::cmp::Reverse(a.0.len()));
    }

    /// リポジトリを知らないとき（ホームと一時フォルダだけ）。
    pub fn without_repo() -> Self {
        let home = std::env::var("HOME").ok();
        let tmp = std::env::var("TMPDIR").ok();
        Self::with(None, home.as_deref(), tmp.as_deref())
    }

    /// 環境に頼らずに作る（テスト用にも使う）。
    pub fn with(repo: Option<&Path>, home: Option<&str>, tmp: Option<&str>) -> Self {
        let mut literals: Vec<(String, &'static str)> = Vec::new();
        let mut add = |p: &str, to: &'static str| {
            for v in variants(p) {
                if !literals.iter().any(|(l, _)| *l == v) {
                    literals.push((v, to));
                }
            }
        };
        if let Some(r) = repo {
            add(&r.to_string_lossy(), REPO);
        }
        if let Some(t) = tmp {
            add(t, TMP);
        }
        if let Some(h) = home {
            add(h, HOME);
        }
        // 長いほうを先に（リポジトリが一時フォルダやホームの下にあっても `.` になる）。
        literals.sort_by_key(|a| std::cmp::Reverse(a.0.len()));
        Redactor { literals }
    }

    /// 文字列の中の絶対パスを置き換える。
    pub fn text(&self, s: &str) -> String {
        let bytes = s.as_bytes();
        let mut out = String::with_capacity(s.len());
        let mut i = 0;
        let mut copied = 0;
        while i < bytes.len() {
            if bytes[i] != b'/' || !start_ok(s, i) {
                i += 1;
                continue;
            }
            if let Some((len, to)) = self.match_at(s, i, home_start_ok(s, i)) {
                out.push_str(&s[copied..i]);
                out.push_str(to);
                i += len;
                copied = i;
            } else {
                i += 1;
            }
        }
        out.push_str(&s[copied..]);
        out
    }

    /// 置き換えが要る絶対パスが入っているか（再実行用スクリプトの確かめに使う）。
    pub fn has_private_path(&self, s: &str) -> bool {
        self.text(s) != s
    }

    /// `home_ok` が偽のとき（変数の展開やコマンドの置き換えのすぐあと）は、ホームディレクトリの形
    /// （`/Users/<名前>`・`/home/<名前>`）だけを当てない。一時フォルダ・リポジトリの当て方は変えない。
    fn match_at(&self, s: &str, i: usize, home_ok: bool) -> Option<(usize, &'static str)> {
        let rest = &s[i..];
        for (lit, to) in &self.literals {
            if rest.starts_with(lit.as_str()) && end_ok(rest, lit.len()) {
                return Some((lit.len(), to));
            }
        }
        for prefix in ["/private/var/folders/", "/var/folders/"] {
            if let Some(after) = rest.strip_prefix(prefix) {
                let a = name_len(after);
                if a == 0 || !after[a..].starts_with('/') {
                    continue;
                }
                let b = name_len(&after[a + 1..]);
                if b == 0 {
                    continue;
                }
                let mut len = prefix.len() + a + 1 + b;
                // `.../T`（一時フォルダ）までを 1 つとして扱う。
                let tail = &rest[len..];
                if tail.starts_with("/T") && end_ok(tail, 2) {
                    len += 2;
                }
                return Some((len, TMP));
            }
        }
        for prefix in ["/Users/", "/home/"] {
            if !home_ok {
                break;
            }
            if let Some(after) = rest.strip_prefix(prefix) {
                let n = name_len(after);
                if n > 0 {
                    return Some((prefix.len() + n, HOME));
                }
            }
        }
        None
    }

    /// JSON にできる値の中の文字列を全部置き換える（キーはそのまま）。
    /// 往復できなかったときは元の値を返す（daihon-core の型は往復できる）。
    pub fn value<T: Serialize + DeserializeOwned>(&self, v: T) -> T {
        let Ok(mut json) = serde_json::to_value(&v) else { return v };
        self.json(&mut json);
        serde_json::from_value(json).unwrap_or(v)
    }

    /// JSON の値の中の文字列を全部置き換える。
    pub fn json(&self, v: &mut serde_json::Value) {
        match v {
            serde_json::Value::String(s) => {
                let r = self.text(s);
                if r != *s {
                    *s = r;
                }
            }
            serde_json::Value::Array(a) => a.iter_mut().for_each(|x| self.json(x)),
            serde_json::Value::Object(m) => m.values_mut().for_each(|x| self.json(x)),
            _ => {}
        }
    }

    pub fn opt(&self, s: Option<String>) -> Option<String> {
        s.map(|x| self.text(&x))
    }

    pub fn evidence(&self, e: Evidence) -> Evidence {
        self.value(e)
    }

    pub fn check_record(&self, mut r: CheckRecord) -> CheckRecord {
        r.actor = self.opt(r.actor);
        r.evidence = self.evidence(r.evidence);
        r
    }

    pub fn spike_input(&self, mut s: SpikeResultInput) -> SpikeResultInput {
        s.actor = self.opt(s.actor);
        s.conditions = self.opt(s.conditions);
        s.evidence = self.evidence(s.evidence);
        s.r#box = self.opt(s.r#box);
        s
    }
}

/// 同じ場所を指す書き方（末尾の `/` を外す、macOS の `/private` の有無、実体のパス）。
fn variants(p: &str) -> Vec<String> {
    fn push(out: &mut Vec<String>, s: String) {
        let s = s.trim_end_matches('/').to_string();
        // `/` だけ・相対パスは使わない（何でも置き換えてしまう）。
        if s.starts_with('/') && s.len() > 1 && !out.contains(&s) {
            out.push(s);
        }
    }
    let mut out = Vec::new();
    push(&mut out, p.to_string());
    if let Ok(c) = std::fs::canonicalize(p) {
        push(&mut out, c.to_string_lossy().into_owned());
    }
    for s in out.clone() {
        if let Some(rest) = s.strip_prefix("/private") {
            if rest.starts_with("/var/") || rest.starts_with("/tmp") {
                push(&mut out, rest.to_string());
            }
        } else if s.starts_with("/var/") || s.starts_with("/tmp/") {
            push(&mut out, format!("/private{s}"));
        }
    }
    out
}

fn is_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')
}

/// ユーザー名・フォルダ名になる文字が続く長さ。
fn name_len(s: &str) -> usize {
    s.bytes().take_while(|b| is_name_byte(*b)).count()
}

/// パスの終わりとして区切れているか（`/repo` が `/repo2` に当たらないように）。
fn end_ok(rest: &str, len: usize) -> bool {
    rest.as_bytes().get(len).is_none_or(|b| !is_name_byte(*b))
}

/// パスの始まりとして区切れているか。直前が名前の文字・`/`・`~`・`$` なら、
/// 別のパスの途中（`src/Users/x` など）か、置き換えた後の文字列なので当てない。
/// `file:///Users/x` の形だけは当てる。
fn start_ok(s: &str, i: usize) -> bool {
    let before = &s[..i];
    match before.as_bytes().last() {
        None => true,
        Some(b'/') => before.ends_with("://"),
        Some(b) => !(is_name_byte(*b) || matches!(b, b'~' | b'$')),
    }
}

/// ホームディレクトリの形（`/Users/<名前>`・`/home/<名前>`）の始まりとして区切れているか。
/// 直前が閉じ波かっこ `}` か閉じかっこ `)` なら、`"${d}/home/x"`・`"$(pwd)/Users/x"` のように
/// 変数の展開やコマンドの置き換えに続くパスの途中なので、ホームの形としては当てない。
fn home_start_ok(s: &str, i: usize) -> bool {
    !matches!(s.as_bytes()[..i].last(), Some(b'}' | b')'))
}

/// 台本の状態への書き込み。どれも、書く直前に [`Redactor::for_repo`] で伏せ字にする。
pub trait RedactedWrites {
    fn redactor(&self) -> Redactor;
    fn record_check_redacted(&mut self, scenario: &str, check: &str, input: CheckRecord) -> CoreResult<()>;
    fn record_spike_redacted(&mut self, spike: &str, input: SpikeResultInput) -> CoreResult<()>;
    fn add_finding_redacted(&mut self, finding: Finding) -> CoreResult<String>;
    fn add_rehearsal_redacted(&mut self, scenario: &str, rehearsal: Rehearsal) -> CoreResult<()>;
    fn add_virtual_gap_redacted(&mut self, scenario: &str, gap: VirtualGap) -> CoreResult<()>;
    #[allow(clippy::too_many_arguments)]
    fn record_foundation_redacted(
        &mut self,
        scenario: &str,
        check: &str,
        state: RecordState,
        actor: Option<String>,
        at: Option<String>,
        evidence: Evidence,
    ) -> CoreResult<()>;
}

/// 書き込む前に、シナリオの状態をディスクから読み直して手元の中身を差し替える。台本を読み込んだ
/// あとに、ほかの書き手（たとえば見張りのあいだに人が打った `daihon check`）が付けた記録を、
/// 手元の古い中身で上書きして消さないため。読めないときは手元の中身のままにする。
/// 読み方は daihon-core の `ScenarioState` の型に任せる（自前の解釈はしない）。
pub fn refresh_scenario_state(project: &mut Project, scenario: &str) {
    if project.root.as_os_str().is_empty() || project.script.version != daihon_core::Version::V2 {
        return;
    }
    let path = project.abs(&format!("{}/scenarios/{scenario}.json", project.script.state_dir()));
    let Ok(text) = std::fs::read_to_string(&path) else { return };
    if let Ok(st) = serde_json::from_str::<daihon_core::state::ScenarioState>(&text) {
        if st.scenario == scenario {
            project.script.state.scenarios.insert(scenario.to_string(), st);
        }
    }
}

impl RedactedWrites for Project {
    fn redactor(&self) -> Redactor {
        if self.root.as_os_str().is_empty() {
            Redactor::without_repo()
        } else {
            Redactor::for_repo(&absolute(&self.root))
        }
    }

    fn record_check_redacted(&mut self, scenario: &str, check: &str, input: CheckRecord) -> CoreResult<()> {
        let r = self.redactor();
        refresh_scenario_state(self, scenario);
        self.record_check(scenario, check, r.check_record(input))
    }

    fn record_spike_redacted(&mut self, spike: &str, input: SpikeResultInput) -> CoreResult<()> {
        let r = self.redactor();
        self.record_spike(spike, r.spike_input(input))
    }

    fn add_finding_redacted(&mut self, finding: Finding) -> CoreResult<String> {
        let r = self.redactor();
        self.add_finding(r.value(finding))
    }

    fn add_rehearsal_redacted(&mut self, scenario: &str, rehearsal: Rehearsal) -> CoreResult<()> {
        let r = self.redactor();
        refresh_scenario_state(self, scenario);
        self.add_rehearsal(scenario, r.value(rehearsal))
    }

    fn add_virtual_gap_redacted(&mut self, scenario: &str, gap: VirtualGap) -> CoreResult<()> {
        let r = self.redactor();
        refresh_scenario_state(self, scenario);
        self.add_virtual_gap(scenario, r.value(gap))
    }

    fn record_foundation_redacted(
        &mut self,
        scenario: &str,
        check: &str,
        state: RecordState,
        actor: Option<String>,
        at: Option<String>,
        evidence: Evidence,
    ) -> CoreResult<()> {
        let r = self.redactor();
        refresh_scenario_state(self, scenario);
        self.record_foundation(scenario, check, state, r.opt(actor), at, r.evidence(evidence))
    }
}

/// 相対パスなら今のディレクトリからの絶対パスにする。
fn absolute(p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().map(|d| d.join(p)).unwrap_or_else(|_| p.to_path_buf())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r() -> Redactor {
        Redactor::with(
            Some(Path::new("/Users/someone/work/proj")),
            Some("/Users/someone"),
            Some("/var/folders/ab/cd12ef/T/"),
        )
    }

    #[test]
    fn repo_root_becomes_dot() {
        let r = r();
        assert_eq!(r.text("cd /Users/someone/work/proj && ls"), "cd . && ls");
        assert_eq!(r.text("/Users/someone/work/proj/src/a.rs:3"), "./src/a.rs:3");
        // 名前が続くものは別のフォルダ（ホームとして扱う）。
        assert_eq!(r.text("/Users/someone/work/proj2/x"), "~/work/proj2/x");
    }

    #[test]
    fn homes_become_tilde() {
        let r = r();
        assert_eq!(r.text("see /Users/someone/.cargo/bin"), "see ~/.cargo/bin");
        assert_eq!(r.text("other /Users/another-user/x and /home/someone/y"), "other ~/x and ~/y");
        assert_eq!(r.text("\"/home/builder\""), "\"~\"");
        assert_eq!(r.text("file:///Users/someone/a.txt"), "file://~/a.txt");
        // 環境の $HOME が /Users や /home の下でなくても置き換える。
        let odd = Redactor::with(None, Some("/srv/people/someone"), None);
        assert_eq!(odd.text("log at /srv/people/someone/log"), "log at ~/log");
    }

    #[test]
    fn temp_dirs_become_tmpdir() {
        let r = r();
        assert_eq!(r.text("/var/folders/ab/cd12ef/T/tmp.x1/out"), "$TMPDIR/tmp.x1/out");
        assert_eq!(r.text("/private/var/folders/zz/yy99/T/a"), "$TMPDIR/a");
        assert_eq!(r.text("/var/folders/zz/yy99/C/cache"), "$TMPDIR/C/cache");
        let custom = Redactor::with(None, Some("/Users/someone"), Some("/Users/someone/scratch/tmp"));
        assert_eq!(custom.text("/Users/someone/scratch/tmp/t1 /Users/someone/z"), "$TMPDIR/t1 ~/z");
    }

    #[test]
    fn applying_twice_changes_nothing() {
        let r = r();
        let inputs = [
            "cd /Users/someone/work/proj; /Users/x/Users/y; /var/folders/ab/cd/T/Users/q",
            "/home/a/home/b file:///Users/someone/z /private/var/folders/a/b/T",
            "/Users/someone/work/proj/Users/other",
        ];
        for s in inputs {
            let once = r.text(s);
            assert_eq!(r.text(&once), once, "{s}");
            assert!(!once.contains("/Users/") || once.contains("~/Users/") || once.contains("./Users/"), "{once}");
        }
    }

    #[test]
    fn text_without_paths_is_unchanged() {
        let r = r();
        for s in [
            "",
            "ok: 3 passed",
            "src/Users/x と docs/home/y は相対パス",
            "https://example.com/home/page",
            "$TMPDIR/a ~/b ./c",
            "/usr/bin/env bash; /etc/hosts; /tmp/x",
            "日本語だけの要約",
        ] {
            assert_eq!(r.text(s), s);
            assert!(!r.has_private_path(s), "{s}");
        }
        assert!(r.has_private_path("cat /Users/someone/.netrc"));
    }

    #[test]
    fn home_shape_after_expansion_is_part_of_a_path() {
        let r = r();
        // 変数の展開・コマンドの置き換えのすぐあとは、パスの途中として当てない。
        for s in [
            r#"mkdir -p "${d}/home/alice" "$(cd "$d" && pwd)/Users/alice""#,
            "x=$(pwd)/home/bob",
        ] {
            assert_eq!(r.text(s), s);
            assert!(!r.has_private_path(s), "{s}");
        }
        // 行の頭・空白・引用符・`=`・`(` のあとは、今までどおり当てる。
        for s in [
            "/home/alice/x",
            "cat /home/alice/x",
            r#"X="/home/alice/x""#,
            "X=/Users/alice",
            "(/Users/alice)",
            "'/home/alice'",
        ] {
            assert!(r.has_private_path(s), "{s}");
        }
        // 一時フォルダ・リポジトリのルートの当て方は変えない。
        assert_eq!(r.text("${d}/var/folders/ab/cd12ef/T/x"), "${d}$TMPDIR/x");
        assert_eq!(r.text("$(x)/Users/someone/work/proj/a"), "$(x)./a");
    }

    #[test]
    fn values_are_walked() {
        let r = r();
        let ev = Evidence {
            summary: Some("落ちた: /Users/someone/work/proj/x".into()),
            log: Some("at /var/folders/ab/cd/T/y\nhome /home/someone".into()),
            script: Some("docs/daihon/state/scripts/a/s1-c1.sh".into()),
            ..Default::default()
        };
        let ev = r.evidence(ev);
        assert_eq!(ev.summary.as_deref(), Some("落ちた: ./x"));
        assert_eq!(ev.log.as_deref(), Some("at $TMPDIR/y\nhome ~"));
        assert_eq!(ev.script.as_deref(), Some("docs/daihon/state/scripts/a/s1-c1.sh"));
    }
}

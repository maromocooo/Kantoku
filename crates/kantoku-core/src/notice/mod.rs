//! 知らせ（設計メモ 5.3・6.1・6.2）。モデルを呼ばずに済む部分。
//!
//! * [`NoticeSink`] — 知らせを送る先の差し替え口。今の実装は試験用の出力先
//!   [`FileSink`]（`<リポジトリ>/.kantoku/notifications.jsonl` に 1 行 1 件の
//!   JSON を追記する）だけ。外部には送らない。
//! * [`Ledger`] — 「同じ中身では 2 回出さない」ための送信済みの記録
//!   （`<リポジトリ>/.kantoku/notices/sent.json`）。
//! * [`stuck`] — 詰まりの知らせ（6.2）。本文の形を固定し、出す条件は純粋な関数。
//! * [`manual`] — 人の確認リスト（5.3）。
//! * [`spikes`] — 先行調査の一覧（6.1）。
//!
//! 台本は `daihon-core` の口だけで読む（自前のパーサを持たない）。

pub mod manual;
pub mod spikes;
pub mod stuck;

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 台本の読み書きに使う共通クレート（呼び出し側とテストが同じ版を使えるように）。
pub use daihon_core;

/// 知らせの処理の結果。エラーは人が読む 1 行。
pub type NoticeResult<T> = Result<T, String>;

/// `<リポジトリ>/.kantoku`。
pub const STATE_DIR: &str = ".kantoku";
/// 試験用の出力先（`<リポジトリ>/` からの相対パス）。
pub const TEST_SINK_FILE: &str = ".kantoku/notifications.jsonl";
/// 送信済みの記録（`<リポジトリ>/` からの相対パス）。
pub const LEDGER_FILE: &str = ".kantoku/notices/sent.json";
/// 知らせの設定（`<リポジトリ>/` からの相対パス。なければ既定値）。
pub const CONFIG_FILE: &str = ".kantoku/notices.json";

/// 知らせの種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeKind {
    /// 予想外の詰まり（6.2）。
    Stuck,
    /// 人の確認リスト（5.3）。
    Manual,
    /// 期限を過ぎた先行調査（6.1）。
    SpikeOverdue,
    /// 先行調査が不可・条件つき可だった（6.1）。
    SpikeResult,
    /// 開発役が台本の場所か原本の場所を変えたので、試行を失格にした（修正ループ）。
    ScriptGuard,
    /// デーモンの自動の修正ループの待ち・止まり・入れられずに終わった回（daemon-auto-fix）。
    AutoFix,
}

impl NoticeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            NoticeKind::Stuck => "stuck",
            NoticeKind::Manual => "manual",
            NoticeKind::SpikeOverdue => "spike_overdue",
            NoticeKind::SpikeResult => "spike_result",
            NoticeKind::ScriptGuard => "script_guard",
            NoticeKind::AutoFix => "auto_fix",
        }
    }
}

/// 知らせ 1 件。試験用の出力先には、これを 1 行の JSON にして書く。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Notice {
    /// 書いた日時（RFC 3339）。
    pub at: String,
    pub kind: NoticeKind,
    /// 重複を防ぐ鍵（同じ鍵・同じ指紋なら 2 回出さない）。
    pub key: String,
    /// 中身の指紋（[`fingerprint`]）。
    pub fingerprint: String,
    /// 1 行の題名。
    pub title: String,
    /// 人が読む 1 画面の本文。
    pub body: String,
    /// `kantoku notify --test` の見本なら true。
    #[serde(default, skip_serializing_if = "is_false")]
    pub test: bool,
    /// 種類ごとの構造化した中身（詰まりなら [`stuck::StuckReport`] など）。
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub data: serde_json::Value,
}

fn is_false(b: &bool) -> bool {
    !*b
}

impl Notice {
    pub fn new(
        kind: NoticeKind,
        key: impl Into<String>,
        title: impl Into<String>,
        body: impl Into<String>,
    ) -> Self {
        let title = title.into();
        let body = body.into();
        Notice {
            at: chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false),
            kind,
            key: key.into(),
            fingerprint: fingerprint(&[&title, &body]),
            title,
            body,
            test: false,
            data: serde_json::Value::Null,
        }
    }

    /// 指紋を、表示の文面ではなく決まった中身から作り直す（本文に日時などが
    /// 入っても、同じ中身なら同じ指紋にするため）。
    pub fn with_fingerprint(mut self, fp: String) -> Self {
        self.fingerprint = fp;
        self
    }

    pub fn with_data(mut self, data: serde_json::Value) -> Self {
        self.data = data;
        self
    }
}

/// 送った先の控え。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Receipt {
    /// 出力先の名前（`test-file` など）。
    pub sink: String,
    /// 人に見せる出した先（ファイルのパスなど）。
    pub location: String,
}

/// 知らせを送る先の差し替え口。あとで出力先（デスクトップ通知・チャットなど）を
/// 足すときは、これを実装して [`send_once`] に渡す。
pub trait NoticeSink: Send + Sync {
    fn name(&self) -> &str;
    fn send(&self, notice: &Notice) -> NoticeResult<Receipt>;
}

/// 試験用の出力先: `<リポジトリ>/.kantoku/notifications.jsonl` に 1 行 1 件で追記する。
#[derive(Debug, Clone)]
pub struct FileSink {
    path: PathBuf,
}

impl FileSink {
    /// 任意のファイルに書く。
    pub fn new(path: impl Into<PathBuf>) -> Self {
        FileSink { path: path.into() }
    }

    /// リポジトリの既定の試験用の出力先。
    pub fn for_root(root: &Path) -> Self {
        FileSink::new(root.join(TEST_SINK_FILE))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 書く前の伏せ字。出力先が `<リポジトリ>/.kantoku/` の下なら、そのリポジトリを知っている。
    fn redactor(&self) -> crate::redact::Redactor {
        let root = self
            .path
            .ancestors()
            .find(|a| a.file_name().is_some_and(|n| n == STATE_DIR))
            .and_then(Path::parent)
            .and_then(|p| if p.is_absolute() { Some(p.to_path_buf()) } else { std::fs::canonicalize(p).ok() });
        match root {
            Some(r) => crate::redact::Redactor::for_repo(&r),
            None => crate::redact::Redactor::without_repo(),
        }
    }

    /// 書いた知らせを読み直す（壊れた行は飛ばす）。
    pub fn read_all(&self) -> Vec<Notice> {
        std::fs::read_to_string(&self.path)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }
}

impl NoticeSink for FileSink {
    fn name(&self) -> &str {
        "test-file"
    }

    fn send(&self, notice: &Notice) -> NoticeResult<Receipt> {
        if let Some(dir) = self.path.parent() {
            ensure_dir(dir)?;
        }
        // 本文などに入った絶対パス（ホーム・一時フォルダ・リポジトリ）は伏せてから書く。
        let notice = self.redactor().value(notice.clone());
        let line = serde_json::to_string(&notice)
            .map_err(|e| format!("知らせを JSON にできません: {e}"))?;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(|e| format!("{} を開けません: {e}", self.path.display()))?;
        writeln!(f, "{line}").map_err(|e| format!("{} に書けません: {e}", self.path.display()))?;
        Ok(Receipt {
            sink: self.name().to_string(),
            location: self.path.display().to_string(),
        })
    }
}

/// `dir` を作る。`.kantoku/` の直下なら、中身を git に載せない `.gitignore` も置く
/// （見張りと同じ作り）。
fn ensure_dir(dir: &Path) -> NoticeResult<()> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{} を作れません: {e}", dir.display()))?;
    let state = dir
        .ancestors()
        .find(|a| a.file_name().is_some_and(|n| n == STATE_DIR))
        .map(Path::to_path_buf);
    if let Some(state) = state {
        let gi = state.join(".gitignore");
        if !gi.exists() {
            let _ = std::fs::write(gi, "# Kantoku の作業用の状態（git に載せない）\n*\n");
        }
    }
    Ok(())
}

/// 送信済みの記録の 1 件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerEntry {
    pub fingerprint: String,
    pub at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finding: Option<String>,
}

/// 送信済みの記録（鍵 → 最後に送った中身の指紋）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ledger {
    #[serde(default)]
    pub sent: BTreeMap<String, LedgerEntry>,
    #[serde(skip)]
    path: Option<PathBuf>,
}

impl Ledger {
    /// `<リポジトリ>/.kantoku/notices/sent.json` を読む（なければ空）。
    pub fn load_for_root(root: &Path) -> Self {
        Self::load(&root.join(LEDGER_FILE))
    }

    pub fn load(path: &Path) -> Self {
        let mut l: Ledger = std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        l.path = Some(path.to_path_buf());
        l
    }

    pub fn get(&self, key: &str) -> Option<&LedgerEntry> {
        self.sent.get(key)
    }

    /// この鍵で、この指紋の知らせをもう送ったか。
    pub fn already_sent(&self, key: &str, fingerprint: &str) -> bool {
        self.sent
            .get(key)
            .is_some_and(|e| e.fingerprint == fingerprint)
    }

    pub fn record(&mut self, key: &str, entry: LedgerEntry) {
        self.sent.insert(key.to_string(), entry);
    }

    pub fn save(&self) -> NoticeResult<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(dir) = path.parent() {
            ensure_dir(dir)?;
        }
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, text + "\n")
            .map_err(|e| format!("{} に書けません: {e}", tmp.display()))?;
        std::fs::rename(&tmp, path).map_err(|e| format!("{} に書けません: {e}", path.display()))
    }
}

/// [`send_once`] の結果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum SendOutcome {
    Sent(Receipt),
    /// 同じ鍵・同じ指紋をもう送っていた。
    AlreadySent {
        at: String,
    },
}

/// 同じ鍵・同じ指紋をまだ送っていなければ送り、送信済みに記録する。
pub fn send_once(
    sink: &dyn NoticeSink,
    ledger: &mut Ledger,
    notice: &Notice,
) -> NoticeResult<SendOutcome> {
    if let Some(e) = ledger
        .get(&notice.key)
        .filter(|e| e.fingerprint == notice.fingerprint)
    {
        return Ok(SendOutcome::AlreadySent { at: e.at.clone() });
    }
    let receipt = sink.send(notice)?;
    ledger.record(
        &notice.key,
        LedgerEntry {
            fingerprint: notice.fingerprint.clone(),
            at: notice.at.clone(),
            finding: None,
        },
    );
    ledger.save()?;
    Ok(SendOutcome::Sent(receipt))
}

/// 中身の指紋（FNV-1a 64 ビット。Rust の版が変わっても同じ値になる）。
pub fn fingerprint(parts: &[&str]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for p in parts {
        for b in p.as_bytes().iter().chain(std::iter::once(&0x1f)) {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    format!("{h:016x}")
}

/// 知らせの設定（`<リポジトリ>/.kantoku/notices.json`。どの項目も省略できる）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NoticeConfig {
    pub stuck: stuck::StuckConfig,
}

impl NoticeConfig {
    /// 読めなければ既定値（設定の誤りで知らせが止まらないように）。
    pub fn load_for_root(root: &Path) -> Self {
        std::fs::read_to_string(root.join(CONFIG_FILE))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }
}

/// `daihon-core` で台本を開く（エラーは 1 行の文に）。
pub fn open_project(root: &Path) -> NoticeResult<daihon_core::Project> {
    daihon_core::Project::open(root)
        .map_err(|e| format!("台本を開けません（{}）: {e}", root.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_is_stable_and_separates_parts() {
        assert_eq!(fingerprint(&["a", "b"]), fingerprint(&["a", "b"]));
        assert_ne!(fingerprint(&["ab", ""]), fingerprint(&["a", "b"]));
        assert_eq!(fingerprint(&[]), "cbf29ce484222325");
    }

    #[test]
    fn file_sink_appends_lines_and_ignores_state_dir() {
        let dir = tempfile::tempdir().unwrap();
        let sink = FileSink::for_root(dir.path());
        let n = Notice::new(NoticeKind::Manual, "manual", "題名", "本文");
        sink.send(&n).unwrap();
        sink.send(&n).unwrap();
        assert_eq!(sink.read_all().len(), 2);
        let gi = std::fs::read_to_string(dir.path().join(".kantoku/.gitignore")).unwrap();
        assert_eq!(gi.lines().last(), Some("*"));
    }

    #[test]
    fn file_sink_redacts_absolute_paths() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        let sink = FileSink::for_root(&root);
        let body = format!("落ちた: {}/src/a.rs と /Users/someone/x と /var/folders/ab/cd/T/y", root.display());
        let n = Notice::new(NoticeKind::Stuck, "stuck:x", "題名", body)
            .with_data(serde_json::json!({ "log": "/home/someone/z" }));
        sink.send(&n).unwrap();
        let got = &sink.read_all()[0];
        assert_eq!(got.body, "落ちた: ./src/a.rs と ~/x と $TMPDIR/y");
        assert_eq!(got.data["log"], "~/z");
        assert_eq!(got.fingerprint, n.fingerprint, "the dedupe key is unchanged");
    }

    #[test]
    fn send_once_skips_same_fingerprint_and_resends_changes() {
        let dir = tempfile::tempdir().unwrap();
        let sink = FileSink::for_root(dir.path());
        let mut ledger = Ledger::load_for_root(dir.path());
        let a = Notice::new(NoticeKind::Manual, "manual", "t", "one");
        assert!(matches!(
            send_once(&sink, &mut ledger, &a).unwrap(),
            SendOutcome::Sent(_)
        ));
        let mut reloaded = Ledger::load_for_root(dir.path());
        assert!(matches!(
            send_once(&sink, &mut reloaded, &a).unwrap(),
            SendOutcome::AlreadySent { .. }
        ));
        let b = Notice::new(NoticeKind::Manual, "manual", "t", "two");
        assert!(matches!(
            send_once(&sink, &mut reloaded, &b).unwrap(),
            SendOutcome::Sent(_)
        ));
        assert_eq!(sink.read_all().len(), 2);
    }
}

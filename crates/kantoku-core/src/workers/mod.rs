//! Worker agents (claude / codex / agy): routing and execution.
//!
//! * [`WorkerRouter`] picks the worker for a plan step from its task kind,
//!   keywords, complexity and failure-recovery context, and records why
//!   (`routing_reason`).
//! * [`WorkerRunner`] implementations launch the real CLIs
//!   ([`ClaudeWorkerRunner`], [`CodexWorkerRunner`], [`AgyWorkerRunner`]) and
//!   collect a structured [`WorkerRunResult`] (output, exit code, changed
//!   files, duration). [`MockWorkerRunner`] runs in-process for tests.

mod command;
mod router;
mod runner;
pub mod workspace;
pub mod worktree;

pub use command::{
    parse_agent_choice, AgentChoice, CommandWorkerRunner, CMD_PREFIX, PROMPT_FILE_ENV, ROOT_ENV,
};
pub use router::{PreviousAttempt, RoutingDecision, RoutingInput, WorkerRouter};
pub use runner::{
    parse_markers, run_worker, run_worker_with_logger, AgyWorkerRunner, ClaudeWorkerRunner, CodexWorkerRunner,
    ExecOutcome, MockResponse, MockWorkerRunner, WorkerMarkers, WorkerRunResult, WorkerRunner, WorkerSet,
    WorkerTask,
};

use serde::{Deserialize, Serialize};

/// 修正ループの開発役のプロセスに付ける目印（環境変数）。Daihon は、この変数が空でない
/// 環境から打った `daihon check`・`daihon approve` と、この環境で出したページ
/// （`daihon view --serve`）の記録を断る（開発役からは人の記録ができない）。
/// 見張りが走らせる再実行用スクリプトには付けない（[`crate::watch`] が外してから起動する）。
pub const DEVELOPER_MARK_ENV: &str = "DAIHON_AGENT";
/// [`DEVELOPER_MARK_ENV`] の値。
pub const DEVELOPER_MARK_VALUE: &str = "kantoku-developer";
/// 修正ループや Sakka の実行の中から呼ばれたことを示す印（環境変数）。修正ループの開発役のプロセスに
/// [`DEVELOPER_MARK_ENV`] と一緒に付ける。入口（`gekidan ask`・`gekidan new`・`gekidan answer`）と
/// `kantoku fix --enqueue`・`--dequeue` は、この印があるときだけ断る（[`DEVELOPER_MARK_ENV`] だけの、
/// 外から呼ぶエージェントは受け付ける）。見張りが走らせる再実行用スクリプトには付けない。
pub const INSIDE_RUN_ENV: &str = "GEKIDAN_INSIDE_RUN";
/// 親の環境に [`INSIDE_RUN_ENV`] が無いときに付ける値。
pub const INSIDE_RUN_VALUE: &str = "kantoku-fix";

/// 開発役に付ける [`INSIDE_RUN_ENV`] の値。親の環境に空でない値があれば上書きせずにそれを使う
/// （どの実行の中から呼ばれたかが残るように）。無ければ [`INSIDE_RUN_VALUE`]。
pub fn inside_run_mark(parent: Option<&str>) -> String {
    match parent {
        Some(v) if !v.trim().is_empty() => v.to_string(),
        _ => INSIDE_RUN_VALUE.to_string(),
    }
}

/// 修正ループの開発役のプロセスに付ける環境変数（目印と、中から呼ばれた印）。
pub fn developer_env() -> Vec<(String, String)> {
    vec![
        (DEVELOPER_MARK_ENV.to_string(), DEVELOPER_MARK_VALUE.to_string()),
        (INSIDE_RUN_ENV.to_string(), inside_run_mark(std::env::var(INSIDE_RUN_ENV).ok().as_deref())),
    ]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerKind {
    Claude,
    Codex,
    Agy,
    /// `cmd:<コマンド行>`: an external command in place of a model (a fake
    /// for observing the flows, or a local model). Never picked by routing
    /// (not in [`WorkerKind::ALL`]) and not accepted by [`WorkerKind::parse`].
    Command,
}

impl WorkerKind {
    pub const ALL: [WorkerKind; 3] = [WorkerKind::Claude, WorkerKind::Codex, WorkerKind::Agy];

    pub fn as_str(self) -> &'static str {
        match self {
            WorkerKind::Claude => "claude",
            WorkerKind::Codex => "codex",
            WorkerKind::Agy => "agy",
            WorkerKind::Command => "cmd",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "claude" => Some(WorkerKind::Claude),
            "codex" => Some(WorkerKind::Codex),
            "agy" => Some(WorkerKind::Agy),
            _ => None,
        }
    }

    /// What this worker is good at (used in routing reasons).
    pub fn strength_ja(self) -> &'static str {
        match self {
            WorkerKind::Claude => "設計・複雑な複数ファイル実装に強い",
            WorkerKind::Codex => "検証・テスト・差分修正・見張りに強い",
            WorkerKind::Agy => "定型生成・軽量調査・ドキュメントに強い",
            WorkerKind::Command => "外部コマンド（偽のモデル・ローカルのモデル）",
        }
    }
}

impl std::fmt::Display for WorkerKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The nature of a plan step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    Design,
    Implement,
    Refactor,
    Test,
    Verify,
    Fix,
    Review,
    Docs,
    Research,
    Boilerplate,
    Other,
}

impl TaskKind {
    pub fn as_str(self) -> &'static str {
        match self {
            TaskKind::Design => "design",
            TaskKind::Implement => "implement",
            TaskKind::Refactor => "refactor",
            TaskKind::Test => "test",
            TaskKind::Verify => "verify",
            TaskKind::Fix => "fix",
            TaskKind::Review => "review",
            TaskKind::Docs => "docs",
            TaskKind::Research => "research",
            TaskKind::Boilerplate => "boilerplate",
            TaskKind::Other => "other",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "design" => TaskKind::Design,
            "implement" | "implementation" => TaskKind::Implement,
            "refactor" => TaskKind::Refactor,
            "test" | "tests" => TaskKind::Test,
            "verify" | "verification" => TaskKind::Verify,
            "fix" => TaskKind::Fix,
            "review" => TaskKind::Review,
            "docs" | "doc" | "documentation" => TaskKind::Docs,
            "research" => TaskKind::Research,
            "boilerplate" | "scaffold" => TaskKind::Boilerplate,
            "other" => TaskKind::Other,
            _ => return None,
        })
    }

    pub fn label_ja(self) -> &'static str {
        match self {
            TaskKind::Design => "設計",
            TaskKind::Implement => "実装",
            TaskKind::Refactor => "リファクタリング",
            TaskKind::Test => "テスト",
            TaskKind::Verify => "検証",
            TaskKind::Fix => "修正",
            TaskKind::Review => "レビュー",
            TaskKind::Docs => "ドキュメント",
            TaskKind::Research => "調査",
            TaskKind::Boilerplate => "定型生成",
            TaskKind::Other => "その他",
        }
    }

    /// Steps of these kinds are expected to change files.
    pub fn expects_changes(self) -> bool {
        matches!(
            self,
            TaskKind::Implement | TaskKind::Refactor | TaskKind::Test | TaskKind::Fix | TaskKind::Docs
                | TaskKind::Boilerplate
        )
    }

    /// Infer the kind from free text (Japanese or English).
    pub fn infer(text: &str) -> TaskKind {
        let t = text.to_lowercase();
        let has = |words: &[&str]| words.iter().any(|w| t.contains(w));
        if has(&["修正", "直す", "fix", "bug", "バグ"]) {
            TaskKind::Fix
        } else if has(&["テスト", "test"]) {
            TaskKind::Test
        } else if has(&["検証", "verify", "動作確認", "lint", "見張り"]) {
            TaskKind::Verify
        } else if has(&["レビュー", "review"]) {
            TaskKind::Review
        } else if has(&["readme", "ドキュメント", "docs", "使い方", "マニュアル", "document"]) {
            TaskKind::Docs
        } else if has(&["調査", "research", "investigate", "リサーチ"]) {
            TaskKind::Research
        } else if has(&["雛形", "定型", "boilerplate", "scaffold", "テンプレート"]) {
            TaskKind::Boilerplate
        } else if has(&["リファクタ", "refactor"]) {
            TaskKind::Refactor
        } else if has(&["設計", "design", "アーキテクチャ", "architecture"]) {
            TaskKind::Design
        } else if has(&["実装", "implement", "作成", "作る", "build", "追加", "create"]) {
            TaskKind::Implement
        } else {
            TaskKind::Other
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_round_trip() {
        for k in WorkerKind::ALL {
            assert_eq!(WorkerKind::parse(k.as_str()), Some(k));
        }
        assert_eq!(TaskKind::parse("Implement"), Some(TaskKind::Implement));
        assert_eq!(TaskKind::parse("??"), None);
    }

    #[test]
    fn infer_task_kind() {
        assert_eq!(TaskKind::infer("greet.sh のテストを書く"), TaskKind::Test);
        assert_eq!(TaskKind::infer("README に使い方を書く"), TaskKind::Docs);
        assert_eq!(TaskKind::infer("CLI を実装する"), TaskKind::Implement);
        assert_eq!(TaskKind::infer("全体設計"), TaskKind::Design);
        assert_eq!(TaskKind::infer("失敗したビルドを修正"), TaskKind::Fix);
    }
}

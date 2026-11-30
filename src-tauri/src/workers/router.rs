//! Rule-based worker selection with an explainable `routing_reason`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::{TaskKind, WorkerKind};

/// What happened in the previous attempt of the same step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviousAttempt {
    pub worker: WorkerKind,
    /// Non-zero exit / timeout / launch failure.
    pub failed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutingInput<'a> {
    pub title: &'a str,
    pub instructions: &'a str,
    pub kind: Option<TaskKind>,
    pub expected_paths: &'a [String],
    pub previous: Option<PreviousAttempt>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutingDecision {
    pub worker: WorkerKind,
    pub task_kind: TaskKind,
    pub reason: String,
    pub scores: BTreeMap<WorkerKind, i32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerRouter {
    enabled: Vec<WorkerKind>,
    default_implementer: Option<WorkerKind>,
}

impl Default for WorkerRouter {
    fn default() -> Self {
        Self::new(WorkerKind::ALL.to_vec())
    }
}

const CLAUDE_WORDS: &[&str] = &[
    "設計", "アーキテクチャ", "実装", "複数ファイル", "全体", "リファクタ", "機能追加", "design",
    "architecture", "implement", "refactor", "feature", "multi-file",
];
const CODEX_WORDS: &[&str] = &[
    "テスト", "検証", "修正", "差分", "レビュー", "見張り", "lint", "型チェック", "ビルド確認",
    "test", "verify", "fix", "diff", "review", "patch", "bug",
];
const AGY_WORDS: &[&str] = &[
    "ドキュメント", "readme", "使い方", "定型", "雛形", "テンプレート", "調査", "要約", "docs",
    "document", "boilerplate", "scaffold", "research", "summary", "changelog",
];
const COMPLEX_WORDS: &[&str] = &["複雑", "複数ファイル", "アーキテクチャ", "大規模", "complex", "multi-file", "architecture"];

fn kind_affinity(kind: TaskKind) -> Option<WorkerKind> {
    match kind {
        TaskKind::Design | TaskKind::Implement | TaskKind::Refactor => Some(WorkerKind::Claude),
        TaskKind::Test | TaskKind::Verify | TaskKind::Fix | TaskKind::Review => Some(WorkerKind::Codex),
        TaskKind::Docs | TaskKind::Research | TaskKind::Boilerplate => Some(WorkerKind::Agy),
        TaskKind::Other => None,
    }
}

impl WorkerRouter {
    /// Only `enabled` workers are ever selected (falls back to all if empty).
    pub fn new(enabled: Vec<WorkerKind>) -> Self {
        let enabled = if enabled.is_empty() {
            WorkerKind::ALL.to_vec()
        } else {
            enabled
        };
        Self {
            enabled,
            default_implementer: None,
        }
    }

    /// Prefer `worker` for implementation tasks (`TaskKind::Implement` / `Other`)
    /// when it is enabled and no previous failure forces a fallback.
    pub fn with_default_implementer(mut self, worker: WorkerKind) -> Self {
        self.default_implementer = Some(worker);
        self
    }

    pub fn route(&self, input: &RoutingInput<'_>) -> RoutingDecision {
        let text = format!("{}\n{}", input.title, input.instructions).to_lowercase();
        let kind = input
            .kind
            .unwrap_or_else(|| TaskKind::infer(&format!("{} {}", input.title, input.instructions)));
        let mut scores: BTreeMap<WorkerKind, i32> = WorkerKind::ALL.iter().map(|k| (*k, 0)).collect();
        let mut notes: Vec<String> = Vec::new();

        if let Some(def_impl) = self
            .default_implementer
            .filter(|w| self.enabled.contains(w))
            .filter(|_| matches!(kind, TaskKind::Implement | TaskKind::Other))
        {
            *scores.get_mut(&def_impl).unwrap() += 14;
            notes.push(format!("既定の実装ワーカー設定 → {def_impl}"));
        } else if let Some(w) = kind_affinity(kind) {
            *scores.get_mut(&w).unwrap() += 10;
            notes.push(format!("種別「{}」→ {w}（{}）", kind.label_ja(), w.strength_ja()));
        }

        for (worker, words) in [
            (WorkerKind::Claude, CLAUDE_WORDS),
            (WorkerKind::Codex, CODEX_WORDS),
            (WorkerKind::Agy, AGY_WORDS),
        ] {
            let hits: Vec<&str> = words.iter().copied().filter(|w| text.contains(w)).collect();
            if !hits.is_empty() {
                *scores.get_mut(&worker).unwrap() += (hits.len() as i32 * 2).min(6);
                notes.push(format!("キーワード {} → {worker}", hits.join("/")));
            }
        }

        let complex = input.expected_paths.len() >= 4 || COMPLEX_WORDS.iter().any(|w| text.contains(w));
        if complex {
            *scores.get_mut(&WorkerKind::Claude).unwrap() += 5;
            notes.push("複雑度が高い（複数ファイル・設計判断を伴う）→ claude".into());
        }

        if let Some(prev) = &input.previous {
            if prev.failed {
                let to = if prev.worker == WorkerKind::Codex {
                    WorkerKind::Claude
                } else {
                    WorkerKind::Codex
                };
                *scores.get_mut(&to).unwrap() += 12;
                *scores.get_mut(&prev.worker).unwrap() -= 4;
                notes.push(format!(
                    "失敗リカバリ: 前回 {} が異常終了したため {to} に切り替え（{}）",
                    prev.worker,
                    to.strength_ja()
                ));
            } else {
                *scores.get_mut(&prev.worker).unwrap() += 3;
                notes.push(format!("軌道修正の再実行: 文脈を持つ {} を継続", prev.worker));
            }
        }

        // Highest score among enabled workers; ties: claude > codex > agy.
        let worker = WorkerKind::ALL
            .iter()
            .copied()
            .filter(|w| self.enabled.contains(w))
            .max_by(|a, b| scores[a].cmp(&scores[b]).then_with(|| b.cmp(a)))
            .unwrap_or(WorkerKind::Claude);
        if notes.is_empty() {
            notes.push(format!("明確な手掛かりがないため既定の {worker} を選択"));
        }
        let best_overall = WorkerKind::ALL
            .iter()
            .copied()
            .max_by(|a, b| scores[a].cmp(&scores[b]).then_with(|| b.cmp(a)))
            .unwrap_or(worker);
        if best_overall != worker {
            notes.push(format!("{best_overall} は無効化されているため {worker} で代替"));
        }
        let score_line = scores
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(", ");
        RoutingDecision {
            worker,
            task_kind: kind,
            reason: format!("{}（スコア: {score_line}）", notes.join("; ")),
            scores,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(title: &str, kind: Option<TaskKind>) -> RoutingDecision {
        WorkerRouter::default().route(&RoutingInput {
            title,
            instructions: "",
            kind,
            expected_paths: &[],
            previous: None,
        })
    }

    #[test]
    fn routes_by_nature_of_task() {
        assert_eq!(route("全体設計と複数ファイルの実装", None).worker, WorkerKind::Claude);
        assert_eq!(route("ユニットテストを追加して検証", None).worker, WorkerKind::Codex);
        assert_eq!(route("README に使い方を書く", None).worker, WorkerKind::Agy);
        assert_eq!(route("何か", Some(TaskKind::Review)).worker, WorkerKind::Codex);
    }

    #[test]
    fn failure_recovery_switches_worker_and_explains() {
        let d = WorkerRouter::default().route(&RoutingInput {
            title: "CLI を実装する",
            instructions: "",
            kind: Some(TaskKind::Implement),
            expected_paths: &[],
            previous: Some(PreviousAttempt {
                worker: WorkerKind::Claude,
                failed: true,
            }),
        });
        assert_eq!(d.worker, WorkerKind::Codex);
        assert!(d.reason.contains("失敗リカバリ"), "{}", d.reason);
    }

    #[test]
    fn disabled_worker_is_never_chosen() {
        let d = WorkerRouter::new(vec![WorkerKind::Claude, WorkerKind::Codex]).route(&RoutingInput {
            title: "README を書く",
            instructions: "",
            kind: Some(TaskKind::Docs),
            expected_paths: &[],
            previous: None,
        });
        assert_ne!(d.worker, WorkerKind::Agy);
        assert!(d.reason.contains("無効化"));
    }
}

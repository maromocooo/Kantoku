//! Parallel-parts workflow model, dependency wave planner, human-checkpoint
//! wakeup signal, and focused part worker prompts.
//!
//! A scenario/request can be decomposed into an unbounded number of parts
//! (`PartState`), each with its own `part_key`, `depends_on`, acceptance
//! criteria, and per-part verification commands. Independent parts develop and
//! run unit tests concurrently inside isolated `git worktree`s up to
//! `max_parallel_workers`.

use std::collections::{HashMap, HashSet};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::context::OverseerContext;
use crate::llm::{StepDraft, VerificationResult};
use crate::memory::{ChangedFile, PlanStep};
use crate::workers::worktree::sanitize_part_key;
use crate::workers::{TaskKind, WorkerKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionStrategy {
    #[default]
    Sequential,
    ParallelParts,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PartStatus {
    /// Waiting for an available worker slot or upstream `depends_on` parts.
    #[default]
    Pending,
    /// Worker agent is implementing this part inside its isolated worktree.
    Running,
    /// Per-part verification commands are executing inside its worktree.
    Verifying,
    /// Per-part tests passed; waiting for user OK or revision feedback.
    ReviewPending,
    /// Worker hit a genuine unresolvable blocker and asked the user a question.
    NeedsInput,
    /// User approved this part; ready to merge back into the main tree.
    Approved,
    /// User requested revisions; queued to re-run inside the same worktree.
    Revising,
    /// Merging this part's worktree branch back into the main repository.
    Merging,
    /// Merged into the main repository (unlocks downstream parts).
    Merged,
    /// Could not be completed within retry limits or merge failed.
    Failed,
}

impl PartStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            PartStatus::Pending => "pending",
            PartStatus::Running => "running",
            PartStatus::Verifying => "verifying",
            PartStatus::ReviewPending => "review_pending",
            PartStatus::NeedsInput => "needs_input",
            PartStatus::Approved => "approved",
            PartStatus::Revising => "revising",
            PartStatus::Merging => "merging",
            PartStatus::Merged => "merged",
            PartStatus::Failed => "failed",
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, PartStatus::Merged | PartStatus::Failed)
    }

    pub fn is_active(self) -> bool {
        matches!(self, PartStatus::Running | PartStatus::Verifying | PartStatus::Merging)
    }
}

/// Persisted state of one decomposed part inside `PlanDetails.parts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PartState {
    pub step_id: String,
    pub part_key: String,
    pub title: String,
    /// Computed topological wave (0 = no dependencies, 1 = depends on wave 0, ...).
    pub wave: usize,
    pub depends_on: Vec<String>,
    /// Required link to one or more Daihon check IDs (`daihon_check_id`) that this part implements.
    #[serde(default)]
    pub capability_ids: Vec<String>,
    pub acceptance_criteria: Vec<String>,
    pub verification_commands: Vec<String>,
    pub status: PartStatus,
    pub assigned_agent: Option<String>,
    pub worktree_path: Option<String>,
    pub branch_name: Option<String>,
    pub attempts: u32,
    pub summary: Option<String>,
    /// Worker's self-reported outcome (`KANTOKU_ACHIEVED:`).
    #[serde(default)]
    pub last_achieved: Option<String>,
    /// Decisions the worker reported via `KANTOKU_DECISION:`.
    #[serde(default)]
    pub last_decisions: Vec<String>,
    /// Spec changes/adjustments reported via `KANTOKU_SPEC_CHANGE:`.
    #[serde(default)]
    pub last_spec_changes: Vec<String>,
    pub changed_files: Vec<ChangedFile>,
    pub verification_results: Vec<VerificationResult>,
    pub review_feedback: Option<String>,
    pub pending_question_id: Option<String>,
    pub blocker_question: Option<String>,
    pub error: Option<String>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
}

impl Default for PartState {
    fn default() -> Self {
        Self {
            step_id: String::new(),
            part_key: String::new(),
            title: String::new(),
            wave: 0,
            depends_on: Vec::new(),
            capability_ids: Vec::new(),
            acceptance_criteria: Vec::new(),
            verification_commands: Vec::new(),
            status: PartStatus::Pending,
            assigned_agent: None,
            worktree_path: None,
            branch_name: None,
            attempts: 0,
            summary: None,
            last_achieved: None,
            last_decisions: Vec::new(),
            last_spec_changes: Vec::new(),
            changed_files: Vec::new(),
            verification_results: Vec::new(),
            review_feedback: None,
            pending_question_id: None,
            blocker_question: None,
            error: None,
            started_at: None,
            finished_at: None,
        }
    }
}

/// Thread-safe wakeup signal used when a user approves or requests revisions
/// on a `review_pending` part so the coordinator wakes immediately instead of
/// polling.
#[derive(Default)]
pub struct PartDecisionSignal {
    seq: Mutex<u64>,
    cv: Condvar,
}

impl PartDecisionSignal {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn current(&self) -> u64 {
        self.seq.lock().map(|g| *g).unwrap_or(0)
    }

    pub fn notify(&self) {
        if let Ok(mut g) = self.seq.lock() {
            *g = g.wrapping_add(1);
            self.cv.notify_all();
        }
    }

    /// Block until `notify()` advances `seq` past `seen` or `timeout` elapses.
    pub fn wait_since(&self, seen: u64, timeout: Duration) -> u64 {
        let Ok(guard) = self.seq.lock() else {
            std::thread::sleep(timeout);
            return seen;
        };
        if *guard != seen {
            return *guard;
        }
        match self.cv.wait_timeout(guard, timeout) {
            Ok((g, _)) => *g,
            Err(_) => seen,
        }
    }
}

/// Build initial [`PartState`] entries from persisted `PlanStep`s and their
/// corresponding `StepDraft` metadata (supports any number of parts — no cap).
pub fn build_parts_from_drafts(steps: &[PlanStep], drafts: &[StepDraft]) -> Vec<PartState> {
    let mut used = HashSet::new();
    let mut parts: Vec<PartState> = steps
        .iter()
        .enumerate()
        .map(|(idx, step)| {
            let draft = drafts.get(idx);
            let raw_key = draft
                .and_then(|d| d.part_key.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(sanitize_part_key)
                .unwrap_or_else(|| format!("part-{}", idx + 1));
            let mut key = raw_key.clone();
            let mut suffix = 2usize;
            while !used.insert(key.clone()) {
                key = format!("{raw_key}-{suffix}");
                suffix += 1;
            }
            PartState {
                step_id: step.id.clone(),
                part_key: key,
                title: step.title.clone(),
                wave: 0,
                depends_on: draft
                    .map(|d| {
                        d.depends_on
                            .iter()
                            .map(|dep| sanitize_part_key(dep))
                            .filter(|s| !s.is_empty())
                            .collect()
                    })
                    .unwrap_or_default(),
                capability_ids: draft
                    .map(|d| {
                        d.capability_ids
                            .iter()
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect()
                    })
                    .unwrap_or_default(),
                acceptance_criteria: draft
                    .map(|d| {
                        d.acceptance_criteria
                            .iter()
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect()
                    })
                    .unwrap_or_default(),
                verification_commands: draft
                    .map(|d| {
                        d.verification_commands
                            .iter()
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect()
                    })
                    .unwrap_or_default(),
                status: PartStatus::Pending,
                assigned_agent: step.assigned_agent.clone(),
                ..Default::default()
            }
        })
        .collect();
    compute_waves(&mut parts);
    parts
}

/// Synthesize [`PartState`] entries when an existing sequential plan is toggled
/// to parallel-parts mode on the PlanCard before approval.
pub fn synthesize_parts_from_steps(steps: &[PlanStep]) -> Vec<PartState> {
    let mut parts: Vec<PartState> = steps
        .iter()
        .enumerate()
        .map(|(idx, step)| {
            let key = format!("part-{}", idx + 1);
            let kind = step.kind.as_deref().and_then(TaskKind::parse);
            // If step 1 is a design/scaffold step, subsequent steps depend on it
            // so implementation/docs parts can run in parallel after foundation.
            let depends_on = if idx == 0 {
                vec![]
            } else if matches!(kind, Some(TaskKind::Test | TaskKind::Verify)) && idx >= 2 {
                // Final test/verify steps depend on earlier non-test parts.
                (1..=idx).map(|n| format!("part-{n}")).collect()
            } else if steps
                .first()
                .and_then(|s| s.kind.as_deref())
                .and_then(TaskKind::parse)
                == Some(TaskKind::Design)
            {
                vec!["part-1".into()]
            } else {
                vec![]
            };
            PartState {
                step_id: step.id.clone(),
                part_key: key,
                title: step.title.clone(),
                wave: 0,
                depends_on,
                acceptance_criteria: vec![],
                verification_commands: vec![],
                status: PartStatus::Pending,
                assigned_agent: step.assigned_agent.clone(),
                ..Default::default()
            }
        })
        .collect();
    compute_waves(&mut parts);
    parts
}

/// Sanitize `depends_on` (drop unknown keys, self-links and break any cycles)
/// and assign topological `wave` depth (0, 1, 2, ...).
pub fn compute_waves(parts: &mut [PartState]) {
    let key_to_idx: HashMap<String, usize> = parts
        .iter()
        .enumerate()
        .map(|(i, p)| (p.part_key.clone(), i))
        .collect();

    // Remove unknown / self dependencies and duplicates.
    for part in parts.iter_mut() {
        let own = part.part_key.clone();
        let mut seen = HashSet::new();
        part.depends_on
            .retain(|d| d != &own && key_to_idx.contains_key(d) && seen.insert(d.clone()));
    }

    // Break any cycles deterministically using DFS (drop back-edges).
    let n = parts.len();
    let mut state = vec![0u8; n]; // 0 = unvisited, 1 = visiting, 2 = done
    fn break_cycles(i: usize, parts: &mut [PartState], key_to_idx: &HashMap<String, usize>, state: &mut [u8]) {
        state[i] = 1;
        let deps = parts[i].depends_on.clone();
        let mut kept = Vec::with_capacity(deps.len());
        for dep in deps {
            let Some(&j) = key_to_idx.get(&dep) else { continue };
            if state[j] == 1 {
                // Back-edge forms a cycle; drop it.
                continue;
            }
            if state[j] == 0 {
                break_cycles(j, parts, key_to_idx, state);
            }
            kept.push(dep);
        }
        parts[i].depends_on = kept;
        state[i] = 2;
    }
    for i in 0..n {
        if state[i] == 0 {
            break_cycles(i, parts, &key_to_idx, &mut state);
        }
    }

    // Compute longest-path wave depth in the DAG.
    let mut memo: Vec<Option<usize>> = vec![None; n];
    fn depth(i: usize, parts: &[PartState], key_to_idx: &HashMap<String, usize>, memo: &mut [Option<usize>]) -> usize {
        if let Some(d) = memo[i] {
            return d;
        }
        let d = parts[i]
            .depends_on
            .iter()
            .filter_map(|dep| key_to_idx.get(dep).copied())
            .map(|j| depth(j, parts, key_to_idx, memo) + 1)
            .max()
            .unwrap_or(0);
        memo[i] = Some(d);
        d
    }
    for i in 0..n {
        let w = depth(i, parts, &key_to_idx, &mut memo);
        parts[i].wave = w;
    }
}

/// Focused worker prompt for developing (or revising) a single isolated part.
#[allow(clippy::too_many_arguments)]
pub fn build_part_worker_prompt(
    ctx: &OverseerContext,
    step: &PlanStep,
    part: &PartState,
    targeted_capabilities: &[(String, String)],
    total_parts: usize,
    worker: WorkerKind,
    merged_prereqs: &[(String, String, String)],
    retry_reason: Option<&str>,
) -> String {
    let kind = step.kind.as_deref().and_then(TaskKind::parse);
    let mut out = format!(
        "# Kantoku パーツ並列開発の作業指示\n\
         あなたは作業エージェント（{worker}）です。独立した git worktree 内で、担当パーツ「{}」（`{}`）だけを実装・単体テストしてください。\n\n",
        part.title, part.part_key
    );
    out.push_str(&format!("## シナリオ全体の目標\n{}\n\n", ctx.approved_plan.goal));
    out.push_str(&format!("## 当初のユーザー要望\n{}\n\n", ctx.original_request.trim()));
    if !targeted_capabilities.is_empty() {
        out.push_str("## このパーツが担当する「できること」項目（Daihon 正本）\n");
        for (cid, title) in targeted_capabilities {
            out.push_str(&format!("- `{cid}`: {title}\n"));
        }
        out.push('\n');
    }
    if let Some(d) = &ctx.daihon_focus {
        if d.scenario_id.is_some() {
            out.push_str(&format!("## Daihon の本筋\n{}\n\n", d.headline()));
        }
    }
    if !merged_prereqs.is_empty() {
        out.push_str("## すでに統合済みの前提パーツ\n");
        for (key, title, summary) in merged_prereqs {
            out.push_str(&format!("- `{key}`「{title}」: {summary}\n"));
        }
        out.push('\n');
    }
    out.push_str(&format!(
        "## 今回担当するパーツ（全 {total_parts} パーツ中・Wave {}）\n\
         - パーツ ID: `{}`\n\
         - タイトル: {}\n\
         - 種別: {}\n\
         - 指示:\n{}\n\
         - 変更してよいファイル範囲: {}\n",
        part.wave + 1,
        part.part_key,
        part.title,
        kind.map(|k| k.label_ja()).unwrap_or("-"),
        step.instructions.as_deref().unwrap_or(&step.title),
        if step.expected_paths.is_empty() {
            "このパーツの実装と単体テストに必要なファイルのみ".to_string()
        } else {
            step.expected_paths.join(", ")
        }
    ));
    if !part.acceptance_criteria.is_empty() {
        out.push_str("\n## このパーツの受け入れ基準（意図どおりか確認する観点）\n");
        for c in &part.acceptance_criteria {
            out.push_str(&format!("- {c}\n"));
        }
    }
    if !part.verification_commands.is_empty() {
        out.push_str("\n## 完了後に自動実行されるパーツ単体テスト\n");
        for cmd in &part.verification_commands {
            out.push_str(&format!("- `{cmd}`\n"));
        }
    }
    if let Some(fb) = part.review_feedback.as_deref().filter(|s| !s.trim().is_empty()) {
        out.push_str(&format!(
            "\n## ユーザーからの修正指示（最優先で対応すること）\n{}\n",
            fb.trim()
        ));
    }
    if let Some(reason) = retry_reason {
        out.push_str(&format!(
            "\n## 前回の試行で失敗した点（原因を直して単体テストをすべて通すこと）\n{reason}\n"
        ));
    }
    out.push_str(
        "\n## 守るルール\n\
         - 他の並列パーツとファイル衝突を避けるため、担当パーツ以外の不要なファイルは変更しないこと。\n\
         - 台本（Daihon の `daihon/` や `scenarios/`。中身も `state/` も）は変更しないこと。チェックの結果は Kantoku の見張り役だけが手順を踏んで記録する。台本を変えたパーツは統合されない。\n\
         - このパーツ単体で意図どおり動くことを確かめる単体テストを必ず書き、実行して通すこと。\n\
         - 最後に 1 行で `KANTOKU_SUMMARY: <このパーツで実装・確認した要点を簡潔に（目安 80〜120 文字。1文目に結論、続けて主な成果物やテスト結果のみ。細かいファイル名の列挙は不要）>` を出力すること。\n\
         - ユーザーができるようになったことを 1 行で `KANTOKU_ACHIEVED: <この作業でユーザーができるようになったこと（自己申告）>` として出力すること。\n\
         - 作業中に自分で決めた設計・実装判断があれば `KANTOKU_DECISION: <決めたことと理由>`（複数行可）を、元の仕様から変えたこと・制約上の調整があれば `KANTOKU_SPEC_CHANGE: <変えた点と理由>`（複数行可）を必ず出力すること。\n\
         - このパーツ単体の自動検証コマンドがあれば `KANTOKU_VERIFY: <command>`、利用例があれば `KANTOKU_USAGE: <command>` を出力すること。\n\
         - 認証情報・実機デバイスの不足や仕様の重大な矛盾など、どうしてもユーザーの判断なしに進められない場合のみ、勝手に仮決めせず `KANTOKU_QUESTION: <ユーザーへの質問>`（任意で `KANTOKU_OPTIONS: 案A | 案B | 案C`）を出力して終了すること。\n",
    );
    out
}

/// Prompt handed to a worker when merging a part branch hits git conflict markers.
pub fn build_conflict_resolution_prompt(
    part: &PartState,
    conflicted_files: &[String],
    detail: &str,
) -> String {
    format!(
        "# Kantoku パーツ統合時のコンフリクト解消\n\
         パーツ `{}`（{}）をメインブランチへマージした際、次のファイルでマージコンフリクトが発生しました。\n\n\
         ## コンフリクトしたファイル\n{}\n\n\
         ## git merge の出力\n```\n{}\n```\n\n\
         ## 指示\n\
         - 上記ファイルのコンフリクトマーカー（`<<<<<<<` / `=======` / `>>>>>>>`）をすべて解消し、先行パーツとパーツ `{}` の両方の変更が正しく共存する状態にしてください。\n\
         - 解消後、関連するテストやビルドが通ることを確認してください。\n\
         - `git commit` は Kantoku が実行するので不要です（ファイル編集と検証のみ行ってください）。\n\
         - 最後に `KANTOKU_SUMMARY: <解消した内容>` を出力してください。\n",
        part.part_key,
        part.title,
        conflicted_files
            .iter()
            .map(|f| format!("- `{f}`"))
            .collect::<Vec<_>>()
            .join("\n"),
        detail,
        part.part_key,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk(key: &str, deps: &[&str]) -> PartState {
        PartState {
            step_id: format!("step-{key}"),
            part_key: key.into(),
            title: key.into(),
            depends_on: deps.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn compute_waves_supports_unbounded_parts_and_diamond_dag() {
        let mut parts = vec![mk("base", &[])];
        // 12 independent parallel parts in wave 1 (verifying no cap on part count).
        let mut mid_keys = Vec::new();
        for i in 1..=12 {
            let k = format!("module-{i}");
            parts.push(mk(&k, &["base"]));
            mid_keys.push(k);
        }
        let mut integrate = mk("integrate", &[]);
        integrate.depends_on = mid_keys;
        parts.push(integrate);

        compute_waves(&mut parts);
        assert_eq!(parts.len(), 14);
        assert_eq!(parts[0].wave, 0);
        for p in &parts[1..13] {
            assert_eq!(p.wave, 1, "{}", p.part_key);
        }
        assert_eq!(parts[13].wave, 2);
    }

    #[test]
    fn compute_waves_breaks_cycles_and_drops_unknown_deps() {
        let mut parts = vec![
            mk("a", &["b", "nonexistent", "a"]),
            mk("b", &["a"]),
        ];
        compute_waves(&mut parts);
        // Unknown and self deps removed; cycle broken without infinite recursion.
        assert!(!parts[0].depends_on.contains(&"nonexistent".to_string()));
        assert!(!parts[0].depends_on.contains(&"a".to_string()));
        assert!(parts.iter().any(|p| p.wave == 0));
    }
}

//! The overseer's persistent context (original request, approved plan, step
//! summaries, related memories, Daihon focus, corrections), plus the text
//! renderings handed to workers and shown to the user.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::capabilities::{CapabilityItem, TaskProgressReport};
use super::drift::CourseCorrection;
use super::parts::{ExecutionStrategy, PartState};
use crate::llm::{DaihonBrief, MemorySnippet, StepOutcome, VerificationResult};
use crate::memory::{Plan, PlanStep};
use crate::workers::{TaskKind, WorkerKind};

/// Orchestrator-owned data stored in `plans.details_json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlanDetails {
    pub verification_commands: Vec<String>,
    pub usage_commands: Vec<String>,
    /// Command → what it is meant to check (one sentence, shown on hover).
    /// Absent in plans saved before this field existed.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub command_purposes: BTreeMap<String, String>,
    pub deliverable: Option<String>,
    pub memory_references: Vec<String>,
    pub related_memories: Vec<MemorySnippet>,
    pub daihon_focus: Option<DaihonBrief>,
    pub brain: String,
    pub final_report: Option<FinalReport>,
    /// Existing unpassed Daihon scenario this plan continues / fixes (set at
    /// planning time); approval then reuses it instead of registering a new one.
    pub target_scenario_id: Option<String>,
    /// Daihon scenario / togaki this plan was registered as on approval.
    pub daihon_scenario_id: Option<String>,
    /// Execution strategy: classic sequential pipeline or parallel isolated parts.
    #[serde(default)]
    pub execution_strategy: ExecutionStrategy,
    /// Maximum worker agents running concurrently in parallel-parts mode.
    #[serde(default = "default_max_parallel_workers")]
    pub max_parallel_workers: usize,
    /// Pause each part in `review_pending` after unit tests pass for user review.
    #[serde(default)]
    pub require_part_approval: bool,
    /// Decomposed parts with live status, dependencies and per-part test results.
    #[serde(default)]
    pub parts: Vec<PartState>,
    /// User-observable "できること" checklist (Daihon is source of truth; each
    /// item carries a required `daihon_check_id` and transitions to `Passed`
    /// only when Daihon's watcher confirms it).
    #[serde(default)]
    pub capabilities: Vec<CapabilityItem>,
    /// Short per-task progress reports emitted whenever a part finishes and merges.
    #[serde(default)]
    pub progress_reports: Vec<TaskProgressReport>,
    /// Minor assumptions the overseer made while drafting the plan (shown on PlanCard).
    #[serde(default)]
    pub assumptions: Vec<String>,
    /// Actual concurrency active during execution (may be 1 if git worktree isolation failed).
    #[serde(default)]
    pub effective_parallel_workers: Option<usize>,
    /// Human-readable reason when runtime concurrency had to fall back below `max_parallel_workers`.
    #[serde(default)]
    pub parallel_fallback_reason: Option<String>,
}

fn default_max_parallel_workers() -> usize {
    3
}

impl PlanDetails {
    pub fn from_plan(plan: &Plan) -> Self {
        plan.details_json
            .as_deref()
            .and_then(|j| serde_json::from_str(j).ok())
            .unwrap_or_default()
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".into())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepState {
    pub position: i64,
    pub title: String,
    pub kind: Option<String>,
    pub worker: Option<String>,
    pub status: String,
    pub routing_reason: Option<String>,
    pub attempts: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovedPlanView {
    pub goal: String,
    pub summary: String,
    pub approach: String,
    pub steps: Vec<StepState>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepSummaryEntry {
    pub position: i64,
    pub title: String,
    pub worker: Option<String>,
    pub summary: String,
    pub changed_files: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CorrectionBrief {
    pub step_position: i64,
    pub attempt: u32,
    pub summary: String,
}

/// Everything the overseer keeps across steps and workers. Rebuilt from the
/// database (so it survives restarts) and dumped as JSON after every change.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OverseerContext {
    pub project_id: String,
    pub project_name: String,
    pub project_root: Option<String>,
    pub plan_id: String,
    pub plan_status: String,
    pub original_request: String,
    pub approved_plan: ApprovedPlanView,
    pub step_summaries: Vec<StepSummaryEntry>,
    pub related_memories: Vec<MemorySnippet>,
    pub memory_references: Vec<String>,
    pub daihon_focus: Option<DaihonBrief>,
    /// Daihon scenario / togaki this plan was registered as on approval.
    #[serde(default)]
    pub daihon_scenario_id: Option<String>,
    pub course_corrections: Vec<CorrectionBrief>,
}

impl OverseerContext {
    /// Context section shared by worker prompts and brain reviews.
    pub fn render_prompt(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!("## 当初のユーザー要望\n{}\n\n", self.original_request.trim()));
        out.push_str(&format!(
            "## 承認済みプラン\n目標: {}\n要約: {}\n方針: {}\nステップ:\n",
            self.approved_plan.goal, self.approved_plan.summary, self.approved_plan.approach
        ));
        for s in &self.approved_plan.steps {
            out.push_str(&format!(
                "{}. [{}] {}{}\n",
                s.position,
                status_ja(&s.status),
                s.title,
                s.worker.as_deref().map(|w| format!("（{w}）")).unwrap_or_default()
            ));
        }
        out.push_str("\n## これまでの成果要約\n");
        if self.step_summaries.is_empty() {
            out.push_str("（まだ完了したステップはありません）\n");
        }
        for s in &self.step_summaries {
            out.push_str(&format!(
                "- Step {}「{}」（{}）: {}{}\n",
                s.position,
                s.title,
                s.worker.as_deref().unwrap_or("-"),
                s.summary,
                if s.changed_files.is_empty() {
                    String::new()
                } else {
                    format!(" [変更: {}]", s.changed_files.join(", "))
                }
            ));
        }
        out.push_str("\n## 関連する記憶（出典付き。他プロジェクトのものは参考情報）\n");
        if self.related_memories.is_empty() && self.memory_references.is_empty() {
            out.push_str("（なし）\n");
        }
        for m in &self.related_memories {
            out.push_str(&m.prompt_line());
            out.push('\n');
        }
        for r in &self.memory_references {
            out.push_str(&format!("- プランへの反映: {r}\n"));
        }
        out.push_str("\n## Daihon の現在地\n");
        match &self.daihon_focus {
            Some(d) => {
                out.push_str(&d.headline());
                out.push('\n');
            }
            None => out.push_str("（Daihon 情報なし）\n"),
        }
        if let Some(id) = &self.daihon_scenario_id {
            out.push_str(&format!("このプランの Daihon 台本: `{id}`\n"));
        }
        if !self.course_corrections.is_empty() {
            out.push_str("\n## これまでの軌道修正\n");
            for c in &self.course_corrections {
                out.push_str(&format!("- Step {} 試行 {}: {}\n", c.step_position, c.attempt, c.summary));
            }
        }
        out
    }
}

pub fn status_ja(status: &str) -> &str {
    match status {
        "pending" => "未着手",
        "running" => "実行中",
        "completed" => "完了",
        "failed" => "失敗",
        "retrying" => "軌道修正中",
        other => other,
    }
}

/// Full instruction text for one worker invocation.
pub fn build_worker_prompt(
    ctx: &OverseerContext,
    step: &PlanStep,
    total: usize,
    worker: WorkerKind,
    correction: Option<&CourseCorrection>,
) -> String {
    let kind = step.kind.as_deref().and_then(TaskKind::parse);
    let mut out = format!(
        "# Kantoku 俯瞰エージェントからの作業指示\n\
         あなたは作業エージェント（{worker}）です。以下の文脈を踏まえ、「今回のステップ」だけを実行してください。\n\n"
    );
    out.push_str(&ctx.render_prompt());
    out.push_str(&format!(
        "\n## 今回のステップ: Step {}/{}「{}」\n種別: {}\n指示: {}\n変更してよい範囲: {}\n",
        step.position,
        total,
        step.title,
        kind.map(|k| k.label_ja()).unwrap_or("-"),
        step.instructions.as_deref().unwrap_or(&step.title),
        if step.expected_paths.is_empty() {
            "このステップの目的に必要なファイルのみ".to_string()
        } else {
            step.expected_paths.join(", ")
        }
    ));
    if let Some(c) = correction {
        out.push_str(&format!("\n## 軌道修正（必ず従うこと）\n{}\n", c.instruction));
    }
    out.push_str(
        "\n## 報告ルール\n\
         - このステップの範囲外の作業（脇道・周辺の最適化）はしないこと。\n\
         - 最後に `KANTOKU_SUMMARY: <何をしたかの1行要約>` を出力すること。\n\
         - 自動実行できるテスト・非対話検証コマンドがあれば `KANTOKU_VERIFY: <command>`、ユーザーが使う実行例があれば `KANTOKU_USAGE: <command>` を出力すること（録音や常駐など対話的・長時間コマンドは `KANTOKU_VERIFY:` に入れないこと）。\n",
    );
    out
}

/// Chat message presenting a plan that waits for approval.
pub fn render_plan_message(plan: &Plan, details: &PlanDetails) -> String {
    let mut out = format!(
        "📝 プランを作成しました（まだ実装は始めていません）\n\n### 目標\n{}\n\n### 実装方針\n{}\n\n### ステップ\n",
        plan.goal,
        plan.approach.as_deref().unwrap_or("-")
    );
    for s in &plan.steps {
        out.push_str(&format!(
            "{}. {} — 推奨: **{}**",
            s.position,
            s.title,
            s.assigned_agent.as_deref().unwrap_or("-")
        ));
        if let Some(r) = &s.routing_reason {
            out.push_str(&format!("（{r}）"));
        }
        out.push('\n');
    }
    if !details.memory_references.is_empty() {
        out.push_str("\n### 参照した過去の判断・用語\n");
        for r in &details.memory_references {
            out.push_str(&format!("- {r}\n"));
        }
    }
    if let Some(d) = details.daihon_focus.as_ref().filter(|d| d.scenario_id.is_some()) {
        out.push_str(&format!("\n### Daihon の本筋\n{}\n", d.headline()));
    }
    if !details.verification_commands.is_empty() || !details.usage_commands.is_empty() {
        out.push_str("\n### 完成後に自動実行する検証コマンド（承認の対象）\n");
        for (i, c) in details.verification_commands.iter().chain(&details.usage_commands).enumerate() {
            match details.command_purposes.get(c).filter(|p| !p.trim().is_empty()) {
                Some(p) => out.push_str(&format!("{}. `{c}` — {p}\n", i + 1)),
                None => out.push_str(&format!("{}. `{c}`\n", i + 1)),
            }
        }
    }
    out.push_str("\n※ 作業エージェントが報告した検証コマンドは、シェルを介さず、作業ディレクトリ内のスクリプトか許可済みのビルド／テストツールの場合だけ自動実行します。\n");
    out.push_str("\nこのプランで良ければ「承認」してください。承認するまで作業エージェントは起動しません。修正したい点があればそのまま伝えてください。");
    out
}

/// Completion report built only from verified facts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinalReport {
    pub plan_id: String,
    /// `verified` (all commands passed), `needs_attention` or `unverified`.
    pub status: String,
    pub goal: String,
    pub overview: String,
    pub deliverable: Option<String>,
    pub workdir: Option<String>,
    /// Commands that were actually run and exited 0.
    pub verified_commands: Vec<VerificationResult>,
    pub failed_commands: Vec<VerificationResult>,
    /// Declared commands that failed the safety check and were not run.
    #[serde(default)]
    pub skipped_commands: Vec<String>,
    /// Usage commands that were run successfully (subset of verified).
    pub usage_commands: Vec<String>,
    pub usage_steps: Vec<String>,
    pub steps: Vec<StepOutcome>,
    pub course_corrections: Vec<String>,
    pub daihon_watch: Option<String>,
    pub markdown: String,
}

impl FinalReport {
    pub fn render_markdown(&mut self) {
        let mut out = match self.status.as_str() {
            "verified" => format!("## ✅ 完了報告: {}\n\n", self.goal),
            "unverified" => format!("## ☑️ 完了報告（自動検証コマンドなし）: {}\n\n", self.goal),
            _ => format!("## ⚠️ 完了報告（要確認あり）: {}\n\n", self.goal),
        };
        out.push_str(&format!("### 成果物の概要\n{}\n", self.overview));
        if let Some(d) = &self.deliverable {
            out.push_str(&format!("\n成果物: {d}\n"));
        }
        out.push_str("\n### 実行確認済みのビルド／起動コマンド\n");
        if self.verified_commands.is_empty() {
            out.push_str("- （自動で実行確認できたコマンドはありません）\n");
        }
        for v in &self.verified_commands {
            out.push_str(&format!("- `{}` — {}（exit 0 を確認）\n", v.command, v.purpose));
        }
        if !self.failed_commands.is_empty() {
            out.push_str("\n### 要確認（失敗したコマンド）\n");
            for v in &self.failed_commands {
                out.push_str(&format!(
                    "- `{}` — exit {}: {}\n",
                    v.command,
                    v.exit_code.map(|c| c.to_string()).unwrap_or_else(|| "なし".into()),
                    v.stderr_tail.lines().last().unwrap_or("")
                ));
            }
        }
        if !self.skipped_commands.is_empty() {
            out.push_str("\n### 未実行のコマンド（安全確認のため自動実行していません）\n");
            for c in &self.skipped_commands {
                out.push_str(&format!("- {c}\n"));
            }
        }
        out.push_str("\n### 使い方\n");
        if let Some(w) = &self.workdir {
            out.push_str(&format!("作業ディレクトリ: `{w}`\n"));
        }
        for (i, s) in self.usage_steps.iter().enumerate() {
            out.push_str(&format!("{}. {s}\n", i + 1));
        }
        out.push_str("\n### 実行したステップ\n");
        for s in &self.steps {
            out.push_str(&format!(
                "- Step {}「{}」— {}（試行 {} 回）: {}\n",
                s.position,
                s.title,
                s.worker.as_deref().unwrap_or("-"),
                s.attempts,
                s.summary
            ));
        }
        if !self.course_corrections.is_empty() {
            out.push_str("\n### 軌道修正の記録\n");
            for c in &self.course_corrections {
                out.push_str(&format!("- {c}\n"));
            }
        }
        if let Some(w) = &self.daihon_watch {
            out.push_str(&format!("\n### Daihon 見張り\n{w}\n"));
        }
        self.markdown = out;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan_with(details_json: Option<&str>) -> Plan {
        serde_json::from_value(serde_json::json!({
            "id": "p1", "project_id": "x", "session_id": null, "goal": "g", "status": "planning",
            "created_at": "", "updated_at": "", "approach": "a", "details_json": details_json, "steps": []
        }))
        .unwrap()
    }

    #[test]
    fn plan_details_without_command_purposes_still_parse() {
        let old = r#"{"verification_commands":["npm test"],"usage_commands":["npm start"],"brain":"cli:claude"}"#;
        let d = PlanDetails::from_plan(&plan_with(Some(old)));
        assert_eq!(d.verification_commands, ["npm test"]);
        assert!(d.command_purposes.is_empty());
        // Empty purposes are not written, so old readers see the same JSON shape.
        assert!(!d.to_json().contains("command_purposes"));
    }

    #[test]
    fn command_purposes_round_trip_and_appear_in_the_plan_message() {
        let mut d = PlanDetails {
            verification_commands: vec!["cargo test".into(), "cargo build".into()],
            ..Default::default()
        };
        d.command_purposes.insert("cargo test".into(), "全テストが通ることを確かめる".into());
        let back: PlanDetails = serde_json::from_str(&d.to_json()).unwrap();
        assert_eq!(back, d);
        let msg = render_plan_message(&plan_with(None), &d);
        assert!(msg.contains("1. `cargo test` — 全テストが通ることを確かめる"));
        assert!(msg.contains("2. `cargo build`\n"));
    }
}

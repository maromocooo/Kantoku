//! Offline, reproducible brain. Produces the same data types as the LLM
//! brains so tests walk the production flow, and doubles as the fallback when
//! no CLI / API is available.

use std::sync::Mutex;

use super::types::*;
use super::{BrainResult, OverseerBrain};
use crate::workers::{TaskKind, WorkerKind};

#[derive(Debug, Clone, Default)]
pub struct DeterministicBrain;

impl DeterministicBrain {
    pub fn new() -> Self {
        Self
    }
}

const REQUEST_SUFFIXES: &[&str] = &[
    "が欲しいです", "が欲しい", "がほしいです", "がほしい", "を作ってください", "を作って", "を作りたい",
    "を実装してください", "を実装して", "をお願いします", "をお願い", "ください",
];

/// Short goal line from a free-form request.
pub fn goal_from_request(request: &str) -> String {
    let first = request
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("要望");
    let mut goal = first.trim_end_matches(['。', '.', '!', '！']).to_string();
    for suf in REQUEST_SUFFIXES {
        if let Some(stripped) = goal.strip_suffix(suf) {
            goal = stripped.trim().to_string();
            break;
        }
    }
    let goal = goal.trim_start_matches(['「', '『']).trim_end_matches(['」', '』']).to_string();
    if goal.chars().count() > 60 {
        format!("{}…", goal.chars().take(59).collect::<String>())
    } else if goal.is_empty() {
        "要望".into()
    } else {
        goal
    }
}

fn memory_reference(m: &MemorySnippet) -> String {
    if m.is_current_project {
        format!(
            "過去の{}を踏襲: 「{}」— {}（出典: {}）",
            m.kind.label_ja(),
            m.title,
            m.body,
            m.provenance()
        )
    } else {
        format!(
            "他プロジェクト「{}」の{}を参考（このプロジェクトの決定ではない）: 「{}」— {}（出典: {}）",
            m.project_name,
            m.kind.label_ja(),
            m.title,
            m.body,
            m.provenance()
        )
    }
}

fn step(title: String, kind: TaskKind, instructions: String, expected: &[&str]) -> StepDraft {
    StepDraft {
        title,
        kind: Some(kind),
        instructions,
        expected_paths: expected.iter().map(|s| s.to_string()).collect(),
        recommended_worker: None,
        part_key: None,
        depends_on: vec![],
        capability_ids: vec![],
        acceptance_criteria: vec![],
        verification_commands: vec![],
    }
}

/// Grounded answer listing every hit with meaning, background and source.
/// Returns the markdown and the ids of all cited records.
pub fn render_grounded_answer(question: &str, groups: &[QaProjectGroup]) -> (String, Vec<String>) {
    let mut out = String::new();
    let mut ids = Vec::new();
    out.push_str(&format!("「{}」について、記録から見つかった内容です。\n", question.trim()));
    if groups.len() > 1 {
        let names: Vec<String> = groups.iter().map(|g| format!("「{}」", g.project_name)).collect();
        out.push_str(&format!(
            "複数のプロジェクト（{}）に同名・類似の記録があります。プロジェクトごとに意味が異なる場合があるため、出典別に示します。\n",
            names.join("・")
        ));
    }
    for g in groups {
        out.push_str(&format!("\n### プロジェクト「{}」\n", g.project_name));
        for h in g.hits.iter().take(3) {
            ids.push(h.record_id.clone());
            out.push_str(&format!("- **{}**（{}）\n", h.title, h.kind.label_ja()));
            out.push_str(&format!("  - 意味・内容: {}\n", h.body));
            match &h.context {
                Some(c) => out.push_str(&format!("  - 背景・文脈: {c}\n")),
                None => out.push_str("  - 背景・文脈: 記録には背景の記載がありません\n"),
            }
            if let Some(t) = &h.tradeoffs {
                out.push_str(&format!("  - トレードオフ: {t}\n"));
            }
            out.push_str(&format!(
                "  - 出典: プロジェクト「{}」/ 参照 `{}`{} / 記録日 {}\n",
                h.project_name,
                h.source_ref,
                h.session_id
                    .as_deref()
                    .map(|s| format!(" / セッション {s}"))
                    .unwrap_or_default(),
                h.recorded_at.get(..10).unwrap_or(&h.recorded_at)
            ));
        }
    }
    (out, ids)
}

/// Honest "no record" answer — never guesses.
pub fn render_not_found_answer(question: &str, unknown_project: Option<&str>) -> String {
    let mut out = format!("「{}」に該当する記録は見つかりませんでした。", question.trim());
    if let Some(p) = unknown_project {
        out.push_str(&format!("プロジェクト「{p}」は記録にありません。"));
    }
    out.push_str(
        "\n記録にない内容を推測でお答えすることは控えます。\
         プロジェクト名や用語の表記が違う可能性があれば、別の言い方で聞き直してください。\
         新しく記録しておきたい場合は「用語: 〇〇 = 意味」や「決定: 〇〇」の形で教えていただければ保存します。",
    );
    out
}

impl OverseerBrain for DeterministicBrain {
    fn name(&self) -> String {
        "deterministic".into()
    }

    fn plan(&self, req: &PlanRequest) -> BrainResult<PlanDraft> {
        let goal = goal_from_request(&req.request);
        let memory_references: Vec<String> = req.memories.iter().take(6).map(memory_reference).collect();
        let focus = req
            .daihon
            .as_ref()
            .filter(|d| d.scenario_id.is_some())
            .map(|d| d.headline());

        let mut approach = format!(
            "即実装には入らず、「{goal}」を小さく動く形で完成させることを本筋にします。\
             設計 → 実装 → テスト → 使い方ドキュメントの順に進め、各ステップの完了を俯瞰エージェントが確認してから次へ進みます。"
        );
        if let Some(f) = &focus {
            approach.push_str(&format!("\nDaihon の最優先シナリオ {f} の開通を常に優先します。"));
        }
        if !memory_references.is_empty() {
            approach.push_str("\n参照した記憶:");
            for r in &memory_references {
                approach.push_str(&format!("\n- {r}"));
            }
        }
        let focus_line = focus
            .as_ref()
            .map(|f| format!("Daihon の最優先シナリオ {f} を通すことを本筋とし、脇道の最適化はしない。"))
            .unwrap_or_default();
        let memory_line = if memory_references.is_empty() {
            String::new()
        } else {
            format!("過去の判断との一貫性を保つこと: {}", memory_references.join(" / "))
        };

        let capabilities = if !req.existing_capabilities.is_empty() {
            req.existing_capabilities.clone()
        } else {
            vec![
                CapabilityDraft {
                    daihon_check_id: "s1-c1".into(),
                    title: format!("「{goal}」の主要機能を実際に動かして期待どおりに使える"),
                    mode: "auto".into(),
                    manual_steps: vec![],
                    manual_commands: vec![],
                },
                CapabilityDraft {
                    daihon_check_id: "s1-c2".into(),
                    title: format!("「{goal}」のセットアップと使い方が README からすぐ試せる"),
                    mode: "auto".into(),
                    manual_steps: vec![],
                    manual_commands: vec![],
                },
            ]
        };
        let all_cap_ids: Vec<String> = capabilities.iter().map(|c| c.daihon_check_id.clone()).collect();
        let primary_cap_ids: Vec<String> = capabilities
            .iter()
            .take(1)
            .map(|c| c.daihon_check_id.clone())
            .collect();
        let docs_cap_ids: Vec<String> = capabilities
            .last()
            .map(|c| vec![c.daihon_check_id.clone()])
            .unwrap_or_else(|| primary_cap_ids.clone());

        let steps = if req.parallel_parts_mode {
            vec![
                StepDraft {
                    title: format!("「{goal}」の共通設計とインターフェース定義"),
                    kind: Some(TaskKind::Design),
                    instructions: format!(
                        "「{goal}」を満たす最小構成と、各パーツ間のインターフェース・ファイル配置を定義する。"
                    ),
                    expected_paths: vec![],
                    recommended_worker: Some(WorkerKind::Claude),
                    part_key: Some("foundation".into()),
                    depends_on: vec![],
                    capability_ids: primary_cap_ids.clone(),
                    acceptance_criteria: vec![
                        "各パーツが並列開発できるファイル構成とインターフェースが決まっている".into(),
                    ],
                    verification_commands: vec![],
                },
                StepDraft {
                    title: format!("「{goal}」のコア実装パーツ"),
                    kind: Some(TaskKind::Implement),
                    instructions: format!(
                        "共通設計に沿って「{goal}」の中核機能を実装し、単体テストで動作を確認する。"
                    ),
                    expected_paths: vec![],
                    recommended_worker: None,
                    part_key: Some("core-impl".into()),
                    depends_on: vec!["foundation".into()],
                    capability_ids: all_cap_ids.clone(),
                    acceptance_criteria: vec!["コア機能が仕様どおり動作し単体テストが通る".into()],
                    verification_commands: vec![],
                },
                StepDraft {
                    title: "使い方ドキュメントパーツ（README）".into(),
                    kind: Some(TaskKind::Docs),
                    instructions: format!(
                        "README とドキュメントに「{goal}」の概要・セットアップ・使い方の例をまとめる。"
                    ),
                    expected_paths: vec!["README.md".into(), "docs/**".into()],
                    recommended_worker: Some(WorkerKind::Agy),
                    part_key: Some("docs-guide".into()),
                    depends_on: vec!["foundation".into()],
                    capability_ids: docs_cap_ids,
                    acceptance_criteria: vec!["README に概要と起動・利用手順が記載されている".into()],
                    verification_commands: vec![],
                },
                StepDraft {
                    title: "結合テストパーツの追加と検証".into(),
                    kind: Some(TaskKind::Test),
                    instructions: format!(
                        "「{goal}」の全パーツ結合後の自動テストを追加・実行し、シナリオどおり動くことを確認する。"
                    ),
                    expected_paths: vec!["tests/**".into()],
                    recommended_worker: Some(WorkerKind::Codex),
                    part_key: Some("integration-tests".into()),
                    depends_on: vec!["core-impl".into(), "docs-guide".into()],
                    capability_ids: all_cap_ids,
                    acceptance_criteria: vec!["全自動テストがエラーなく通過する".into()],
                    verification_commands: vec![],
                },
            ]
        } else {
            vec![
                step(
                    format!("「{goal}」の要件整理と設計"),
                    TaskKind::Design,
                    format!(
                        "要望「{}」を満たす最小構成を決め、主要なファイル構成・インターフェース・起動方法を設計する。{focus_line}{memory_line}",
                        req.request.trim()
                    ),
                    &[],
                ),
                step(
                    format!("「{goal}」の実装"),
                    TaskKind::Implement,
                    "設計に沿って実装する。完成物の起動・利用コマンドを `KANTOKU_USAGE: <command>` 行で出力する。".into(),
                    &[],
                ),
                step(
                    "テストの追加と動作検証".into(),
                    TaskKind::Test,
                    "自動テストを追加して実行し、全て通ることを確認する。検証コマンドを `KANTOKU_VERIFY: <command>` 行で出力する。".into(),
                    &[],
                ),
                step(
                    "README に使い方を記載".into(),
                    TaskKind::Docs,
                    "README に概要・起動手順・使い方の例を記載する。".into(),
                    &["README.md", "docs/**", "**/*.md"],
                ),
            ]
        };
        Ok(PlanDraft {
            summary: format!("「{goal}」を {} ステップで実装します。", steps.len()),
            goal,
            approach,
            steps,
            verification_commands: Vec::new(),
            usage_commands: Vec::new(),
            command_purposes: Default::default(),
            deliverable: None,
            memory_references,
            assumptions: vec![],
            capabilities,
        })
    }

    fn review_and_decide_next(&self, req: &ReviewRequest) -> BrainResult<ReviewDecision> {
        let r = &req.result;
        let summary = r.marker_summary.clone().unwrap_or_else(|| {
            let files = if r.changed_files.is_empty() {
                "変更なし".to_string()
            } else {
                let mut f: Vec<_> = r.changed_files.iter().take(6).cloned().collect();
                if r.changed_files.len() > 6 {
                    f.push(format!("他 {} 件", r.changed_files.len() - 6));
                }
                format!("変更: {}", f.join(", "))
            };
            format!(
                "{} が Step {}「{}」を実行（exit {}）。{files}",
                r.worker,
                req.step.position,
                req.step.title,
                r.exit_code.map(|c| c.to_string()).unwrap_or_else(|| "なし".into())
            )
        });
        if req.deviations.is_empty() {
            return Ok(ReviewDecision {
                verdict: ReviewVerdict::Continue,
                step_summary: summary,
                correction_instruction: None,
            });
        }
        if req.attempt < req.max_attempts {
            return Ok(ReviewDecision {
                verdict: ReviewVerdict::Retry,
                step_summary: summary,
                correction_instruction: Some(compose_correction(req)),
            });
        }
        let failed = req.deviations.iter().any(|d| d.kind == DeviationKind::WorkerFailed);
        Ok(ReviewDecision {
            verdict: if failed { ReviewVerdict::Abort } else { ReviewVerdict::Continue },
            step_summary: format!("{summary}（軌道修正の上限に達したため現状で判断）"),
            correction_instruction: None,
        })
    }

    fn answer_cross_project_qa(&self, req: &QaRequest) -> BrainResult<QaDraft> {
        let (answer, cited_record_ids) = render_grounded_answer(&req.question, &req.groups);
        Ok(QaDraft {
            answer,
            cited_record_ids,
        })
    }

    fn compose_final_report(&self, req: &ReportRequest) -> BrainResult<ReportDraft> {
        let mut overview = format!(
            "ご要望「{}」に対して、{} ステップを作業エージェントへ自動で振り分けて実行し、成果物を完成させました。",
            req.request.trim(),
            req.steps.len()
        );
        if let Some(d) = &req.deliverable {
            overview.push_str(&format!("成果物: {d}。"));
        }
        if !req.course_corrections.is_empty() {
            overview.push_str(&format!(
                "途中で {} 回の軌道修正を行い、本筋に戻して完了しています。",
                req.course_corrections.len()
            ));
        }
        let mut usage_steps = Vec::new();
        if let Some(root) = &req.project_root {
            usage_steps.push(format!("作業ディレクトリへ移動します: `cd {root}`"));
        }
        for c in &req.usage_commands {
            usage_steps.push(format!("`{c}` を実行します（動作確認済み）"));
        }
        if req.usage_commands.is_empty() {
            for v in req.verifications.iter().filter(|v| v.success) {
                usage_steps.push(format!("`{}` で動作を確認できます（{}）", v.command, v.purpose));
            }
        }
        Ok(ReportDraft {
            overview,
            usage_steps,
        })
    }

    fn chat(&self, req: &ChatRequest) -> BrainResult<String> {
        let mut out = format!("プロジェクト「{}」の俯瞰エージェントです。", req.project_name);
        let attached = crate::attachments::extract_existing_attachments(&req.message);
        if !attached.is_empty() {
            let names: Vec<&str> = attached.iter().map(|a| a.name.as_str()).collect();
            out.push_str(&format!("\n添付ファイルを受け取りました: {}", names.join("、")));
        }
        if let Some(p) = &req.active_plan {
            out.push_str(&format!("\n現在のプラン: {p}"));
        }
        if req.active_agents.is_empty() {
            out.push_str("\n現在稼働中の作業エージェント: 0 台");
        } else {
            out.push_str(&format!("\n現在稼働中のエージェント（{} 台）:", req.active_agents.len()));
            for a in &req.active_agents {
                out.push_str(&format!("\n{a}"));
            }
        }
        if let Some(d) = req.daihon.as_ref().filter(|d| d.scenario_id.is_some()) {
            out.push_str(&format!("\nDaihon の現在地: {}", d.headline()));
        }
        if !req.memories.is_empty() {
            out.push_str("\n関連しそうな記憶:");
            for m in req.memories.iter().take(3) {
                out.push_str(&format!("\n- {}: {}（出典: {}）", m.title, m.body, m.provenance()));
            }
        }
        out.push_str(
            "\n作りたい物があれば「〜が欲しい」と伝えてください。すぐには実装せず、まず方針とステップを含むプランを提案します。\
             過去の用語や決定については「〇〇プロジェクトの△△ってどういう意味だっけ？」のように質問できます。",
        );
        Ok(out)
    }
}

/// Clear instruction that pulls the worker back to the plan.
pub fn compose_correction(req: &ReviewRequest) -> String {
    let s = &req.step;
    let mut out = format!(
        "【軌道修正】Step {}/{}「{}」の本筋に戻ってください（再実行 {}/{}）。\n検知した逸脱:\n",
        s.position,
        s.total,
        s.title,
        req.attempt + 1,
        req.max_attempts + 1
    );
    for d in &req.deviations {
        out.push_str(&format!("- {}: {}\n", d.kind.label_ja(), d.detail));
    }
    out.push_str("指示:\n");
    for d in &req.deviations {
        let line = match d.kind {
            DeviationKind::OffTrackChanges => format!(
                "計画外の変更（{}）を元に戻し、新規に作ったものは削除すること。変更してよい範囲は {} だけ。",
                d.files.join(", "),
                if s.expected_paths.is_empty() {
                    "このステップの目的に必要なファイル".to_string()
                } else {
                    s.expected_paths.join(", ")
                }
            ),
            DeviationKind::WorkerFailed => format!(
                "前回の失敗（{}）の原因を特定して修正し、正常終了（exit 0）させること。",
                d.detail
            ),
            DeviationKind::DaihonDrift => format!(
                "Daihon の最優先シナリオ{}の停止ステップを通すことだけに集中し、周辺部品の最適化や補助機能には手を出さないこと。",
                req.daihon
                    .as_ref()
                    .map(|b| format!(" {} ", b.headline()))
                    .unwrap_or_else(|| " ".into())
            ),
            DeviationKind::NoProgress => format!(
                "このステップの成果物（{}）を実際に作成・変更すること。",
                if s.expected_paths.is_empty() {
                    s.title.clone()
                } else {
                    s.expected_paths.join(", ")
                }
            ),
            DeviationKind::OverseerJudgement => format!("{} を踏まえてやり直すこと。", d.detail),
        };
        out.push_str(&format!("- {line}\n"));
    }
    out.push_str(&format!(
        "- このステップの本来の指示: {}\n- 完了したら `KANTOKU_SUMMARY: <何を直したか>` を 1 行で出力すること。",
        s.instructions
    ));
    out
}

/// Deterministic brain with scripted overrides and request recording, for
/// tests that need a specific plan while keeping the rest of the flow real.
#[derive(Default)]
pub struct MockOverseerBrain {
    inner: DeterministicBrain,
    plan_override: Mutex<Option<PlanDraft>>,
    clarify_override: Mutex<Option<ClarifyDraft>>,
    chat_reply_override: Mutex<Option<String>>,
    pub plan_requests: Mutex<Vec<PlanRequest>>,
    pub review_requests: Mutex<Vec<ReviewRequest>>,
    pub qa_requests: Mutex<Vec<QaRequest>>,
    pub report_requests: Mutex<Vec<ReportRequest>>,
    pub chat_requests: Mutex<Vec<ChatRequest>>,
}

impl MockOverseerBrain {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_plan(plan: PlanDraft) -> Self {
        let b = Self::default();
        *b.plan_override.lock().unwrap() = Some(plan);
        b
    }

    pub fn with_clarification(self, draft: ClarifyDraft) -> Self {
        *self.clarify_override.lock().unwrap() = Some(draft);
        self
    }

    pub fn with_chat_reply(self, reply: impl Into<String>) -> Self {
        *self.chat_reply_override.lock().unwrap() = Some(reply.into());
        self
    }
}

impl OverseerBrain for MockOverseerBrain {
    fn name(&self) -> String {
        "mock".into()
    }
    fn clarify(&self, _req: &PlanRequest) -> BrainResult<ClarifyDraft> {
        Ok(self
            .clarify_override
            .lock()
            .unwrap()
            .take()
            .unwrap_or_default())
    }
    fn plan(&self, req: &PlanRequest) -> BrainResult<PlanDraft> {
        self.plan_requests.lock().unwrap().push(req.clone());
        let base = self.inner.plan(req)?;
        Ok(match self.plan_override.lock().unwrap().clone() {
            Some(mut p) => {
                // Keep the memory grounding the real planner would add.
                if p.memory_references.is_empty() {
                    p.memory_references = base.memory_references;
                }
                p
            }
            None => base,
        })
    }
    fn review_and_decide_next(&self, req: &ReviewRequest) -> BrainResult<ReviewDecision> {
        self.review_requests.lock().unwrap().push(req.clone());
        self.inner.review_and_decide_next(req)
    }
    fn answer_cross_project_qa(&self, req: &QaRequest) -> BrainResult<QaDraft> {
        self.qa_requests.lock().unwrap().push(req.clone());
        self.inner.answer_cross_project_qa(req)
    }
    fn compose_final_report(&self, req: &ReportRequest) -> BrainResult<ReportDraft> {
        self.report_requests.lock().unwrap().push(req.clone());
        self.inner.compose_final_report(req)
    }
    fn chat(&self, req: &ChatRequest) -> BrainResult<String> {
        self.chat_requests.lock().unwrap().push(req.clone());
        if let Some(reply) = self.chat_reply_override.lock().unwrap().clone() {
            return Ok(reply);
        }
        self.inner.chat(req)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workers::WorkerKind;

    #[test]
    fn goal_strips_request_phrasing() {
        assert_eq!(goal_from_request("挨拶 CLI が欲しい。\n詳細..."), "挨拶 CLI");
        assert_eq!(goal_from_request("「TODO アプリ」を作って"), "TODO アプリ");
    }

    #[test]
    fn review_retries_on_deviation_then_aborts_on_failure() {
        let mut req = ReviewRequest {
            context_prompt: String::new(),
            step: StepBrief {
                position: 1,
                total: 2,
                title: "実装".into(),
                kind: Some(TaskKind::Implement),
                instructions: "greet.sh を作る".into(),
                expected_paths: vec!["greet.sh".into()],
            },
            result: WorkerResultBrief {
                worker: WorkerKind::Claude,
                exit_code: Some(1),
                success: false,
                timed_out: false,
                changed_files: vec![],
                stdout_tail: String::new(),
                stderr_tail: "boom".into(),
                marker_summary: None,
            },
            deviations: vec![Deviation {
                kind: DeviationKind::WorkerFailed,
                detail: "exit 1: boom".into(),
                files: vec![],
                scenario_id: None,
            }],
            attempt: 0,
            max_attempts: 2,
            daihon: None,
        };
        let d = DeterministicBrain.review_and_decide_next(&req).unwrap();
        assert_eq!(d.verdict, ReviewVerdict::Retry);
        let c = d.correction_instruction.unwrap();
        assert!(c.contains("軌道修正") && c.contains("exit 0") && c.contains("greet.sh を作る"));
        req.attempt = 2;
        let d = DeterministicBrain.review_and_decide_next(&req).unwrap();
        assert_eq!(d.verdict, ReviewVerdict::Abort);
    }
}

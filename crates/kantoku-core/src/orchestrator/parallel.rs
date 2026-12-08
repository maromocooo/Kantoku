//! Parallel isolated-worktree execution engine for decomposed scenario parts.
//!
//! Coordinates up to `max_parallel_workers` concurrent worker threads across an
//! unbounded DAG of [`PartState`]s:
//! 1. Schedules every `Pending` part whose `depends_on` parts are `Merged` (and
//!    any `Revising` part carrying user feedback).
//! 2. Runs each part inside its own `git worktree`, executes per-part
//!    verification commands, and retries automatically on failure.
//! 3. When `require_part_approval` is enabled, pauses verified parts in
//!    `ReviewPending` while independent parts keep making progress in parallel.
//! 4. Merges approved parts sequentially back into the main repository
//!    (invoking a conflict-resolution agent if needed) and cleans up worktrees.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use chrono::Utc;
use serde_json::json;

use super::capabilities::{self, TaskProgressReport};
use super::parts::{
    build_conflict_resolution_prompt, build_part_worker_prompt, PartState, PartStatus,
};
use super::{verify, Orchestrator, OrchestratorError, OrchestratorEvent, PlanDetails, PlanStatus, Result};
use crate::active_agents::{ActiveAgentSpec, AgentRole};
use crate::daihon::{DaihonClient, SnapshotMode};
use crate::llm::VerificationResult;
use crate::memory::{ChangedFile, NewDecision, NewWorkerRun, Plan, PlanStep, StepUpdate, WorkerRunCompletion};
use crate::process::tail_lines;
use crate::runtime_log::{secs, LogLevel};
use crate::workers::worktree::{self, MergeOutcome, PartWorktree};
use crate::workers::{run_worker_with_logger, PreviousAttempt, RoutingInput, TaskKind, WorkerKind, WorkerTask};
use uuid::Uuid;

struct PartWorkerDone {
    part_key: String,
    outcome: PartWorkerOutcome,
}

enum PartWorkerOutcome {
    Verified(Box<PartVerified>),
    NeedsInput(Box<PartNeedsInput>),
    Failed(Box<PartFailed>),
}

struct PartNeedsInput {
    question: String,
    options: Vec<String>,
    changed_files: Vec<ChangedFile>,
    worktree: PartWorktree,
    attempts: u32,
}

struct PartVerified {
    summary: String,
    achieved: Option<String>,
    decisions: Vec<String>,
    spec_changes: Vec<String>,
    changed_files: Vec<ChangedFile>,
    verification_results: Vec<VerificationResult>,
    worktree: PartWorktree,
    attempts: u32,
}

struct PartFailed {
    error: String,
    verification_results: Vec<VerificationResult>,
    worktree: Option<PartWorktree>,
    attempts: u32,
}

impl Orchestrator {
    /// Update a single part inside `PlanDetails`, persist it to SQLite and emit
    /// both `PartUpdated` and `PlanUpdated` so the UI updates in real time.
    pub(super) fn mutate_part<F>(&self, plan_id: &str, part_key: &str, f: F) -> Result<(Plan, PartState)>
    where
        F: FnOnce(&mut PartState),
    {
        let (plan, updated_part) = self.db(|s| {
            let p = s.get_plan(plan_id)?;
            let mut d = PlanDetails::from_plan(&p);
            let part = d
                .parts
                .iter_mut()
                .find(|pt| pt.part_key == part_key)
                .ok_or_else(|| crate::memory::MemoryError::NotFound {
                    kind: "plan part",
                    id: part_key.to_string(),
                })?;
            f(part);
            let snapshot = part.clone();
            if !d.capabilities.is_empty() {
                let target_sid = d
                    .daihon_scenario_id
                    .clone()
                    .or_else(|| d.target_scenario_id.clone());
                let now = Utc::now().to_rfc3339();
                capabilities::recompute_capability_statuses(
                    &mut d.capabilities,
                    &d.parts,
                    None,
                    target_sid.as_deref(),
                    &now,
                    None,
                );
            }
            s.set_plan_details(plan_id, &d.to_json())?;
            let fresh = s.get_plan(plan_id)?;
            Ok((fresh, snapshot))
        })?;
        self.emit(OrchestratorEvent::PartUpdated {
            plan_id: plan_id.to_string(),
            part: updated_part.clone(),
        });
        self.emit(OrchestratorEvent::PlanUpdated { plan: plan.clone() });
        Ok((plan, updated_part))
    }

    /// Execute all decomposed parts of `plan` in parallel isolated worktrees,
    /// honouring `depends_on`, `max_parallel_workers`, per-part unit tests and
    /// optional human checkpoints (`require_part_approval`).
    pub(super) fn execute_parallel_parts(
        &self,
        plan: &Plan,
        root: &Path,
        session_id: &str,
        resuming: bool,
    ) -> Result<std::result::Result<(), String>> {
        let details = PlanDetails::from_plan(plan);
        let configured_concurrency = details.max_parallel_workers.clamp(1, 16);
        let (max_concurrency, fallback_reason): (usize, Option<String>) =
            match worktree::ensure_worktree_ready(root) {
                Ok(worktree::WorktreeBootstrap::AlreadyReady) => (configured_concurrency, None),
                Ok(worktree::WorktreeBootstrap::InitializedRepo) => {
                    let msg = format!(
                        "🌱 Git リポジトリが未初期化だったため自動で `git init` と初回コミットを作成しました（最大 {configured_concurrency} 並列の worktree 隔離を有効化）"
                    );
                    self.logger.info("orchestrator", &msg);
                    let _ = self.post(session_id, "progress", &msg);
                    (configured_concurrency, None)
                }
                Ok(worktree::WorktreeBootstrap::CreatedInitialCommit) => {
                    let msg = format!(
                        "🌱 初回コミット（HEAD）が未作成だったため空の初期コミットを作成しました（最大 {configured_concurrency} 並列の worktree 隔離を有効化）"
                    );
                    self.logger.info("orchestrator", &msg);
                    let _ = self.post(session_id, "progress", &msg);
                    (configured_concurrency, None)
                }
                Err(reason) => {
                    let note = format!(
                        "Git worktree 隔離を準備できないため 1 並列で安全に実行中（{reason}）"
                    );
                    self.logger.warn("orchestrator", &note);
                    (1, Some(note))
                }
            };
        let require_approval = details.require_part_approval;
        let total_parts = details.parts.len();

        // Persist effective concurrency / fallback reason (and reset interrupted parts on resume)
        // so the Parts Board accurately reflects real runtime parallelism.
        self.db(|s| {
            let p = s.get_plan(&plan.id)?;
            let mut d = PlanDetails::from_plan(&p);
            d.effective_parallel_workers = Some(max_concurrency);
            d.parallel_fallback_reason = fallback_reason.clone();
            if resuming {
                for part in &mut d.parts {
                    let step_completed = p
                        .steps
                        .iter()
                        .any(|st| st.id == part.step_id && st.status == "completed");
                    if step_completed {
                        part.status = PartStatus::Merged;
                        part.error = None;
                    } else if matches!(
                        part.status,
                        PartStatus::Running | PartStatus::Verifying | PartStatus::Merging | PartStatus::Failed
                    ) {
                        part.status = PartStatus::Pending;
                        part.error = None;
                    }
                }
            }
            s.set_plan_details(&plan.id, &d.to_json())
        })?;
        let fresh = self.db(|s| s.get_plan(&plan.id))?;
        self.emit(OrchestratorEvent::PlanUpdated { plan: fresh });

        let start_msg = match &fallback_reason {
            Some(reason) => format!(
                "🧩 パーツ開発を開始します（全 {total_parts} パーツ・実効並列数 1 / 設定 {configured_concurrency}・ユーザー確認: {}）\n> ⚠️ {reason}",
                if require_approval { "ON" } else { "OFF" }
            ),
            None => format!(
                "🧩 パーツ並列開発を開始します（全 {total_parts} パーツ・最大並列数 {max_concurrency}・ユーザー確認: {}）",
                if require_approval { "ON" } else { "OFF" }
            ),
        };
        self.logger.info("orchestrator", &start_msg);
        self.post(session_id, "progress", &start_msg)?;

        let project_name = self.db(|s| s.get_project(&plan.project_id)).ok().map(|p| p.name);
        let mut in_flight: HashSet<String> = HashSet::new();
        let mut live_worktrees: HashMap<String, PartWorktree> = HashMap::new();
        let mut seen_signal = self.part_signal.current();

        let (tx, rx) = mpsc::channel::<PartWorkerDone>();

        let loop_result: Result<std::result::Result<(), String>> = std::thread::scope(|scope| {
            loop {
                let current_plan = self.db(|s| s.get_plan(&plan.id))?;
                let current_details = PlanDetails::from_plan(&current_plan);
                let parts = current_details.parts;

                // 1. Merge any parts that are `Approved` (either auto-approved or user-approved).
                let approved_keys: Vec<String> = parts
                    .iter()
                    .filter(|p| p.status == PartStatus::Approved && !in_flight.contains(&p.part_key))
                    .map(|p| p.part_key.clone())
                    .collect();
                for key in approved_keys {
                    let Some(part) = parts.iter().find(|p| p.part_key == key) else {
                        continue;
                    };
                    let wt = live_worktrees.remove(&key).unwrap_or_else(|| {
                        reconstruct_worktree(root, part)
                    });
                    self.merge_and_finalize_part(&current_plan, root, session_id, part, &wt, total_parts)?;
                }

                // Reload after merges so newly unblocked parts are immediately visible.
                let current_plan = self.db(|s| s.get_plan(&plan.id))?;
                let current_details = PlanDetails::from_plan(&current_plan);
                let parts = current_details.parts;
                let merged_keys: HashSet<&str> = parts
                    .iter()
                    .filter(|p| p.status == PartStatus::Merged)
                    .map(|p| p.part_key.as_str())
                    .collect();

                // 2. Schedule runnable parts up to `max_concurrency`.
                // Prioritize `Revising` parts (user already gave feedback), then `Pending` parts whose deps are all Merged.
                let mut candidates: Vec<&PartState> = parts
                    .iter()
                    .filter(|p| p.status == PartStatus::Revising && !in_flight.contains(&p.part_key))
                    .collect();
                candidates.extend(parts.iter().filter(|p| {
                    p.status == PartStatus::Pending
                        && !in_flight.contains(&p.part_key)
                        && p.depends_on.iter().all(|dep| merged_keys.contains(dep.as_str()))
                }));

                for candidate in candidates {
                    if in_flight.len() >= max_concurrency {
                        break;
                    }
                    let Some(step) = current_plan.steps.iter().find(|s| s.id == candidate.step_id).cloned() else {
                        continue;
                    };
                    let part_key = candidate.part_key.clone();
                    let next_attempt = candidate.attempts + 1;
                    let (_, mut running_part) = self.mutate_part(&plan.id, &part_key, |p| {
                        p.status = PartStatus::Running;
                        p.attempts = next_attempt;
                        p.error = None;
                        if p.started_at.is_none() {
                            p.started_at = Some(Utc::now().to_rfc3339());
                        }
                    })?;
                    self.db(|s| {
                        s.update_step(
                            &step.id,
                            StepUpdate {
                                status: Some("running".into()),
                                attempts: Some(next_attempt as i64),
                                ..Default::default()
                            },
                        )
                    })?;
                    let initial_worker = step
                        .assigned_agent
                        .as_deref()
                        .and_then(WorkerKind::parse)
                        .unwrap_or(WorkerKind::Claude);
                    running_part.assigned_agent = Some(initial_worker.as_str().into());
                    self.emit(OrchestratorEvent::StepStarted {
                        plan_id: plan.id.clone(),
                        step_id: step.id.clone(),
                        position: step.position,
                        title: step.title.clone(),
                        worker: initial_worker,
                        routing_reason: step.routing_reason.clone().unwrap_or_default(),
                        attempt: next_attempt,
                    });

                    let merged_prereqs: Vec<(String, String, String)> = parts
                        .iter()
                        .filter(|p| p.status == PartStatus::Merged)
                        .map(|p| {
                            (
                                p.part_key.clone(),
                                p.title.clone(),
                                p.summary.clone().unwrap_or_else(|| "統合済み".into()),
                            )
                        })
                        .collect();
                    let targeted_capabilities: Vec<(String, String)> = running_part
                        .capability_ids
                        .iter()
                        .map(|cid| {
                            let title = current_details
                                .capabilities
                                .iter()
                                .find(|c| c.daihon_check_id == *cid)
                                .map(|c| c.title.clone())
                                .unwrap_or_else(|| cid.clone());
                            (cid.clone(), title)
                        })
                        .collect();
                    let ctx = self.overseer_context(&plan.id)?;
                    let plan_id = plan.id.clone();
                    let project_id = plan.project_id.clone();
                    let project_name = project_name.clone();
                    let root_buf = root.to_path_buf();
                    let tx_worker = tx.clone();

                    in_flight.insert(part_key.clone());
                    scope.spawn(move || {
                        let outcome = self.run_single_part(
                            &plan_id,
                            &project_id,
                            project_name.as_deref(),
                            &root_buf,
                            &ctx,
                            &step,
                            running_part,
                            &targeted_capabilities,
                            total_parts,
                            &merged_prereqs,
                        );
                        let _ = tx_worker.send(PartWorkerDone { part_key, outcome });
                    });
                }

                // 3. Check termination / wait state.
                let latest_plan = self.db(|s| s.get_plan(&plan.id))?;
                let latest_parts = PlanDetails::from_plan(&latest_plan).parts;
                if in_flight.is_empty() {
                    if latest_parts.iter().all(|p| p.status == PartStatus::Merged) {
                        return Ok(Ok(()));
                    }
                    let has_ready = latest_parts.iter().any(|p| {
                        matches!(p.status, PartStatus::Approved | PartStatus::Revising)
                            || (p.status == PartStatus::Pending
                                && p.depends_on.iter().all(|dep| {
                                    latest_parts
                                        .iter()
                                        .any(|m| m.part_key == *dep && m.status == PartStatus::Merged)
                                }))
                    });
                    if has_ready {
                        continue;
                    }
                    let waiting_on_human = latest_parts
                        .iter()
                        .any(|p| matches!(p.status, PartStatus::ReviewPending | PartStatus::NeedsInput));
                    if waiting_on_human {
                        seen_signal = self.part_signal.wait_since(seen_signal, Duration::from_millis(400));
                        continue;
                    }
                    // No active workers, no review-pending parts, and not all merged → failure.
                    let failed_lines: Vec<String> = latest_parts
                        .iter()
                        .filter(|p| p.status == PartStatus::Failed)
                        .map(|p| {
                            format!(
                                "「{}」(`{}`): {}",
                                p.title,
                                p.part_key,
                                p.error.as_deref().unwrap_or("失敗")
                            )
                        })
                        .collect();
                    let reason = if failed_lines.is_empty() {
                        "依存関係を満たせるパーツがなくなり停止しました".into()
                    } else {
                        format!("パーツ開発で失敗が発生しました: {}", failed_lines.join(" / "))
                    };
                    return Ok(Err(reason));
                }

                // 4. Wait briefly for a worker completion or a user approval/revision signal.
                match rx.recv_timeout(Duration::from_millis(200)) {
                    Ok(done) => {
                        in_flight.remove(&done.part_key);
                        self.handle_part_worker_done(
                            &plan.id,
                            session_id,
                            require_approval,
                            done,
                            &mut live_worktrees,
                        )?;
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        let cur_sig = self.part_signal.current();
                        if cur_sig != seen_signal {
                            seen_signal = cur_sig;
                        }
                    }
                    Err(RecvTimeoutError::Disconnected) => {
                        return Ok(Err("パーツワーカーとのチャネルが切断されました".into()));
                    }
                }
            }
        });

        loop_result
    }

    fn handle_part_worker_done(
        &self,
        plan_id: &str,
        session_id: &str,
        require_approval: bool,
        done: PartWorkerDone,
        live_worktrees: &mut HashMap<String, PartWorktree>,
    ) -> Result<()> {
        match done.outcome {
            PartWorkerOutcome::Verified(ok) => {
                live_worktrees.insert(done.part_key.clone(), ok.worktree.clone());
                let next_status = if require_approval {
                    PartStatus::ReviewPending
                } else {
                    PartStatus::Approved
                };
                let (plan, part) = self.mutate_part(plan_id, &done.part_key, |p| {
                    p.status = next_status;
                    p.summary = Some(ok.summary.clone());
                    p.last_achieved = ok.achieved.clone();
                    p.last_decisions = ok.decisions.clone();
                    p.last_spec_changes = ok.spec_changes.clone();
                    p.changed_files = ok.changed_files.clone();
                    p.verification_results = ok.verification_results.clone();
                    p.attempts = ok.attempts;
                    p.review_feedback = None;
                    p.pending_question_id = None;
                    p.blocker_question = None;
                    p.error = None;
                    if ok.worktree.isolated {
                        p.worktree_path = Some(ok.worktree.path.to_string_lossy().into_owned());
                        p.branch_name = Some(ok.worktree.branch.clone());
                    }
                })?;
                if require_approval {
                    let msg = format!(
                        "👀 パーツ「{}」（`{}`）の単体テストが通過しました。確認待ちです（パーツボードから「OK（統合へ）」または「修正を指示」を選んでください）。",
                        part.title, part.part_key
                    );
                    self.logger.info("orchestrator", &msg);
                    self.post(session_id, "progress", &msg)?;
                    let pname = self
                        .db(|s| s.get_project(&plan.project_id))
                        .map(|p| p.name)
                        .unwrap_or_else(|_| "Kantoku".into());
                    self.notify_part_review_async(plan_id, &pname, &part);
                }
            }
            PartWorkerOutcome::NeedsInput(ask) => {
                live_worktrees.insert(done.part_key.clone(), ask.worktree.clone());
                let plan_meta = self.db(|s| s.get_plan(plan_id))?;
                let part_title = PlanDetails::from_plan(&plan_meta)
                    .parts
                    .iter()
                    .find(|p| p.part_key == done.part_key)
                    .map(|p| p.title.clone())
                    .unwrap_or_else(|| done.part_key.clone());
                let q = super::clarify::PendingQuestion::new_execution_blocker(
                    &plan_meta.project_id,
                    session_id,
                    plan_id,
                    Some(done.part_key.clone()),
                    &part_title,
                    ask.question.clone(),
                    ask.options,
                );
                self.db(|s| super::clarify::upsert_question(s, q.clone()))?;
                let (_, part) = self.mutate_part(plan_id, &done.part_key, |p| {
                    p.status = PartStatus::NeedsInput;
                    p.pending_question_id = Some(q.id.clone());
                    p.blocker_question = Some(ask.question.clone());
                    p.changed_files = ask.changed_files.clone();
                    p.attempts = ask.attempts;
                    p.error = None;
                    if ask.worktree.isolated {
                        p.worktree_path = Some(ask.worktree.path.to_string_lossy().into_owned());
                        p.branch_name = Some(ask.worktree.branch.clone());
                    }
                })?;
                self.emit(OrchestratorEvent::QuestionOpened { question: q.clone() });
                let body = super::clarify::render_question_markdown(&q);
                self.logger.info(
                    "orchestrator",
                    format!("パーツ `{}`「{}」がユーザー確認を求めています（{}）", part.part_key, part.title, q.id),
                );
                self.post(session_id, "clarification", &body)?;
                let pname = self
                    .db(|s| s.get_project(&plan_meta.project_id))
                    .map(|p| p.name)
                    .unwrap_or_else(|_| "Kantoku".into());
                self.notify_question_async(&q, &pname);
            }
            PartWorkerOutcome::Failed(fail) => {
                if let Some(wt) = fail.worktree {
                    live_worktrees.insert(done.part_key.clone(), wt);
                }
                let (plan, part) = self.mutate_part(plan_id, &done.part_key, |p| {
                    p.status = PartStatus::Failed;
                    p.error = Some(fail.error.clone());
                    p.verification_results = fail.verification_results.clone();
                    p.attempts = fail.attempts;
                    p.finished_at = Some(Utc::now().to_rfc3339());
                })?;
                if let Some(step) = plan.steps.iter().find(|s| s.id == part.step_id) {
                    let _ = self.db(|s| {
                        s.update_step(
                            &step.id,
                            StepUpdate {
                                status: Some("failed".into()),
                                result_summary: Some(fail.error.clone()),
                                ..Default::default()
                            },
                        )
                    });
                }
                let msg = format!(
                    "⚠️ パーツ「{}」（`{}`）が失敗しました: {}",
                    part.title, part.part_key, fail.error
                );
                self.logger.error("orchestrator", &msg);
                self.post(session_id, "progress", &msg)?;
                // 詰まりの知らせ（設計メモ 6.2）: 試験用の出力先と発見に置くだけ。ほかのパーツは止めない。
                if let Some(root) = self.db(|s| s.get_project(&plan.project_id)).ok().and_then(|p| p.root_path) {
                    let details = PlanDetails::from_plan(&plan);
                    if let Err(e) = crate::notice::stuck::notify_failed_part(Path::new(&root), plan_id, &details, &part) {
                        self.logger.error("notice", &e);
                    }
                }
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn run_single_part(
        &self,
        plan_id: &str,
        project_id: &str,
        project_name: Option<&str>,
        root: &Path,
        ctx: &super::OverseerContext,
        step: &PlanStep,
        mut part: PartState,
        targeted_capabilities: &[(String, String)],
        total_parts: usize,
        merged_prereqs: &[(String, String, String)],
    ) -> PartWorkerOutcome {
        let router = self.worker_router();
        let kind = step.kind.as_deref().and_then(TaskKind::parse);
        let mut worker = step
            .assigned_agent
            .as_deref()
            .and_then(WorkerKind::parse)
            .unwrap_or_else(|| {
                router
                    .route(&RoutingInput {
                        title: &step.title,
                        instructions: step.instructions.as_deref().unwrap_or(""),
                        kind,
                        expected_paths: &step.expected_paths,
                        previous: None,
                    })
                    .worker
            });

        let guard = self.active_agents.register(ActiveAgentSpec {
            role: AgentRole::Worker,
            agent: worker.as_str().to_string(),
            log_source: format!("worker:{worker}"),
            project_id: Some(project_id.to_string()),
            project_name: project_name.map(ToString::to_string),
            task: format!("パーツ「{}」開発 ({})", part.title, part.part_key),
        });

        let wt = match worktree::create_part_worktree(root, plan_id, &part.part_key) {
            Ok(wt) => wt,
            Err(e) => {
                return PartWorkerOutcome::Failed(Box::new(PartFailed {
                    error: format!("worktree の作成に失敗しました: {e}"),
                    verification_results: vec![],
                    worktree: None,
                    attempts: part.attempts,
                }))
            }
        };
        if wt.isolated {
            let _ = self.mutate_part(plan_id, &part.part_key, |p| {
                p.worktree_path = Some(wt.path.to_string_lossy().into_owned());
                p.branch_name = Some(wt.branch.clone());
            });
        }

        let max_rounds = self.config.max_course_corrections + 1;
        let mut retry_reason: Option<String> = None;
        let mut last_verifications: Vec<VerificationResult> = Vec::new();
        let mut accumulated_changes: Vec<ChangedFile> = part.changed_files.clone();
        let mut attempts = part.attempts;

        for round in 1..=max_rounds {
            let task_label = format!(
                "パーツ「{}」開発 ({}){}",
                part.title,
                part.part_key,
                if round > 1 { format!(" [再試行 {round}]") } else { String::new() }
            );
            if round > 1 {
                attempts += 1;
                let _ = self.mutate_part(plan_id, &part.part_key, |p| {
                    p.status = PartStatus::Running;
                    p.attempts = attempts;
                    p.assigned_agent = Some(worker.as_str().into());
                });
                guard.reset_attempt(worker.as_str(), format!("worker:{worker}"), task_label);
            } else {
                guard.update_task(task_label);
            }

            let Some(runner) = self.workers.get(worker) else {
                return PartWorkerOutcome::Failed(Box::new(PartFailed {
                    error: format!("作業エージェント {worker} のランナーが設定されていません"),
                    verification_results: last_verifications,
                    worktree: Some(wt),
                    attempts,
                }));
            };
            let prompt = build_part_worker_prompt(
                ctx,
                step,
                &part,
                targeted_capabilities,
                total_parts,
                worker,
                merged_prereqs,
                retry_reason.as_deref(),
            );
            let run_record = self
                .db(|s| {
                    s.start_worker_run_detailed(NewWorkerRun {
                        project_id: project_id.to_string(),
                        plan_step_id: Some(step.id.clone()),
                        agent: worker.as_str().into(),
                        prompt: prompt.clone(),
                        workdir: Some(wt.path.to_string_lossy().into_owned()),
                        routing_reason: Some(format!("パーツ `{}` ({})", part.part_key, part.title)),
                        attempt: attempts as i64,
                    })
                })
                .ok();

            let worker_source = format!("worker:{worker}");
            self.logger.info(
                &worker_source,
                format!(
                    "パーツ `{}`「{}」起動（{worker}・試行 {attempts}・workdir={}）",
                    part.part_key,
                    part.title,
                    wt.path.display()
                ),
            );
            let result = run_worker_with_logger(
                runner.as_ref(),
                &WorkerTask {
                    worker,
                    prompt,
                    workdir: wt.path.clone(),
                    timeout: self.config.worker_timeout,
                    env: Vec::new(),
                },
                &self.logger,
                &worker_source,
            );
            let took = Duration::from_millis(result.duration_ms);
            if result.success {
                self.logger.log(
                    LogLevel::Info,
                    &worker_source,
                    format!(
                        "パーツ `{}` 実装完了: exit {:?}（{}・変更 {} 件）",
                        part.part_key,
                        result.exit_code,
                        secs(took),
                        result.changed_files.len()
                    ),
                    Some(took),
                );
            } else {
                self.logger.log(
                    LogLevel::Error,
                    &worker_source,
                    format!(
                        "パーツ `{}` 失敗: exit {:?}（{}）",
                        part.part_key,
                        result.exit_code,
                        secs(took)
                    ),
                    Some(took),
                );
            }

            let summary = result
                .markers
                .summary
                .clone()
                .unwrap_or_else(|| tail_lines(&result.stdout, 3));
            if let Some(rr) = run_record {
                let _ = self.db(|s| {
                    s.complete_worker_run(
                        &rr.id,
                        WorkerRunCompletion {
                            status: if result.success { "succeeded" } else { "failed" }.into(),
                            exit_code: result.exit_code.map(i64::from),
                            output_summary: Some(summary.clone()),
                            command: Some(result.command.clone()),
                            stdout: Some(result.stdout.clone()),
                            stderr: Some(result.stderr.clone()),
                            changed_files: result.changed_files.clone(),
                            duration_ms: Some(result.duration_ms as i64),
                        },
                    )
                });
            }

            for cf in &result.changed_files {
                if let Some(existing) = accumulated_changes.iter_mut().find(|x| x.path == cf.path) {
                    existing.change = cf.change;
                } else {
                    accumulated_changes.push(cf.clone());
                }
            }

            // If the worker hit a genuine unresolvable blocker and emitted
            // `KANTOKU_QUESTION:`, pause ONLY this part in `needs_input` while
            // independent peer parts keep running in parallel.
            if let Some(q_text) = result.markers.question.clone() {
                return PartWorkerOutcome::NeedsInput(Box::new(PartNeedsInput {
                    question: q_text,
                    options: result.markers.question_options.clone(),
                    changed_files: accumulated_changes,
                    worktree: wt,
                    attempts,
                }));
            }

            if !result.success {
                let tail = result
                    .spawn_error
                    .clone()
                    .unwrap_or_else(|| tail_lines(&result.stderr, 10));
                if round < max_rounds {
                    retry_reason = Some(build_retry_handoff_reason(worker, &result, &accumulated_changes));
                    // On silent timeout, keep existing partial progress and allow routing to switch if another worker fits.
                    worker = router
                        .route(&RoutingInput {
                            title: &step.title,
                            instructions: step.instructions.as_deref().unwrap_or(""),
                            kind,
                            expected_paths: &step.expected_paths,
                            previous: Some(PreviousAttempt { worker, failed: true }),
                        })
                        .worker;
                    continue;
                }
                let reason_headline = if result.timed_out {
                    format!(
                        "作業エージェント {worker} が無応答タイムアウトで中断しました（{}）: {tail}",
                        secs(took)
                    )
                } else {
                    format!("作業エージェント {worker} が失敗しました (exit {:?}): {tail}", result.exit_code)
                };
                return PartWorkerOutcome::Failed(Box::new(PartFailed {
                    error: reason_headline,
                    verification_results: last_verifications,
                    worktree: Some(wt),
                    attempts,
                }));
            }

            // Per-part verification inside the isolated worktree.
            let _ = self.mutate_part(plan_id, &part.part_key, |p| {
                p.status = PartStatus::Verifying;
                p.changed_files = accumulated_changes.clone();
            });
            guard.update_task(format!("パーツ「{}」単体テスト ({})", part.title, part.part_key));

            let collected = verify::collect_commands_detailed(
                &part.verification_commands,
                &result.markers.verify_commands,
                &[],
                &[],
                &wt.path,
            );
            let mut vresults = Vec::with_capacity(collected.commands.len());
            for cmd in &collected.commands {
                self.logger.info(
                    "verify",
                    format!("パーツ `{}` 単体検証: `{}`", part.part_key, cmd.command),
                );
                let r = verify::run_command(cmd, &wt.path, self.config.verify_timeout, self.config.usage_timeout);
                self.logger.log(
                    if r.success { LogLevel::Info } else { LogLevel::Error },
                    "verify",
                    format!(
                        "パーツ `{}` 単体検証 `{}` → exit {:?}（{}）",
                        part.part_key,
                        r.command,
                        r.exit_code,
                        secs(Duration::from_millis(r.duration_ms))
                    ),
                    Some(Duration::from_millis(r.duration_ms)),
                );
                vresults.push(r);
            }
            last_verifications = vresults.clone();
            let _ = self.mutate_part(plan_id, &part.part_key, |p| {
                p.verification_results = vresults.clone();
            });

            let failed_cmds: Vec<String> = vresults
                .iter()
                .filter(|r| !r.success)
                .map(|r| {
                    format!(
                        "`{}` (exit {:?})\nstdout:\n{}\nstderr:\n{}",
                        r.command, r.exit_code, r.stdout_tail, r.stderr_tail
                    )
                })
                .collect();
            if failed_cmds.is_empty() {
                part.attempts = attempts;
                return PartWorkerOutcome::Verified(Box::new(PartVerified {
                    summary: if summary.trim().is_empty() {
                        format!("パーツ「{}」を実装し単体テストを通過しました", part.title)
                    } else {
                        summary
                    },
                    achieved: result.markers.achieved.clone(),
                    decisions: result.markers.decisions.clone(),
                    spec_changes: result.markers.spec_changes.clone(),
                    changed_files: accumulated_changes,
                    verification_results: vresults,
                    worktree: wt,
                    attempts,
                }));
            }

            if round < max_rounds {
                retry_reason = Some(format!(
                    "パーツ単体テストで以下のコマンドが失敗しました。原因を修正してすべて通してください:\n{}",
                    failed_cmds.join("\n\n")
                ));
                continue;
            }

            return PartWorkerOutcome::Failed(Box::new(PartFailed {
                error: format!(
                    "パーツ単体テストが通りませんでした（{} 件失敗）",
                    failed_cmds.len()
                ),
                verification_results: vresults,
                worktree: Some(wt),
                attempts,
            }));
        }

        PartWorkerOutcome::Failed(Box::new(PartFailed {
            error: "パーツの最大試行回数に達しました".into(),
            verification_results: last_verifications,
            worktree: Some(wt),
            attempts,
        }))
    }

    /// Merge an approved part's worktree branch sequentially into `root`,
    /// resolving any merge conflict with an agent, cleaning up the worktree,
    /// and marking the part `Merged` (+ step `completed`).
    fn merge_and_finalize_part(
        &self,
        plan: &Plan,
        root: &Path,
        session_id: &str,
        part: &PartState,
        wt: &PartWorktree,
        total_parts: usize,
    ) -> Result<()> {
        self.mutate_part(&plan.id, &part.part_key, |p| {
            p.status = PartStatus::Merging;
        })?;
        self.logger.info(
            "orchestrator",
            format!("パーツ `{}`「{}」をメイン作業ツリーへ統合します", part.part_key, part.title),
        );

        match worktree::merge_part_worktree(root, wt, &part.part_key) {
            Ok(MergeOutcome::Merged { .. }) | Ok(MergeOutcome::NoChanges) => {
                worktree::cleanup_part_worktree(root, wt);
                self.mark_part_merged(plan, root, session_id, part, total_parts)?;
            }
            Ok(MergeOutcome::Conflict { files, detail }) => {
                self.logger.warn(
                    "orchestrator",
                    format!(
                        "パーツ `{}` 統合時にコンフリクト発生（{}）— エージェントで自動解消を試みます",
                        part.part_key,
                        files.join(", ")
                    ),
                );
                let resolved = self.resolve_merge_conflict(plan, root, part, &files, &detail);
                match resolved {
                    Ok(()) => {
                        worktree::cleanup_part_worktree(root, wt);
                        self.mark_part_merged(plan, root, session_id, part, total_parts)?;
                    }
                    Err(e) => {
                        worktree::abort_merge(root);
                        self.mutate_part(&plan.id, &part.part_key, |p| {
                            p.status = PartStatus::Failed;
                            p.error = Some(format!("マージコンフリクトを自動解消できませんでした: {e}"));
                            p.finished_at = Some(Utc::now().to_rfc3339());
                        })?;
                        self.post(
                            session_id,
                            "progress",
                            &format!("⚠️ パーツ「{}」の統合時にマージコンフリクトを解消できませんでした: {e}", part.title),
                        )?;
                    }
                }
            }
            Err(e) => {
                self.mutate_part(&plan.id, &part.part_key, |p| {
                    p.status = PartStatus::Failed;
                    p.error = Some(format!("パーツの統合に失敗しました: {e}"));
                    p.finished_at = Some(Utc::now().to_rfc3339());
                })?;
                self.post(
                    session_id,
                    "progress",
                    &format!("⚠️ パーツ「{}」の統合に失敗しました: {e}", part.title),
                )?;
            }
        }
        Ok(())
    }

    fn resolve_merge_conflict(
        &self,
        plan: &Plan,
        root: &Path,
        part: &PartState,
        files: &[String],
        detail: &str,
    ) -> std::result::Result<(), String> {
        let worker = [WorkerKind::Claude, WorkerKind::Codex, WorkerKind::Agy]
            .into_iter()
            .find(|w| self.config.enabled_workers.contains(w) && self.workers.get(*w).is_some())
            .ok_or_else(|| "コンフリクト解消に使える作業エージェントがありません".to_string())?;
        let runner = self
            .workers
            .get(worker)
            .ok_or_else(|| format!("worker {worker} unavailable"))?;
        let project_name = self.db(|s| s.get_project(&plan.project_id)).ok().map(|p| p.name);
        let _guard = self.active_agents.register(ActiveAgentSpec {
            role: AgentRole::Worker,
            agent: worker.as_str().into(),
            log_source: format!("worker:{worker}"),
            project_id: Some(plan.project_id.clone()),
            project_name,
            task: format!("コンフリクト解消: パーツ「{}」", part.title),
        });
        let prompt = build_conflict_resolution_prompt(part, files, detail);
        let conflict_source = format!("worker:{worker}");
        let res = run_worker_with_logger(
            runner.as_ref(),
            &WorkerTask {
                worker,
                prompt,
                workdir: root.to_path_buf(),
                timeout: self.config.worker_timeout,
                env: Vec::new(),
            },
            &self.logger,
            &conflict_source,
        );
        if !res.success {
            return Err(format!(
                "コンフリクト解消エージェント ({worker}) が失敗しました (exit {:?})",
                res.exit_code
            ));
        }
        worktree::finalize_merge_after_conflict(root, &part.part_key)?;
        Ok(())
    }

    fn mark_part_merged(
        &self,
        plan: &Plan,
        root: &Path,
        session_id: &str,
        part: &PartState,
        total_parts: usize,
    ) -> Result<()> {
        let merged_at = Utc::now().to_rfc3339();
        let summary = part
            .summary
            .clone()
            .unwrap_or_else(|| format!("パーツ「{}」を統合しました", part.title));
        let achieved_self_report = part
            .last_achieved
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| summary.clone());
        let report = TaskProgressReport {
            id: format!("rep-{}", &Uuid::new_v4().simple().to_string()[..8]),
            part_key: part.part_key.clone(),
            part_title: part.title.clone(),
            worker: part.assigned_agent.clone(),
            capability_ids: part.capability_ids.clone(),
            achieved_self_report,
            decisions: part.last_decisions.clone(),
            spec_changes: part.last_spec_changes.clone(),
            created_at: merged_at.clone(),
        };

        // Fast file-based Daihon snapshot for status recomputation (never fakes Passed;
        // stale passes from before `merged_at` are rejected and reverted to VerifyPending).
        let snap = DaihonClient::new(root)
            .with_mode(SnapshotMode::FilesOnly)
            .snapshot()
            .ok();

        let (fresh_plan, updated_part, updated_caps, target_sid, needs_verify_ids) = self.db(|s| {
            let p = s.get_plan(&plan.id)?;
            let mut d = PlanDetails::from_plan(&p);
            let mut snap_part = part.clone();
            if let Some(pt) = d.parts.iter_mut().find(|pt| pt.part_key == part.part_key) {
                pt.status = PartStatus::Merged;
                pt.worktree_path = None;
                pt.finished_at = Some(merged_at.clone());
                snap_part = pt.clone();
            }
            let target_sid = d
                .daihon_scenario_id
                .clone()
                .or_else(|| d.target_scenario_id.clone());
            // Invalidate any previously Passed capability linked to this newly merged part
            // so it reverts to VerifyPending until Daihon re-verifies it.
            capabilities::mark_linked_capabilities_merged(&mut d.capabilities, &part.capability_ids, &merged_at);
            let needs_verify = capabilities::recompute_capability_statuses(
                &mut d.capabilities,
                &d.parts,
                snap.as_ref(),
                target_sid.as_deref(),
                &merged_at,
                None,
            );
            d.progress_reports.push(report.clone());
            let caps_clone = d.capabilities.clone();
            s.set_plan_details(&plan.id, &d.to_json())?;
            let fresh = s.get_plan(&plan.id)?;
            Ok((fresh, snap_part, caps_clone, target_sid, needs_verify))
        })?;

        self.emit(OrchestratorEvent::PartUpdated {
            plan_id: plan.id.clone(),
            part: updated_part,
        });
        self.emit(OrchestratorEvent::ProgressReportAdded {
            plan_id: plan.id.clone(),
            report: report.clone(),
        });
        self.emit(OrchestratorEvent::PlanUpdated { plan: fresh_plan.clone() });

        // Persist worker's autonomous design decisions into long-term project memory.
        if !report.decisions.is_empty() {
            let source_ref = format!("part:{}:{}", plan.id, part.part_key);
            let _ = self.db(|s| {
                for dec in &report.decisions {
                    let title: String = dec.chars().take(60).collect();
                    let _ = s.record_decision(NewDecision {
                        project_id: plan.project_id.clone(),
                        session_id: Some(session_id.to_string()),
                        title,
                        conclusion: dec.clone(),
                        rationale: Some(format!(
                            "パーツ「{}」（{}）の作業中にエージェントが自律判断",
                            part.title,
                            part.assigned_agent.as_deref().unwrap_or("-")
                        )),
                        tradeoffs: None,
                        source_ref: Some(source_ref.clone()),
                    });
                }
                Ok(())
            });
        }

        // Write human-readable & machine-readable progress logs under `.kantoku/reports/`
        // (excluded via `.git/info/exclude` so git status stays clean).
        worktree::ensure_git_exclude(root);
        let _ = capabilities::append_progress_report_files(root, &fresh_plan, &report, &updated_caps);

        if let Some(step) = fresh_plan.steps.iter().find(|s| s.id == part.step_id) {
            self.db(|s| {
                s.update_step(
                    &step.id,
                    StepUpdate {
                        status: Some("completed".into()),
                        result_summary: Some(summary.clone()),
                        ..Default::default()
                    },
                )
            })?;
            self.emit(OrchestratorEvent::StepFinished {
                plan_id: plan.id.clone(),
                step_id: step.id.clone(),
                position: step.position,
                summary: summary.clone(),
            });
        }
        let merged_count = PlanDetails::from_plan(&fresh_plan)
            .parts
            .iter()
            .filter(|p| p.status == PartStatus::Merged)
            .count();
        self.log_event(
            &plan.project_id,
            Some(&plan.id),
            Some(&part.step_id),
            "part_merged",
            &format!("パーツ「{}」（`{}`）を統合 ({merged_count}/{total_parts})", part.title, part.part_key),
            Some(json!({"part_key": part.part_key, "merged": merged_count, "total": total_parts})),
        )?;
        let chat_report = capabilities::render_progress_report_chat(&report, &updated_caps, merged_count, total_parts);
        self.post(session_id, "progress", &chat_report)?;
        self.persist_context(&plan.id)?;

        // Immediately request Daihon verification for any capability that just reached
        // VerifyPending (without waiting for the rest of the plan or periodic watch).
        if !needs_verify_ids.is_empty() {
            self.request_immediate_daihon_verification(&plan.id, root, target_sid, needs_verify_ids);
        }
        Ok(())
    }

    /// Update pre-approval options (`execution_strategy`, `max_parallel_workers`,
    /// `require_part_approval`) directly on a `planning` plan.
    pub fn update_plan_options(
        &self,
        plan_id: &str,
        execution_strategy: Option<super::parts::ExecutionStrategy>,
        max_parallel_workers: Option<usize>,
        require_part_approval: Option<bool>,
    ) -> Result<Plan> {
        let plan = self.db(|s| s.get_plan(plan_id))?;
        if plan.status != PlanStatus::Planning.as_str() {
            return Err(OrchestratorError::InvalidState(format!(
                "実行オプションを変更できるのは承認待ち（planning）のプランだけです（現在: {}）",
                plan.status
            )));
        }
        let updated = self.db(|s| {
            let p = s.get_plan(plan_id)?;
            let mut d = PlanDetails::from_plan(&p);
            if let Some(st) = execution_strategy {
                d.execution_strategy = st;
            }
            if let Some(m) = max_parallel_workers {
                d.max_parallel_workers = m.clamp(1, 16);
            }
            if let Some(req) = require_part_approval {
                d.require_part_approval = req;
            }
            if d.execution_strategy == super::parts::ExecutionStrategy::ParallelParts && d.parts.is_empty() {
                d.parts = super::parts::synthesize_parts_from_steps(&p.steps);
                if !d.capabilities.is_empty() {
                    let all_cap_ids: Vec<String> = d
                        .capabilities
                        .iter()
                        .map(|c| c.daihon_check_id.clone())
                        .collect();
                    for part in &mut d.parts {
                        if part.capability_ids.is_empty() {
                            part.capability_ids = all_cap_ids.clone();
                        }
                    }
                }
            }
            s.set_plan_details(plan_id, &d.to_json())?;
            s.get_plan(plan_id)
        })?;
        self.emit(OrchestratorEvent::PlanUpdated { plan: updated.clone() });
        Ok(updated)
    }

    /// Approve a part waiting in `review_pending` so the coordinator merges it
    /// into the main working tree and unlocks dependent parts.
    pub fn approve_part(&self, plan_id: &str, part_key: &str) -> Result<Plan> {
        let plan = self.db(|s| s.get_plan(plan_id))?;
        let details = PlanDetails::from_plan(&plan);
        let Some(existing) = details.parts.iter().find(|p| p.part_key == part_key) else {
            return Err(OrchestratorError::InvalidState(format!(
                "パーツ `{part_key}` が見つかりません"
            )));
        };
        if existing.status != PartStatus::ReviewPending {
            return Err(OrchestratorError::InvalidState(format!(
                "パーツ `{part_key}` は確認待ちではありません（現在: {}）",
                existing.status.as_str()
            )));
        }
        let (updated, part) = self.mutate_part(plan_id, part_key, |p| {
            p.status = PartStatus::Approved;
            p.review_feedback = None;
        })?;
        if let Some(sid) = &updated.session_id {
            let _ = self.post(
                sid,
                "progress",
                &format!("👍 パーツ「{}」（`{}`）を承認しました。メインツリーへ統合します。", part.title, part.part_key),
            );
        }
        self.part_signal.notify();
        Ok(updated)
    }

    /// Send user revision feedback on a `review_pending` (or `failed`) part so
    /// its agent revises the implementation inside the same worktree and re-runs
    /// part verification.
    pub fn request_part_revision(&self, plan_id: &str, part_key: &str, feedback: &str) -> Result<Plan> {
        let fb = feedback.trim();
        if fb.is_empty() {
            return Err(OrchestratorError::InvalidState("修正指示を入力してください".into()));
        }
        let plan = self.db(|s| s.get_plan(plan_id))?;
        let details = PlanDetails::from_plan(&plan);
        let Some(existing) = details.parts.iter().find(|p| p.part_key == part_key) else {
            return Err(OrchestratorError::InvalidState(format!(
                "パーツ `{part_key}` が見つかりません"
            )));
        };
        if !matches!(existing.status, PartStatus::ReviewPending | PartStatus::Failed) {
            return Err(OrchestratorError::InvalidState(format!(
                "パーツ `{part_key}` に修正指示を出せるのは確認待ちまたは失敗時のみです（現在: {}）",
                existing.status.as_str()
            )));
        }
        let (updated, part) = self.mutate_part(plan_id, part_key, |p| {
            p.status = PartStatus::Revising;
            p.review_feedback = Some(fb.to_string());
            p.error = None;
        })?;
        if let Some(sid) = &updated.session_id {
            let _ = self.post(
                sid,
                "progress",
                &format!("✏️ パーツ「{}」（`{}`）に修正を指示しました: {fb}", part.title, part.part_key),
            );
        }
        self.part_signal.notify();
        Ok(updated)
    }

    /// Return a human-readable diff preview for one part's isolated worktree
    /// (used in the Parts Board review drawer).
    pub fn get_part_diff(&self, plan_id: &str, part_key: &str) -> Result<String> {
        let plan = self.db(|s| s.get_plan(plan_id))?;
        let project = self.db(|s| s.get_project(&plan.project_id))?;
        let Some(root) = self.resolve_project_root(&project) else {
            return Ok(String::new());
        };
        let details = PlanDetails::from_plan(&plan);
        let Some(part) = details.parts.iter().find(|p| p.part_key == part_key) else {
            return Err(OrchestratorError::InvalidState(format!(
                "パーツ `{part_key}` が見つかりません"
            )));
        };
        let wt_path = part.worktree_path.as_deref().map(PathBuf::from);
        let diff = worktree::part_worktree_diff(&root, wt_path.as_deref(), part.branch_name.as_deref(), 48 * 1024);
        if !diff.is_empty() {
            return Ok(diff);
        }
        if !part.changed_files.is_empty() {
            let list: Vec<String> = part
                .changed_files
                .iter()
                .map(|c| format!("- {:?}: {}", c.change, c.path))
                .collect();
            return Ok(format!("（worktree は統合済みまたは差分なし。変更ファイル一覧）\n{}", list.join("\n")));
        }
        Ok(String::new())
    }
}

fn reconstruct_worktree(root: &Path, part: &PartState) -> PartWorktree {
    if let (Some(p), Some(b)) = (&part.worktree_path, &part.branch_name) {
        let base_commit = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["merge-base", "HEAD", b])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "HEAD".into());
        PartWorktree {
            path: PathBuf::from(p),
            branch: b.clone(),
            base_commit,
            isolated: true,
        }
    } else {
        PartWorktree {
            path: root.to_path_buf(),
            branch: String::new(),
            base_commit: String::new(),
            isolated: false,
        }
    }
}

/// Build a rich handoff note for the next retry attempt so partial files and
/// findings from a timed-out or crashed run are reused instead of re-executed
/// from scratch.
fn build_retry_handoff_reason(
    worker: WorkerKind,
    result: &crate::workers::WorkerRunResult,
    accumulated_changes: &[ChangedFile],
) -> String {
    let mut sections = Vec::new();
    let took_secs = result.duration_ms / 1000;
    if result.timed_out {
        sections.push(format!(
            "前回の作業エージェント ({worker}) は無応答タイムアウトにより中断されました（総経過 {took_secs} 秒）。"
        ));
    } else if let Some(err) = result.spawn_error.as_deref().filter(|s| !s.trim().is_empty()) {
        sections.push(format!("前回の作業エージェント ({worker}) を起動できませんでした: {err}"));
    } else {
        sections.push(format!(
            "前回の作業エージェント ({worker}) が異常終了しました (exit {:?}・経過 {took_secs} 秒)。",
            result.exit_code
        ));
    }

    if !accumulated_changes.is_empty() {
        let mut files: Vec<String> = accumulated_changes
            .iter()
            .take(30)
            .map(|c| format!("- {:?}: {}", c.change, c.path))
            .collect();
        if accumulated_changes.len() > 30 {
            files.push(format!("- …ほか {} 件", accumulated_changes.len() - 30));
        }
        sections.push(format!(
            "### この worktree に残っている前回の途中成果ファイル\n{}",
            files.join("\n")
        ));
    }

    let stdout_tail = tail_lines(&result.stdout, 14);
    if !stdout_tail.trim().is_empty() {
        let clipped: String = stdout_tail.chars().rev().take(1600).collect::<String>().chars().rev().collect();
        sections.push(format!("### 前回の途中出力（末尾）\n{clipped}"));
    }

    let stderr_tail = tail_lines(&result.stderr, 8);
    if !stderr_tail.trim().is_empty() {
        sections.push(format!("### 前回の stderr（末尾）\n{stderr_tail}"));
    }

    if !accumulated_changes.is_empty() || !stdout_tail.trim().is_empty() || result.timed_out {
        sections.push(
            "**重要（途中引き継ぎ）**: この作業ディレクトリ（worktree）には前回の試行で作ったファイルや検証結果がそのまま残っています。\
             同じ調査・実機実験・実装を最初からやり直さず、まず上記の既存ファイルと前回出力を確認したうえで、未完了の残り作業・ドキュメント・テストだけを仕上げて完了してください。"
                .into(),
        );
    }

    sections.join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::FileChange;
    use crate::workers::{WorkerMarkers, WorkerRunResult};

    #[test]
    fn retry_handoff_preserves_prior_stdout_and_changed_files_on_timeout() {
        let res = WorkerRunResult {
            worker: WorkerKind::Agy,
            command: "agy ...".into(),
            workdir: "/tmp/wt".into(),
            success: false,
            exit_code: None,
            timed_out: true,
            spawn_error: None,
            stdout: "実験1完了\n--settings なら確認なしで Read が通ることを確認済み\n残り: docs を書くだけ".into(),
            stderr: "root agent idle; waiting for 1 background task(s) to finish".into(),
            changed_files: vec![],
            duration_ms: 1_800_000,
            started_at: "2026-12-01T13:06:42Z".into(),
            finished_at: "2026-12-01T13:36:42Z".into(),
            markers: WorkerMarkers::default(),
            error_text: String::new(),
        };
        let changes = vec![ChangedFile {
            path: "fixtures/claude/add-dir-prompt-default-no.txt".into(),
            change: FileChange::Added,
        }];
        let msg = build_retry_handoff_reason(WorkerKind::Agy, &res, &changes);
        assert!(msg.contains("無応答タイムアウト"), "{msg}");
        assert!(msg.contains("fixtures/claude/add-dir-prompt-default-no.txt"), "{msg}");
        assert!(msg.contains("--settings なら確認なしで Read が通る"), "{msg}");
        assert!(msg.contains("最初からやり直さず"), "{msg}");
    }
}

//! Scenario `kantoku-overseer-e2e-dev` (01), Steps 1–5 — every `[auto]`
//! check, driven through the real orchestrator with real child processes
//! (mock `claude` / `codex` / `agy` / `daihon` executables).

mod common;

use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use common::e2e::{git, greet_plan, E2e, REQUEST};
use kantoku_lib::commands::AppState;
use kantoku_lib::llm::{DeterministicBrain, DeviationKind, MockOverseerBrain, OverseerBrain};
use kantoku_lib::memory::{FileChange, MemoryStore};
use kantoku_lib::orchestrator::{
    CollectingSink, Intent, NullSink, Orchestrator, OrchestratorError, OrchestratorEvent, OverseerContext,
};
use kantoku_lib::process::run_shell;
use kantoku_lib::workers::{run_worker, WorkerKind, WorkerRunner, WorkerTask};

fn mock_brain() -> Arc<MockOverseerBrain> {
    Arc::new(MockOverseerBrain::with_plan(greet_plan()))
}

// ---------------------------------------------------------------------------
// Step 1: アプリ起動と俯瞰エージェントとのプランニング
// ---------------------------------------------------------------------------

/// s1-c1 (IPC layer): a chat message sent through the same `AppState` the
/// Tauri commands use reaches the single overseer and a reply comes back and
/// is persisted in order.
#[test]
fn s1_c1_chat_round_trip_through_ipc_state() {
    let e = E2e::new();
    let state = AppState::new(MemoryStore::open(&e.db).unwrap(), &e.state_dir)
        .with_overrides(Some(Arc::new(DeterministicBrain::new())), Some(e.cli_workers()));
    let project = state
        .create_project("greet", Some(&e.root.to_string_lossy()), None)
        .unwrap();
    state.select_project(&project.id).unwrap();
    assert_eq!(state.settings().unwrap().current_project_id.as_deref(), Some(project.id.as_str()));

    let resp = state
        .send_message(&project.id, None, "こんにちは、今どんな状況？", Arc::new(NullSink))
        .unwrap();
    assert_eq!(resp.intent, Intent::Chat);
    assert_eq!(resp.reply.role, "assistant");
    assert!(resp.reply.content.contains("俯瞰エージェント"));
    // The overseer sees the Daihon state of the project in plain chat too.
    assert!(resp.reply.content.contains("greet-cli"), "{}", resp.reply.content);

    let msgs = state
        .with_store(|s| s.list_messages(&resp.session_id).map_err(|e| e.to_string()))
        .unwrap();
    let roles: Vec<_> = msgs.iter().map(|m| m.role.as_str()).collect();
    assert_eq!(roles, ["user", "assistant"]);
    assert_eq!(msgs[0].content, "こんにちは、今どんな状況？");
    // Same session is reused for the next message (single conversation window).
    let resp2 = state
        .send_message(&project.id, None, "よろしく", Arc::new(NullSink))
        .unwrap();
    assert_eq!(resp2.session_id, resp.session_id);
}

/// The `list_plans` IPC command returns the project's plan history (the
/// Daihon & workers screen and the chat's final report card read it).
#[test]
fn list_plans_returns_plan_history_through_ipc_state() {
    let e = E2e::new();
    let state = AppState::new(MemoryStore::open(&e.db).unwrap(), &e.state_dir)
        .with_overrides(Some(Arc::new(DeterministicBrain::new())), Some(e.cli_workers()));
    let project = state
        .create_project("greet", Some(&e.root.to_string_lossy()), None)
        .unwrap();
    assert!(state.list_plans(&project.id).unwrap().is_empty());
    let resp = state.send_message(&project.id, None, REQUEST, Arc::new(NullSink)).unwrap();
    let plan = resp.plan.expect("a dev request yields a plan");
    let plans = state.list_plans(&project.id).unwrap();
    assert_eq!(plans.len(), 1);
    assert_eq!(plans[0].id, plan.id);
    assert_eq!(plans[0].status, "planning");
}

/// s1-c1 (launch verification): the built `kantoku` app binary starts in
/// headless mode and completes a send / receive with the overseer.
#[test]
fn s1_c1_app_binary_headless_chat_launch_check() {
    let e = E2e::new();
    let out = Command::new(env!("CARGO_BIN_EXE_kantoku"))
        .args(["--headless-chat", "--project", "launch-check", "--db"])
        .arg(e.dir.path().join("headless.db"))
        .arg("--root")
        .arg(&e.root)
        .arg(REQUEST)
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["sent"], REQUEST);
    assert_eq!(v["intent"], "dev_request");
    assert_eq!(v["plan_status"], "planning");
    assert!(v["reply"].as_str().unwrap().contains("承認"));
}

/// s1-c2: a request produces a plan (approach + steps + recommended worker)
/// instead of implementation; nothing runs until approval; approval moves
/// `planning` → `approved` → `executing`.
#[test]
fn s1_c2_request_yields_plan_and_nothing_runs_before_approval() {
    let e = E2e::new();
    let store = e.open_store();
    let project = e.project(&store);
    let sink = Arc::new(CollectingSink::new());
    // Real deterministic planner (not the scripted plan) for this check.
    let orch = e.orchestrator(store.clone(), Arc::new(DeterministicBrain::new()), sink.clone());

    let resp = orch.handle_message(&project.id, None, REQUEST).unwrap();
    assert_eq!(resp.intent, Intent::DevRequest);
    let plan = resp.plan.clone().unwrap();
    assert_eq!(plan.status, "planning");
    assert!(plan.steps.len() >= 2);
    assert!(plan.approach.as_deref().unwrap().contains("即実装には入らず"));
    for s in &plan.steps {
        assert!(s.instructions.as_deref().is_some_and(|i| !i.is_empty()));
        assert!(WorkerKind::parse(s.assigned_agent.as_deref().unwrap()).is_some());
        assert!(s.routing_reason.as_deref().is_some_and(|r| !r.is_empty()));
        assert_eq!(s.status, "pending");
    }
    assert!(resp.reply.content.contains("まだ実装は始めていません"));
    assert!(resp.reply.content.contains("推奨"));

    // Not implemented: no worker process, no file change, no worker run.
    assert!(e.worker_log().is_empty());
    assert!(git(&e.root, &["status", "--porcelain"]).trim().is_empty());
    assert!(store.lock().unwrap().list_worker_runs(&project.id, None).unwrap().is_empty());
    assert!(matches!(orch.run_plan(&plan.id), Err(OrchestratorError::InvalidState(_))));
    assert!(e.worker_log().is_empty());

    // Approval via chat.
    let approve = orch.handle_message(&project.id, Some(&resp.session_id), "承認します").unwrap();
    assert_eq!(approve.intent, Intent::ApprovePlan);
    assert_eq!(approve.plan.as_ref().unwrap().status, "approved");
    assert_eq!(orch.active_plan(&project.id).unwrap().unwrap().status, "approved");
    // Approving twice is rejected.
    assert!(orch.approve_plan(&plan.id).is_err());

    // Execution starts only now.
    let outcome = orch.run_plan(&plan.id).unwrap();
    let statuses: Vec<String> = sink
        .events()
        .into_iter()
        .filter_map(|ev| match ev {
            OrchestratorEvent::PlanUpdated { plan } => Some(plan.status),
            _ => None,
        })
        .collect();
    let pos = |s: &str| statuses.iter().position(|x| x == s).unwrap_or_else(|| panic!("{s} in {statuses:?}"));
    assert!(pos("planning") < pos("approved") && pos("approved") < pos("executing"));
    assert!(!e.worker_log().is_empty());
    assert!(outcome.plan.status != "planning");
}

// ---------------------------------------------------------------------------
// Step 2: 作業エージェントへの自動振り分けと実行
// ---------------------------------------------------------------------------

/// s2-c1: claude / codex / agy are chosen from the nature of each step, the
/// reason is stored on the plan step, on the worker run and in the log.
#[test]
fn s2_c1_steps_are_routed_to_claude_codex_agy_with_logged_reasons() {
    let e = E2e::new();
    let store = e.open_store();
    let project = e.project(&store);
    let orch = e.orchestrator(store.clone(), mock_brain(), Arc::new(NullSink));

    let plan = orch.handle_message(&project.id, None, REQUEST).unwrap().plan.unwrap();
    let agents: Vec<_> = plan.steps.iter().map(|s| s.assigned_agent.clone().unwrap()).collect();
    assert_eq!(agents, ["claude", "codex", "agy"]);
    let reasons: Vec<_> = plan.steps.iter().map(|s| s.routing_reason.clone().unwrap()).collect();
    assert!(reasons[0].contains("実装") && reasons[0].contains("claude"), "{}", reasons[0]);
    assert!(reasons[1].contains("テスト") && reasons[1].contains("codex"), "{}", reasons[1]);
    assert!(reasons[2].contains("ドキュメント") && reasons[2].contains("agy"), "{}", reasons[2]);

    let outcome = orch.approve_and_run_plan(&plan.id).unwrap();
    let run_agents: Vec<_> = outcome.worker_runs.iter().map(|r| r.agent.as_str()).collect();
    assert_eq!(run_agents, ["claude", "codex", "agy"]);
    for (run, reason) in outcome.worker_runs.iter().zip(&reasons) {
        assert_eq!(run.routing_reason.as_ref(), Some(reason));
    }
    // Execution log (orchestration events) records the delegation and why.
    let events = store.lock().unwrap().list_events(&plan.id).unwrap();
    let started: Vec<_> = events.iter().filter(|ev| ev.kind == "step_started").collect();
    assert_eq!(started.len(), 3);
    assert!(started[1].summary.contains("codex"));
    assert!(started[1].payload.as_deref().unwrap().contains("routing_reason"));
    // The actual processes that ran were the routed CLIs.
    let workers: Vec<_> = e.worker_prompts().into_iter().map(|(w, _)| w).collect();
    assert_eq!(workers, ["claude", "codex", "agy"]);
}

/// s2-c2: each CLI runner launches a real process in the workdir and returns
/// stdout / stderr / exit code / changed files / duration, and the results
/// are persisted in `worker_runs`.
#[test]
fn s2_c2_cli_runners_return_structured_results_and_persist_them() {
    let e = E2e::new();
    let workers = e.cli_workers();
    let task = |worker: WorkerKind, prompt: &str| WorkerTask {
        worker,
        prompt: prompt.into(),
        workdir: e.root.clone(),
        timeout: Duration::from_secs(20),
    };

    let claude = workers.get(WorkerKind::Claude).unwrap();
    let r = run_worker(claude.as_ref(), &task(WorkerKind::Claude, "## 今回のステップ: Step 1/3「実装」"));
    assert!(r.success);
    assert_eq!(r.exit_code, Some(0));
    assert_eq!(r.worker, WorkerKind::Claude);
    assert!(r.command.contains("--permission-mode acceptEdits"));
    assert!(r.command.contains("--allowedTools Bash"));
    assert_eq!(r.markers.summary.as_deref(), Some("greet.sh と設計メモ docs/design.md を作成"));
    assert_eq!(r.markers.usage_commands, ["./greet.sh Kantoku"]);
    let changed: Vec<_> = r.changed_files.iter().map(|c| (c.path.as_str(), c.change)).collect();
    assert_eq!(changed, [("docs/design.md", FileChange::Added), ("greet.sh", FileChange::Added)]);
    assert!(!r.started_at.is_empty() && !r.finished_at.is_empty());

    let codex = workers.get(WorkerKind::Codex).unwrap();
    let r = run_worker(codex.as_ref(), &task(WorkerKind::Codex, "## 今回のステップ: Step 2/3「テスト」"));
    assert!(r.success);
    assert!(r.command.contains("exec -C"));
    assert_eq!(r.changed_files.len(), 1);
    assert_eq!(r.markers.verify_commands, ["sh tests/test_greet.sh"]);

    let agy = workers.get(WorkerKind::Agy).unwrap();
    let r = run_worker(agy.as_ref(), &task(WorkerKind::Agy, "## 今回のステップ: Step 3/3「README」"));
    assert!(r.success);
    assert!(r.command.contains("--sandbox --dangerously-skip-permissions"));
    assert_eq!(r.changed_files[0].path, "README.md");
    assert_eq!(r.changed_files[0].change, FileChange::Modified);

    // Failure is captured, not raised.
    e.flag("fail_codex_once");
    let r = run_worker(codex.as_ref(), &task(WorkerKind::Codex, "anything"));
    assert!(!r.success);
    assert_eq!(r.exit_code, Some(1));
    assert!(r.stderr.contains("syntax error"));
    assert!(r.changed_files.is_empty());

    // Persisted by the orchestrator during a real run.
    let e2 = E2e::new();
    let store = e2.open_store();
    let project = e2.project(&store);
    let orch = e2.orchestrator(store.clone(), mock_brain(), Arc::new(NullSink));
    let plan = orch.handle_message(&project.id, None, REQUEST).unwrap().plan.unwrap();
    orch.approve_and_run_plan(&plan.id).unwrap();
    let runs = store.lock().unwrap().list_worker_runs(&project.id, Some(&plan.id)).unwrap();
    assert_eq!(runs.len(), 3);
    for run in &runs {
        assert_eq!(run.status, "succeeded");
        assert_eq!(run.exit_code, Some(0));
        assert!(run.stdout.as_deref().unwrap().contains("KANTOKU_SUMMARY"));
        assert!(run.command.is_some() && run.duration_ms.is_some() && run.finished_at.is_some());
        assert_eq!(run.workdir.as_deref(), Some(e2.root.to_string_lossy().as_ref()));
        assert!(!run.changed_files.is_empty());
    }
    assert_eq!(runs[0].changed_files.len(), 2);
}

// ---------------------------------------------------------------------------
// Step 3: コピペ仲介なしの自動継続と全体文脈の保持
// ---------------------------------------------------------------------------

/// s3-c1 + s3-c2: after approval, 3 steps run back-to-back with no human
/// input; every later worker receives the original request, the approved
/// plan and the earlier step summaries; the context survives a restart.
#[test]
fn s3_autonomous_multi_step_run_keeps_persistent_context() {
    let e = E2e::new();
    let store = e.open_store();
    let project = e.project(&store);
    let sink = Arc::new(CollectingSink::new());
    let orch = e.orchestrator(store.clone(), mock_brain(), sink.clone());
    let plan = orch.handle_message(&project.id, None, REQUEST).unwrap().plan.unwrap();

    // One call — no further human message, no copy & paste between steps.
    let outcome = orch.approve_and_run_plan(&plan.id).unwrap();
    assert_eq!(outcome.plan.status, "completed", "{:?}", outcome.failure);
    assert!(outcome.plan.steps.iter().all(|s| s.status == "completed"));
    let user_msgs = store
        .lock()
        .unwrap()
        .list_project_messages(&project.id)
        .unwrap()
        .into_iter()
        .filter(|m| m.role == "user")
        .count();
    assert_eq!(user_msgs, 1, "only the initial request came from the user");

    // Completion detection → next step started automatically, in order.
    let order: Vec<String> = sink
        .events()
        .into_iter()
        .filter_map(|ev| match ev {
            OrchestratorEvent::StepStarted { position, .. } => Some(format!("start{position}")),
            OrchestratorEvent::StepFinished { position, .. } => Some(format!("done{position}")),
            _ => None,
        })
        .collect();
    assert_eq!(order, ["start1", "done1", "start2", "done2", "start3", "done3"]);

    // Context handed over across steps and workers.
    let prompts = e.worker_prompts();
    assert_eq!(prompts.len(), 3);
    for (worker, prompt) in &prompts {
        assert!(prompt.contains(REQUEST), "{worker} prompt lacks the original request");
        assert!(prompt.contains("名前を渡すと挨拶を返す greet CLI"), "{worker} prompt lacks the plan goal");
        assert!(prompt.contains("greet.sh のテスト追加と検証"), "{worker} prompt lacks the plan steps");
    }
    assert!(prompts[1].1.contains("greet.sh と設計メモ docs/design.md を作成"));
    assert!(prompts[2].1.contains("greet.sh と設計メモ docs/design.md を作成"));
    assert!(prompts[2].1.contains("tests/test_greet.sh を追加して検証"));
    assert!(prompts[0].1.contains("まだ完了したステップはありません"));

    // State dump: request, approved plan and per-step summaries.
    let dump_path = orch.context_dump_path(&plan.id);
    let dumped: OverseerContext = serde_json::from_str(&std::fs::read_to_string(&dump_path).unwrap()).unwrap();
    assert_eq!(dumped.original_request, REQUEST);
    assert_eq!(dumped.approved_plan.goal, "名前を渡すと挨拶を返す greet CLI");
    assert_eq!(dumped.approved_plan.steps.len(), 3);
    let summaries: Vec<_> = dumped.step_summaries.iter().map(|s| s.summary.as_str()).collect();
    assert_eq!(
        summaries,
        [
            "greet.sh と設計メモ docs/design.md を作成",
            "tests/test_greet.sh を追加して検証",
            "README.md に使い方を記載"
        ]
    );
    assert_eq!(dumped.step_summaries[0].worker.as_deref(), Some("claude"));
    assert!(dumped.step_summaries[0].changed_files.contains(&"greet.sh".to_string()));

    // Survives a restart: rebuilt from the DB, identical to the dump.
    drop(orch);
    drop(store);
    let store2 = Arc::new(std::sync::Mutex::new(MemoryStore::open(&e.db).unwrap()));
    let orch2 = Orchestrator::new(store2, Arc::new(DeterministicBrain::new()), e.cli_workers(), e.config());
    assert_eq!(orch2.overseer_context(&plan.id).unwrap(), dumped);
}

// ---------------------------------------------------------------------------
// Step 4: Daihon 連携と脇道逸脱時の自動軌道修正
// ---------------------------------------------------------------------------

/// s4-c1: Daihon status (CLI), NEXT_TASK-equivalent stop step and watch are
/// fed into planning, worker instructions and the final report.
#[test]
fn s4_c1_daihon_state_drives_planning_execution_and_watch() {
    let e = E2e::new();
    let store = e.open_store();
    let project = e.project(&store);
    let brain = mock_brain();
    let mut config = e.config();
    config.daihon_watch_after_plan = true;
    let orch = Orchestrator::new(store.clone(), brain.clone(), e.cli_workers(), config);

    let plan = orch.handle_message(&project.id, None, REQUEST).unwrap().plan.unwrap();
    // The planner saw Daihon's current stop.
    let seen = brain.plan_requests.lock().unwrap()[0].daihon.clone().unwrap();
    assert_eq!(seen.scenario_id.as_deref(), Some("greet-cli"));
    assert_eq!(seen.stopped_step, Some(1));
    assert_eq!(seen.failed_check.as_deref(), Some("s1-c1"));
    assert_eq!(seen.source, "cli");
    let plan_msg = store.lock().unwrap().list_project_messages(&project.id).unwrap().last().unwrap().content.clone();
    assert!(plan_msg.contains("Daihon の本筋") && plan_msg.contains("greet-cli"));

    let outcome = orch.approve_and_run_plan(&plan.id).unwrap();
    // Workers are told where the scenario is stopped.
    for (_, prompt) in e.worker_prompts() {
        assert!(prompt.contains("## Daihon の現在地"));
        assert!(prompt.contains("`greet-cli`") && prompt.contains("s1-c1"));
    }
    // Commands issued to daihon: status per cycle, watch at the end.
    let log = e.daihon_log();
    assert!(log.matches("status --json").count() >= 4, "{log}");
    assert!(log.contains("watch --scenario greet-cli"), "{log}");
    let events = store.lock().unwrap().list_events(&plan.id).unwrap();
    assert!(events.iter().filter(|ev| ev.kind == "daihon_snapshot").count() >= 4);
    assert!(events.iter().any(|ev| ev.kind == "daihon_snapshot" && ev.summary.contains("Daihon（cli）")));
    let report = outcome.report.unwrap();
    assert!(report.daihon_watch.as_deref().unwrap().contains("greet-cli: failed → passed"));
    assert!(report.markdown.contains("Daihon 見張り"));
}

/// When `daihon watch` stops on a failing `[auto]` check, the orchestrator
/// automatically appends a fix step, runs it, re-verifies and re-runs
/// `daihon watch` until it passes (no human prompt needed).
#[test]
fn s4_daihon_watch_failure_triggers_autonomous_fix_and_rewatch() {
    let e = E2e::new();
    e.flag("daihon_fail_once");
    let store = e.open_store();
    let project = e.project(&store);
    let mut config = e.config();
    config.daihon_watch_after_plan = true;
    config.max_daihon_fix_rounds = 2;
    let orch = Orchestrator::new(store.clone(), mock_brain(), e.cli_workers(), config);

    let plan = orch.handle_message(&project.id, None, REQUEST).unwrap().plan.unwrap();
    let outcome = orch.approve_and_run_plan(&plan.id).unwrap();

    assert_eq!(outcome.plan.status, "completed", "{:?}", outcome.failure);
    assert_eq!(outcome.plan.steps.len(), 4, "3 planned steps + 1 auto Daihon fix step");
    let fix_step = &outcome.plan.steps[3];
    assert!(fix_step.title.contains("Daihon 停止箇所の解消"), "{}", fix_step.title);
    assert!(fix_step.title.contains("s1-c1"), "{}", fix_step.title);
    assert_eq!(fix_step.assigned_agent.as_deref(), Some("claude"));

    let log = e.daihon_log();
    assert_eq!(log.matches("watch --scenario greet-cli").count(), 2, "{log}");
    let report = outcome.report.unwrap();
    assert!(
        report.daihon_watch.as_deref().unwrap().contains("greet-cli: failed → passed"),
        "{:?}",
        report.daihon_watch
    );
}

/// s4-c2: an off-track change that also raises a Daihon `[DRIFT]` warning is
/// detected, a course correction is issued automatically, and the next cycle
/// returns to the main line. The chat only gets a concise summary.
#[test]
fn s4_c2_off_track_drift_is_detected_and_corrected_next_cycle() {
    let e = E2e::new();
    e.flag("side_quest_codex_once");
    let store = e.open_store();
    let project = e.project(&store);
    let sink = Arc::new(CollectingSink::new());
    let orch = e.orchestrator(store.clone(), mock_brain(), sink.clone());
    let plan = orch.handle_message(&project.id, None, REQUEST).unwrap().plan.unwrap();
    let outcome = orch.approve_and_run_plan(&plan.id).unwrap();

    assert_eq!(outcome.plan.status, "completed", "{:?}", outcome.failure);
    assert_eq!(outcome.corrections.len(), 1);
    let cc = &outcome.corrections[0];
    assert_eq!(cc.step_position, 2);
    let kinds: Vec<_> = cc.deviations.iter().map(|d| d.kind).collect();
    assert!(kinds.contains(&DeviationKind::OffTrackChanges), "{kinds:?}");
    assert!(kinds.contains(&DeviationKind::DaihonDrift), "{kinds:?}");
    assert_eq!(cc.offending_files, ["unrelated/side_quest.txt"]);
    assert!(cc.instruction.contains("【軌道修正】"));
    assert!(cc.instruction.contains("unrelated/side_quest.txt"));
    assert!(cc.instruction.contains("tests/**"));

    // Next cycle: same step re-run with the correction, and it is fixed.
    let prompts = e.worker_prompts();
    let codex: Vec<_> = prompts.iter().filter(|(w, _)| w == "codex").collect();
    assert_eq!(codex.len(), 2);
    assert!(!codex[0].1.contains("## 軌道修正"));
    assert!(codex[1].1.contains("## 軌道修正（必ず従うこと）"));
    assert!(codex[1].1.contains("unrelated/side_quest.txt"));
    assert!(!e.root.join("unrelated").exists(), "side quest reverted");
    let step2 = &outcome.plan.steps[1];
    assert_eq!((step2.status.as_str(), step2.attempts), ("completed", 2));
    assert_eq!(outcome.worker_runs.len(), 4);
    assert!(e.root.join("tests/test_greet.sh").exists());

    // Chat: one concise correction notice, no raw worker logs.
    let msgs = store.lock().unwrap().list_project_messages(&project.id).unwrap();
    let notices: Vec<_> = msgs.iter().filter(|m| m.kind == "course_correction").collect();
    assert_eq!(notices.len(), 1);
    assert!(notices[0].content.contains("軌道修正") && notices[0].content.contains("Step 2"));
    assert!(notices[0].content.chars().count() < 200, "{}", notices[0].content);
    assert!(msgs.iter().all(|m| !m.content.contains("raw log line")));
    assert!(sink
        .events()
        .iter()
        .any(|ev| matches!(ev, OrchestratorEvent::CourseCorrectionIssued { .. })));
    assert_eq!(outcome.report.unwrap().course_corrections.len(), 1);
}

/// s4-c2 (error stall): a worker that exits non-zero is detected, the retry
/// is routed to another worker (failure recovery) with a correction, and the
/// plan still completes.
#[test]
fn s4_c2_worker_failure_is_recovered_by_rerouting() {
    let e = E2e::new();
    e.flag("fail_claude_once");
    let store = e.open_store();
    let project = e.project(&store);
    let orch = e.orchestrator(store.clone(), mock_brain(), Arc::new(NullSink));
    let plan = orch.handle_message(&project.id, None, REQUEST).unwrap().plan.unwrap();
    let outcome = orch.approve_and_run_plan(&plan.id).unwrap();

    assert_eq!(outcome.plan.status, "completed", "{:?}", outcome.failure);
    let cc = &outcome.corrections[0];
    assert_eq!(cc.deviations[0].kind, DeviationKind::WorkerFailed);
    assert!(cc.deviations[0].detail.contains("syntax error"));
    assert!(cc.instruction.contains("exit 0"));
    let runs = &outcome.worker_runs;
    assert_eq!((runs[0].agent.as_str(), runs[0].exit_code), ("claude", Some(1)));
    assert_eq!(runs[1].agent, "codex");
    assert!(runs[1].routing_reason.as_deref().unwrap().contains("失敗リカバリ"));
    assert_eq!(runs[1].attempt, 2);
    assert!(e.root.join("greet.sh").exists());
}

/// A worker that keeps failing beyond the correction budget stops the plan
/// and reports it, instead of looping forever.
#[test]
fn persistent_failure_stops_after_correction_budget() {
    let e = E2e::new();
    let store = e.open_store();
    let project = e.project(&store);
    let mut config = e.config();
    config.max_course_corrections = 1;
    // Every launch fails: both claude and the fallback codex binary are missing.
    let workers = kantoku_lib::workers::WorkerSet::new()
        .with(kantoku_lib::workers::ClaudeWorkerRunner::new("/nonexistent/claude"))
        .with(kantoku_lib::workers::CodexWorkerRunner::new("/nonexistent/codex"))
        .with(kantoku_lib::workers::AgyWorkerRunner::new("/nonexistent/agy"));
    let orch = Orchestrator::new(store.clone(), mock_brain(), workers, config);
    let plan = orch.handle_message(&project.id, None, REQUEST).unwrap().plan.unwrap();
    let outcome = orch.approve_and_run_plan(&plan.id).unwrap();
    assert_eq!(outcome.plan.status, "failed");
    assert!(outcome.failure.unwrap().contains("Step 1"));
    assert_eq!(outcome.worker_runs.len(), 2);
    let last = store.lock().unwrap().list_project_messages(&project.id).unwrap().pop().unwrap();
    assert!(last.content.contains("自律実行を停止しました"));
}

// ---------------------------------------------------------------------------
// Step 5: 成果物の完成検証と使い方を含む完了報告
// ---------------------------------------------------------------------------

/// s5-c1 + s5-c2: after all steps the deliverable is verified with real
/// commands and the report (overview, verified build / run commands, usage
/// steps, step summary) only lists commands that really work — re-running
/// them from the report succeeds.
#[test]
fn s5_final_report_lists_only_verified_commands_that_really_work() {
    let e = E2e::new();
    let store = e.open_store();
    let project = e.project(&store);
    let sink = Arc::new(CollectingSink::new());
    let orch = e.orchestrator(store.clone(), mock_brain(), sink.clone());
    let plan = orch.handle_message(&project.id, None, REQUEST).unwrap().plan.unwrap();
    let outcome = orch.approve_and_run_plan(&plan.id).unwrap();
    let report = outcome.report.expect("final report");

    assert_eq!(report.status, "verified");
    let cmds: Vec<_> = report.verified_commands.iter().map(|v| v.command.as_str()).collect();
    assert_eq!(cmds, ["sh tests/test_greet.sh", "./greet.sh Kantoku"]);
    assert!(report.verified_commands.iter().all(|v| v.success && v.exit_code == Some(0)));
    assert!(report.failed_commands.is_empty());
    assert_eq!(report.usage_commands, ["./greet.sh Kantoku"]);
    assert!(report.overview.contains(REQUEST));
    assert!(report.usage_steps.iter().any(|s| s.contains("./greet.sh Kantoku")));
    assert!(report.usage_steps.iter().any(|s| s.contains(&*e.root.to_string_lossy())));
    assert_eq!(report.steps.len(), 3);
    assert_eq!(report.steps[1].worker.as_deref(), Some("codex"));
    for section in ["成果物の概要", "実行確認済みのビルド／起動コマンド", "使い方", "実行したステップ"] {
        assert!(report.markdown.contains(section), "missing {section}");
    }
    assert!(report.markdown.contains("`./greet.sh Kantoku`"));

    // Saved as the overseer's chat message and in plan details.
    let last = store.lock().unwrap().list_project_messages(&project.id).unwrap().pop().unwrap();
    assert_eq!((last.kind.as_str(), last.content.as_str()), ("report", report.markdown.as_str()));
    assert!(sink.events().iter().any(|ev| matches!(ev, OrchestratorEvent::PlanCompleted { .. })));

    // s5-c2: the commands in the report really work on the generated files.
    let workdir = std::path::PathBuf::from(report.workdir.as_deref().unwrap());
    for v in &report.verified_commands {
        let out = run_shell(&v.command, &workdir, Duration::from_secs(10)).unwrap();
        assert_eq!(out.exit_code, Some(0), "{} failed: {}", v.command, out.stderr);
    }
    let usage = run_shell(&report.usage_commands[0], &workdir, Duration::from_secs(10)).unwrap();
    assert_eq!(usage.stdout.trim(), "Hello, Kantoku!");
    let readme = std::fs::read_to_string(workdir.join("README.md")).unwrap();
    assert!(readme.contains("./greet.sh"));
}

/// s5-c1: a verification failure is not reported as success — a fix step is
/// delegated automatically and the report is produced after re-verifying.
#[test]
fn s5_failed_verification_triggers_fix_round_before_reporting() {
    let e = E2e::new();
    e.flag("break_greet_agy_once");
    let store = e.open_store();
    let project = e.project(&store);
    let orch = e.orchestrator(store.clone(), mock_brain(), Arc::new(NullSink));
    let plan = orch.handle_message(&project.id, None, REQUEST).unwrap().plan.unwrap();
    let outcome = orch.approve_and_run_plan(&plan.id).unwrap();

    assert_eq!(outcome.plan.steps.len(), 4);
    let fix = &outcome.plan.steps[3];
    assert_eq!(fix.title, "検証失敗の修正");
    assert_eq!(fix.assigned_agent.as_deref(), Some("codex"));
    assert!(fix.instructions.as_deref().unwrap().contains("sh tests/test_greet.sh"));
    let report = outcome.report.unwrap();
    assert_eq!(report.status, "verified");
    assert_eq!(outcome.plan.status, "completed");
    let events = store.lock().unwrap().list_events(&plan.id).unwrap();
    let verifs: Vec<_> = events.iter().filter(|ev| ev.kind == "verification").map(|ev| ev.summary.clone()).collect();
    assert_eq!(verifs.len(), 2);
    assert!(verifs[0].contains("0/2") || verifs[0].contains("1/2"), "{verifs:?}");
    assert!(verifs[1].contains("2/2"));
}

/// Worker-declared commands are untrusted: injection attempts are never run
/// on the host and are reported as skipped.
#[test]
fn s5_untrusted_worker_commands_are_not_executed() {
    let e = E2e::new();
    e.flag("evil_verify_codex_once");
    let store = e.open_store();
    let project = e.project(&store);
    let orch = e.orchestrator(store.clone(), mock_brain(), Arc::new(NullSink));
    let plan = orch.handle_message(&project.id, None, REQUEST).unwrap().plan.unwrap();
    let report = orch.approve_and_run_plan(&plan.id).unwrap().report.unwrap();
    assert!(!e.bin.join("pwned").exists(), "injected command must not run");
    assert_eq!(report.skipped_commands.len(), 2, "{:?}", report.skipped_commands);
    assert!(report.verified_commands.iter().all(|v| !v.command.contains("pwned") && !v.command.contains("/bin/sh")));
    assert_eq!(report.status, "verified");
    assert!(report.markdown.contains("安全確認のため自動実行していません"));
}

/// s5-c1/s5-c2: a usage example whose program is produced by the build
/// (`./greet`) is verified after the build runs and appears in the usage
/// steps of the report.
#[test]
fn s5_built_artifact_usage_is_verified_after_build_and_reported() {
    use kantoku_lib::workers::{MockResponse, MockWorkerRunner, WorkerSet};
    let e = E2e::new();
    let store = e.open_store();
    let project = e.project(&store);
    let mut plan_draft = greet_plan();
    plan_draft.steps[0].expected_paths.push("build.sh".into());
    plan_draft.verification_commands = vec!["sh build.sh".into()];
    plan_draft.usage_commands = vec!["./greet Kantoku".into()];
    let ok = |path: &'static str, content: &'static str| {
        move |_t: &WorkerTask, _i: usize| MockResponse {
            stdout: format!("KANTOKU_SUMMARY: wrote {path}"),
            writes: vec![(path.to_string(), content.to_string())],
            ..Default::default()
        }
    };
    let workers = WorkerSet::new()
        .with(MockWorkerRunner::new(
            WorkerKind::Claude,
            ok("build.sh", "printf '#!/bin/sh\\necho \"Hello, $1!\"\\n' > greet && chmod +x greet\n"),
        ))
        .with(MockWorkerRunner::new(WorkerKind::Codex, ok("tests/t.sh", "exit 0\n")))
        .with(MockWorkerRunner::new(WorkerKind::Agy, ok("README.md", "# greet\n./greet <name>\n")));
    let orch = Orchestrator::new(store, Arc::new(MockOverseerBrain::with_plan(plan_draft)), workers, e.config());
    let plan = orch.handle_message(&project.id, None, REQUEST).unwrap().plan.unwrap();
    assert!(plan.steps.iter().all(|s| s.status == "pending"));
    let report = orch.approve_and_run_plan(&plan.id).unwrap().report.unwrap();
    assert!(!e.root.join("greet").exists() || report.status == "verified");
    assert_eq!(report.status, "verified", "{}", report.markdown);
    let cmds: Vec<_> = report.verified_commands.iter().map(|v| v.command.as_str()).collect();
    assert_eq!(cmds, ["sh build.sh", "./greet Kantoku"]);
    assert_eq!(report.usage_commands, ["./greet Kantoku"]);
    assert!(report.usage_steps.iter().any(|s| s.contains("./greet Kantoku")));
    assert!(report.skipped_commands.is_empty());
    let out = run_shell("./greet Kantoku", &e.root, Duration::from_secs(5)).unwrap();
    assert_eq!(out.stdout.trim(), "Hello, Kantoku!");
}

/// The in-process mock runner walks the same orchestration path (fast,
/// deterministic variant used for unit-level checks).
#[test]
fn in_memory_mock_workers_drive_the_same_flow() {
    use kantoku_lib::workers::{MockResponse, MockWorkerRunner, WorkerSet};
    let e = E2e::new();
    let store = e.open_store();
    let project = e.project(&store);
    let mk = |kind: WorkerKind, path: &'static str| {
        MockWorkerRunner::new(kind, move |_t, _i| MockResponse {
            stdout: format!("KANTOKU_SUMMARY: wrote {path}"),
            writes: vec![(path.to_string(), "x\n".to_string())],
            ..Default::default()
        })
    };
    let workers = WorkerSet::new()
        .with(mk(WorkerKind::Claude, "greet.sh"))
        .with(mk(WorkerKind::Codex, "tests/t.sh"))
        .with(mk(WorkerKind::Agy, "README.md"));
    let orch = Orchestrator::new(store.clone(), mock_brain(), workers, e.config());
    let plan = orch.handle_message(&project.id, None, REQUEST).unwrap().plan.unwrap();
    let outcome = orch.approve_and_run_plan(&plan.id).unwrap();
    assert_eq!(outcome.plan.status, "completed");
    assert_eq!(outcome.report.unwrap().status, "unverified");
    let brain: Arc<dyn OverseerBrain> = Arc::new(DeterministicBrain::new());
    assert_eq!(brain.name(), "deterministic");
}

#[allow(dead_code)]
fn _assert_runner_object_safe(_: &dyn WorkerRunner) {}

// ---------------------------------------------------------------------------
// Behind-the-scenes runtime log (chat "実行ログ" drawer)
// ---------------------------------------------------------------------------

/// A chat message and an autonomous run through `AppState` record runtime
/// log lines in the ring buffer and emit them as `RuntimeLog` events, and
/// `clear_runtime_logs` empties the buffer.
#[test]
fn runtime_log_records_and_emits_orchestrator_worker_and_daihon_activity() {
    let e = E2e::new();
    let state = AppState::new(MemoryStore::open(&e.db).unwrap(), &e.state_dir)
        .with_overrides(Some(mock_brain()), Some(e.cli_workers()));
    let project = state
        .create_project("greet", Some(&e.root.to_string_lossy()), None)
        .unwrap();
    let sink = Arc::new(CollectingSink::new());
    let resp = state.send_message(&project.id, None, REQUEST, sink.clone()).unwrap();
    let plan = resp.plan.unwrap();

    let logs = state.get_runtime_logs();
    assert!(logs[0].message.starts_with("メッセージ受信: 開発の要望（プラン作成）"), "{logs:?}");
    assert!(logs.iter().any(|l| l.source == "orchestrator" && l.message.starts_with("応答完了")));
    let emitted: Vec<_> = sink
        .events()
        .into_iter()
        .filter_map(|ev| match ev {
            OrchestratorEvent::RuntimeLog { entry } => Some(entry),
            _ => None,
        })
        .collect();
    assert_eq!(emitted.len(), logs.len(), "every entry is pushed to the UI too");
    let json = serde_json::to_value(OrchestratorEvent::RuntimeLog { entry: logs[0].clone() }).unwrap();
    assert_eq!(json["type"], "runtime_log");
    assert_eq!(json["entry"]["level"], "info");

    state.approve_plan(&plan.id, false, sink.clone()).unwrap();
    let outcome = state.run_plan_blocking(&plan.id, sink.clone()).unwrap();
    assert_eq!(outcome.plan.status, "completed", "{:?}", outcome.failure);
    let logs = state.get_runtime_logs();
    let msgs: Vec<&str> = logs.iter().map(|l| l.message.as_str()).collect();
    assert!(msgs.iter().any(|m| m.starts_with("作業エージェント agy 起動: Step 1/3")), "{msgs:?}");
    assert!(msgs.iter().any(|m| m.starts_with("作業エージェント codex 完了: exit Some(0)")), "{msgs:?}");
    assert!(logs.iter().any(|l| l.source == "daihon" && l.message.starts_with("daihon: 状態取得完了")));
    assert!(logs.iter().any(|l| l.source == "verify" && l.message.starts_with("検証コマンドを")));
    assert!(logs.len() <= kantoku_lib::runtime_log::RUNTIME_LOG_CAPACITY);

    state.clear_runtime_logs();
    assert!(state.get_runtime_logs().is_empty());
}

#[test]
fn post_completion_fix_request_and_chat_proposal_confirmation_create_and_start_plans() {
    let e = E2e::new();
    let store = e.open_store();
    let project = e.project(&store);

    // 1. Complete an initial plan so `pending_plan` is None (project already "finished").
    let orch = Orchestrator::new(store.clone(), mock_brain(), e.cli_workers(), e.config());
    let first = orch.handle_message(&project.id, None, REQUEST).unwrap();
    let first_plan = first.plan.unwrap();
    let outcome = orch.approve_and_run_plan(&first_plan.id).unwrap();
    assert_eq!(outcome.plan.status, "completed");

    // 2. User reports a bug after completion with "修正お願いできますか？" → must create a real Plan!
    let fix_resp = orch
        .handle_message(
            &project.id,
            Some(&first.session_id),
            "LC_ALL がないと文字化けしました。こんなでした修正お願いできますか？",
        )
        .unwrap();
    assert_eq!(fix_resp.intent, Intent::DevRequest);
    let fix_plan = fix_resp.plan.expect("post-completion fix request must create a Plan");
    assert_eq!(fix_plan.status, "planning");
    assert_ne!(fix_plan.id, first_plan.id);

    // Approving with hiragana "すすめて" must approve the plan.
    let approve_resp = orch
        .handle_message(&project.id, Some(&first.session_id), "すすめて")
        .unwrap();
    assert_eq!(approve_resp.intent, Intent::ApprovePlan);
    assert_eq!(approve_resp.plan.unwrap().status, "approved");

    // 3. Even when NO plan is pending and the overseer previously proposed a fix in plain chat,
    //    replying "はい、お願いします" must auto-create AND approve a real Plan carrying the proposal context.
    let s2 = store.lock().unwrap().start_session(&project.id, Some("診断チャット")).unwrap();
    store
        .lock()
        .unwrap()
        .append_message_kind(&s2.id, "user", "chat", "pbpaste が文字化けしています")
        .unwrap();
    store
        .lock()
        .unwrap()
        .append_message_kind(
            &s2.id,
            "assistant",
            "chat",
            "原因は clipboard.rs:54 です。修正のプラン: LC_ALL=en_US.UTF-8 を付与します。このプランでよければ「進めて」とお伝えください。",
        )
        .unwrap();

    // Mark the previous plan completed so pending_plan is None again.
    store.lock().unwrap().set_plan_status(&fix_plan.id, "completed").unwrap();

    let promoted = orch
        .handle_message(&project.id, Some(&s2.id), "はい、お願いします")
        .unwrap();
    assert_eq!(promoted.intent, Intent::ApprovePlan);
    let auto_plan = promoted.plan.expect("chat proposal confirmation must materialize and approve a Plan");
    assert_eq!(auto_plan.status, "approved");
    assert!(
        auto_plan.request.as_deref().unwrap_or("").contains("clipboard.rs:54"),
        "full chat proposal should be preserved in plan request: {:?}",
        auto_plan.request
    );

    // 4. Chat escape-hatch directive (`KANTOKU_CREATE_PLAN:`) must materialize a real Plan.
    store.lock().unwrap().set_plan_status(&auto_plan.id, "completed").unwrap();
    let directive_brain = Arc::new(
        MockOverseerBrain::with_plan(common::e2e::greet_plan())
            .with_chat_reply("原因を確認しました。\nKANTOKU_CREATE_PLAN: clipboard.rs に LC_ALL を追加する"),
    );
    let orch2 = Orchestrator::new(store.clone(), directive_brain, e.cli_workers(), e.config());
    let s3 = store.lock().unwrap().start_session(&project.id, Some("雑談からのプラン化")).unwrap();
    let chat_promoted = orch2
        .handle_message(&project.id, Some(&s3.id), "pbpaste の件、さっきの案で行こうかな")
        .unwrap();
    assert_eq!(chat_promoted.intent, Intent::DevRequest);
    let directive_plan = chat_promoted.plan.expect("KANTOKU_CREATE_PLAN directive must create a Plan");
    assert_eq!(directive_plan.status, "planning");
    assert!(!chat_promoted.reply.content.contains("KANTOKU_CREATE_PLAN:"));
}

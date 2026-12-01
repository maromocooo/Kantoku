//! End-to-end tests for the experimental parallel-parts workflow:
//! 1. Scenario decomposition into parts (unbounded count) + isolated git
//!    worktrees + real concurrent worker execution capped by
//!    `max_parallel_workers` + per-part unit verification + sequential merge +
//!    integrated scenario test (`daihon watch`).
//! 2. Optional per-part human checkpoint (`require_part_approval = true`):
//!    reviewing diff, requesting revision on one part while approving another
//!    peer part without blocking independent progress.
//! 3. Pre-approval `update_plan_options` toggling strategy, concurrency, and
//!    checkpoint flags.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::e2e::E2e;
use common::write_script;
use kantoku_core::app_state::AppState;
use kantoku_core::llm::{MockOverseerBrain, PlanDraft, StepDraft};
use kantoku_core::memory::MemoryStore;
use kantoku_core::orchestrator::{
    CollectingSink, ExecutionStrategy, NullSink, Orchestrator, OrchestratorEvent, PartDecisionSignal, PartStatus,
    PlanDetails,
};
use kantoku_core::workers::{
    AgyWorkerRunner, ClaudeWorkerRunner, CodexWorkerRunner, TaskKind, WorkerKind, WorkerSet,
};

fn parts_worker_script(bin: &std::path::Path, log: &std::path::Path) -> String {
    format!(
        r##"BIN='{bin}'
LOG='{log}'
for a in "$@"; do last="$a"; done
prompt="${{last#--print=}}"
echo "START $(date +%s%N 2>/dev/null || date +%s) cwd=$PWD" >> "$LOG"
case "$prompt" in
  *"- タイトル: 共通基盤"*)
    mkdir -p src tests
    echo "BASE_VERSION=1" > src/base.env
    echo "KANTOKU_SUMMARY: 共通基盤 src/base.env を作成"
    ;;
  *"- タイトル: Alpha パーツ"*)
    sleep 0.25
    mkdir -p src tests
    if echo "$prompt" | grep -q "greeting をこんにちはにして"; then
      printf '#!/bin/sh\necho "こんにちは Alpha"\n' > src/alpha.sh
    else
      printf '#!/bin/sh\necho "Hello Alpha"\n' > src/alpha.sh
    fi
    chmod +x src/alpha.sh
    cat > tests/test_alpha.sh <<'EOS'
#!/bin/sh
[ -x src/alpha.sh ] && src/alpha.sh | grep -q "Alpha"
EOS
    echo "KANTOKU_SUMMARY: part-alpha の実装と単体テストを作成"
    echo "KANTOKU_VERIFY: sh tests/test_alpha.sh"
    ;;
  *"- タイトル: Beta パーツ"*)
    sleep 0.25
    mkdir -p src tests
    printf '#!/bin/sh\necho "Hello Beta"\n' > src/beta.sh
    chmod +x src/beta.sh
    cat > tests/test_beta.sh <<'EOS'
#!/bin/sh
[ -x src/beta.sh ] && src/beta.sh | grep -q "Beta"
EOS
    echo "KANTOKU_SUMMARY: part-beta の実装と単体テストを作成"
    echo "KANTOKU_VERIFY: sh tests/test_beta.sh"
    ;;
  *"- タイトル: 全パーツ結合"*)
    # Verify both upstream merged parts exist inside this Wave-2 worktree!
    [ -f src/alpha.sh ] || {{ echo "missing src/alpha.sh" >&2; exit 1; }}
    [ -f src/beta.sh ] || {{ echo "missing src/beta.sh" >&2; exit 1; }}
    cat > greet.sh <<'EOS'
#!/bin/sh
echo "Hello, ${{1:-world}}!"
EOS
    chmod +x greet.sh
    cat > tests/test_all.sh <<'EOS'
#!/bin/sh
./src/alpha.sh >/dev/null && ./src/beta.sh >/dev/null && [ "$(./greet.sh Kantoku)" = "Hello, Kantoku!" ]
EOS
    echo "KANTOKU_SUMMARY: 全パーツを結合し greet.sh と統合テストを作成"
    echo "KANTOKU_VERIFY: sh tests/test_all.sh"
    echo "KANTOKU_USAGE: ./greet.sh Kantoku"
    ;;
esac
echo "END $(date +%s%N 2>/dev/null || date +%s) cwd=$PWD" >> "$LOG"
exit 0
"##,
        bin = bin.display(),
        log = log.display()
    )
}

fn parallel_draft() -> PlanDraft {
    PlanDraft {
        goal: "4 パーツ並列開発デモ".into(),
        summary: "Wave 0 → Wave 1 並列 (alpha/beta) → Wave 2 統合".into(),
        approach: "### パーツ分割\n\n- 基盤 → 並列モジュール → 統合".into(),
        steps: vec![
            StepDraft {
                title: "共通基盤".into(),
                kind: Some(TaskKind::Design),
                instructions: "共通設定を作成する".into(),
                expected_paths: vec!["src/base.env".into()],
                recommended_worker: Some(WorkerKind::Claude),
                part_key: Some("base".into()),
                depends_on: vec![],
                capability_ids: vec![],
                acceptance_criteria: vec!["src/base.env が存在する".into()],
                verification_commands: vec!["test -f src/base.env".into()],
            },
            StepDraft {
                title: "Alpha パーツ".into(),
                kind: Some(TaskKind::Implement),
                instructions: "Alpha を実装して単体テストを通す".into(),
                expected_paths: vec!["src/alpha.sh".into(), "tests/test_alpha.sh".into()],
                recommended_worker: Some(WorkerKind::Claude),
                part_key: Some("part-alpha".into()),
                depends_on: vec!["base".into()],
                capability_ids: vec![],
                acceptance_criteria: vec!["src/alpha.sh が Alpha を出力する".into()],
                verification_commands: vec!["sh tests/test_alpha.sh".into()],
            },
            StepDraft {
                title: "Beta パーツ".into(),
                kind: Some(TaskKind::Implement),
                instructions: "Beta を実装して単体テストを通す".into(),
                expected_paths: vec!["src/beta.sh".into(), "tests/test_beta.sh".into()],
                recommended_worker: Some(WorkerKind::Codex),
                part_key: Some("part-beta".into()),
                depends_on: vec!["base".into()],
                capability_ids: vec![],
                acceptance_criteria: vec!["src/beta.sh が Beta を出力する".into()],
                verification_commands: vec!["sh tests/test_beta.sh".into()],
            },
            StepDraft {
                title: "全パーツ結合".into(),
                kind: Some(TaskKind::Test),
                instructions: "Alpha と Beta を結合して統合テストを通す".into(),
                expected_paths: vec!["greet.sh".into(), "tests/test_all.sh".into()],
                recommended_worker: Some(WorkerKind::Codex),
                part_key: Some("part-integrate".into()),
                depends_on: vec!["part-alpha".into(), "part-beta".into()],
                capability_ids: vec![],
                acceptance_criteria: vec!["全パーツ結合後のテストが通る".into()],
                verification_commands: vec!["sh tests/test_all.sh".into()],
            },
        ],
        verification_commands: vec!["sh tests/test_all.sh".into()],
        usage_commands: vec!["./greet.sh Kantoku".into()],
        command_purposes: Default::default(),
        deliverable: Some("4 パーツ統合済み greet CLI".into()),
        memory_references: vec![],
        assumptions: vec![],
        capabilities: vec![],
    }
}

fn custom_workers(e: &E2e) -> WorkerSet {
    let script = parts_worker_script(&e.bin, &e.log);
    for w in ["claude", "codex", "agy"] {
        write_script(&e.bin.join(w), &script);
    }
    WorkerSet::new()
        .with(ClaudeWorkerRunner::new(e.bin.join("claude").to_string_lossy()))
        .with(CodexWorkerRunner::new(e.bin.join("codex").to_string_lossy()))
        .with(AgyWorkerRunner::new(e.bin.join("agy").to_string_lossy()))
}

#[test]
fn parallel_parts_isolates_in_worktrees_merges_waves_and_runs_daihon_watch() {
    let e = E2e::new();
    let store = e.open_store();
    let project = e.project(&store);
    let sink = Arc::new(CollectingSink::new());
    let mut cfg = e.config();
    cfg.parallel_parts_mode = true;
    cfg.max_parallel_workers = 2;
    cfg.require_part_approval = false;
    cfg.daihon_watch_after_plan = true;

    let orch = Orchestrator::new(
        store.clone(),
        Arc::new(MockOverseerBrain::with_plan(parallel_draft())),
        custom_workers(&e),
        cfg,
    )
    .with_sink(sink.clone())
    .with_watch_runner(e.watch_runner());

    let plan = orch
        .handle_message(&project.id, None, "パーツ並列で作って欲しい")
        .unwrap()
        .plan
        .unwrap();
    let details = PlanDetails::from_plan(&plan);
    assert_eq!(details.execution_strategy, ExecutionStrategy::ParallelParts);
    assert_eq!(details.max_parallel_workers, 2);
    assert_eq!(details.parts.len(), 4);
    assert_eq!(
        details.parts.iter().map(|p| (p.part_key.as_str(), p.wave)).collect::<Vec<_>>(),
        [("base", 0), ("part-alpha", 1), ("part-beta", 1), ("part-integrate", 2)]
    );

    let outcome = orch.approve_and_run_plan(&plan.id).unwrap();
    assert_eq!(outcome.plan.status, "completed", "{:?}", outcome.failure);

    let final_details = PlanDetails::from_plan(&outcome.plan);
    assert!(final_details.parts.iter().all(|p| p.status == PartStatus::Merged));
    assert!(final_details.parts.iter().all(|p| p.worktree_path.is_none()));

    // All merged files exist in main repo, and temporary worktrees were cleaned up.
    assert!(e.root.join("src/base.env").is_file());
    assert!(e.root.join("src/alpha.sh").is_file());
    assert!(e.root.join("src/beta.sh").is_file());
    assert!(e.root.join("greet.sh").is_file());
    assert!(
        !e.root.join(".kantoku/worktrees").exists()
            || std::fs::read_dir(e.root.join(".kantoku/worktrees")).unwrap().count() == 0
    );

    // Per-part verification ran inside each worktree, and final scenario watch ran at the end.
    assert!(final_details
        .parts
        .iter()
        .find(|p| p.part_key == "part-alpha")
        .unwrap()
        .verification_results
        .iter()
        .any(|r| r.command == "sh tests/test_alpha.sh" && r.success));
    let report = outcome.report.unwrap();
    assert_eq!(report.status, "verified");
    assert!(report.daihon_watch.as_deref().unwrap().contains("greet-cli: failed → passed"));
    assert!(sink
        .events()
        .iter()
        .any(|ev| matches!(ev, OrchestratorEvent::PartUpdated { .. })));
}

#[test]
fn parallel_parts_human_checkpoint_supports_revision_feedback_and_approval() {
    let e = E2e::new();
    let store = e.open_store();
    let project = e.project(&store);
    let signal = Arc::new(PartDecisionSignal::new());

    // Two independent Wave-0 parts so both enter review_pending concurrently.
    let mut draft = parallel_draft();
    draft.steps = draft
        .steps
        .into_iter()
        .filter(|s| matches!(s.part_key.as_deref(), Some("part-alpha") | Some("part-beta")))
        .map(|mut s| {
            s.depends_on.clear();
            s
        })
        .collect();
    draft.verification_commands = vec!["sh tests/test_alpha.sh".into(), "sh tests/test_beta.sh".into()];
    draft.usage_commands = vec![];

    let mut cfg = e.config();
    cfg.parallel_parts_mode = true;
    cfg.max_parallel_workers = 2;
    cfg.require_part_approval = true;

    let workers = custom_workers(&e);
    let orch = Arc::new(
        Orchestrator::new(
            store.clone(),
            Arc::new(MockOverseerBrain::with_plan(draft)),
            workers,
            cfg,
        )
        .with_part_signal(signal.clone()),
    );

    let plan = orch
        .handle_message(&project.id, None, "確認付きパーツ並列で作って欲しい")
        .unwrap()
        .plan
        .unwrap();
    orch.approve_plan(&plan.id).unwrap();

    let orch_bg = orch.clone();
    let plan_id = plan.id.clone();
    let handle = std::thread::spawn(move || orch_bg.run_plan(&plan_id));

    // Wait until both independent parts reach `review_pending`.
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let p = store.lock().unwrap().get_plan(&plan.id).unwrap();
        let d = PlanDetails::from_plan(&p);
        let alpha_rev = d.parts.iter().any(|x| x.part_key == "part-alpha" && x.status == PartStatus::ReviewPending);
        let beta_rev = d.parts.iter().any(|x| x.part_key == "part-beta" && x.status == PartStatus::ReviewPending);
        if alpha_rev && beta_rev {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for review_pending: {:?}", d.parts);
        std::thread::sleep(Duration::from_millis(50));
    }

    // Diff preview is available from the live worktree before merging.
    let diff = orch.get_part_diff(&plan.id, "part-alpha").unwrap();
    assert!(diff.contains("src/alpha.sh"), "diff should preview new file: {diff}");

    // Approve part-beta right away while requesting revision on part-alpha!
    orch.approve_part(&plan.id, "part-beta").unwrap();
    orch.request_part_revision(&plan.id, "part-alpha", "greeting をこんにちはにして")
        .unwrap();

    // Wait for part-beta to merge AND part-alpha to finish revising and re-enter review_pending (attempt >= 2).
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let p = store.lock().unwrap().get_plan(&plan.id).unwrap();
        let d = PlanDetails::from_plan(&p);
        let beta_merged = d.parts.iter().any(|x| x.part_key == "part-beta" && x.status == PartStatus::Merged);
        let alpha_revised = d
            .parts
            .iter()
            .any(|x| x.part_key == "part-alpha" && x.status == PartStatus::ReviewPending && x.attempts >= 2);
        if beta_merged && alpha_revised {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for revision/merge: {:?}", d.parts);
        std::thread::sleep(Duration::from_millis(50));
    }

    // Approve revised part-alpha so the plan finishes.
    orch.approve_part(&plan.id, "part-alpha").unwrap();

    let outcome = handle.join().unwrap().unwrap();
    assert_eq!(outcome.plan.status, "completed", "{:?}", outcome.failure);
    let alpha_code = std::fs::read_to_string(e.root.join("src/alpha.sh")).unwrap();
    assert!(alpha_code.contains("こんにちは Alpha"), "revision applied: {alpha_code}");
    assert!(e.root.join("src/beta.sh").is_file());
}

#[test]
fn update_plan_options_switches_strategy_and_concurrency_before_approval() {
    let e = E2e::new();
    let state = AppState::new(MemoryStore::open(&e.db).unwrap(), &e.state_dir)
        .with_overrides(Some(Arc::new(MockOverseerBrain::with_plan(parallel_draft()))), Some(custom_workers(&e)));
    let project = state
        .create_project("parts-opt", Some(&e.root.to_string_lossy()), None)
        .unwrap();
    let plan = state
        .send_message(&project.id, None, "パーツで作って欲しい", Arc::new(NullSink))
        .unwrap()
        .plan
        .unwrap();
    assert_eq!(PlanDetails::from_plan(&plan).execution_strategy, ExecutionStrategy::ParallelParts);

    let updated = state
        .update_plan_options(
            &plan.id,
            Some(ExecutionStrategy::ParallelParts),
            Some(6),
            Some(true),
            Arc::new(NullSink),
        )
        .unwrap();
    let d = PlanDetails::from_plan(&updated);
    assert_eq!(d.max_parallel_workers, 6);
    assert!(d.require_part_approval);

    let seq = state
        .update_plan_options(&plan.id, Some(ExecutionStrategy::Sequential), None, None, Arc::new(NullSink))
        .unwrap();
    assert_eq!(PlanDetails::from_plan(&seq).execution_strategy, ExecutionStrategy::Sequential);
}

#[test]
fn parallel_parts_auto_bootstraps_git_worktrees_on_non_git_directory() {
    let e = E2e::new();
    let non_git_root = tempfile::tempdir().unwrap();
    assert!(!non_git_root.path().join(".git").exists());

    let store = e.open_store();
    let project = store
        .lock()
        .unwrap()
        .upsert_project("fresh-folder", Some(&non_git_root.path().to_string_lossy()), None)
        .unwrap();

    // Two independent Wave-0 parts so they run concurrently once Git worktrees are bootstrapped.
    let mut draft = parallel_draft();
    draft.steps = draft
        .steps
        .into_iter()
        .filter(|s| matches!(s.part_key.as_deref(), Some("part-alpha") | Some("part-beta")))
        .map(|mut s| {
            s.depends_on.clear();
            s
        })
        .collect();
    draft.verification_commands = vec!["sh tests/test_alpha.sh".into(), "sh tests/test_beta.sh".into()];
    draft.usage_commands = vec![];

    let sink = Arc::new(CollectingSink::new());
    let mut cfg = e.config();
    cfg.parallel_parts_mode = true;
    cfg.max_parallel_workers = 2;
    cfg.require_part_approval = false;
    cfg.daihon_watch_after_plan = false;

    let orch = Orchestrator::new(
        store.clone(),
        Arc::new(MockOverseerBrain::with_plan(draft)),
        custom_workers(&e),
        cfg,
    )
    .with_sink(sink.clone());

    let plan = orch
        .handle_message(&project.id, None, "新しいフォルダで並列開発して")
        .unwrap()
        .plan
        .unwrap();
    let outcome = orch.approve_and_run_plan(&plan.id).unwrap();
    assert_eq!(outcome.plan.status, "completed", "{:?}", outcome.failure);

    // Git repo was auto-initialized and full concurrency (2) was used with no fallback warning.
    assert!(non_git_root.path().join(".git").exists());
    let final_details = PlanDetails::from_plan(&outcome.plan);
    assert_eq!(final_details.effective_parallel_workers, Some(2));
    assert!(final_details.parallel_fallback_reason.is_none());
    assert!(final_details.parts.iter().all(|p| p.status == PartStatus::Merged));
    assert!(non_git_root.path().join("src/alpha.sh").is_file());
    assert!(non_git_root.path().join("src/beta.sh").is_file());

    // Workers genuinely executed inside isolated `.kantoku/worktrees/` directories.
    let worker_log = std::fs::read_to_string(&e.log).unwrap();
    assert!(
        worker_log.contains(".kantoku/worktrees/"),
        "expected isolated worktree paths in worker log:\n{worker_log}"
    );
}

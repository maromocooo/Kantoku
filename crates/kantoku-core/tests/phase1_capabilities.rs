//! Phase 1 integration tests for user-observable capability checklists,
//! Daihon source-of-truth protection, verification-based `Passed` transitions,
//! stale-pass invalidation, immediate Daihon watch dispatch on `VerifyPending`,
//! and worker self-report micro progress reports.

mod common;

use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::e2e::E2e;
use common::write_script;
use kantoku_core::daihon::{DaihonClient, SnapshotMode, WatchOptions};
use kantoku_core::llm::{CapabilityDraft, MockOverseerBrain, PlanDraft, StepDraft};
use kantoku_core::memory::MemoryStore;
use kantoku_core::orchestrator::{
    CapabilityItem, CapabilityOrigin, CapabilityStatus, CollectingSink, Orchestrator, OrchestratorConfig,
    OrchestratorEvent, PlanDetails,
};
use kantoku_core::workers::{
    AgyWorkerRunner, ClaudeWorkerRunner, CodexWorkerRunner, TaskKind, WorkerKind, WorkerSet,
};

fn git(root: &Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .expect("git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn init_git_repo(root: &Path) {
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-b", "main"]);
    git(root, &["config", "user.name", "Kantoku Test"]);
    git(root, &["config", "user.email", "test@kantoku.local"]);
    fs::write(root.join("README.md"), "# test repo\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-m", "initial"]);
}

fn write_user_daihon_scenario(root: &Path, scenario_md: &str) -> std::path::PathBuf {
    let scen_dir = root.join("scenarios");
    fs::create_dir_all(&scen_dir).unwrap();
    fs::write(
        root.join("daihon.toml"),
        "scenarios_dir = \"scenarios\"\nruns_dir = \".daihon/runs\"\n",
    )
    .unwrap();
    let path = scen_dir.join("01-user-scenario.md");
    fs::write(&path, scenario_md).unwrap();
    path
}

fn worker_set_from_script(bin: &Path, script: &str) -> WorkerSet {
    for w in ["claude", "codex", "agy"] {
        write_script(&bin.join(w), script);
    }
    WorkerSet::new()
        .with(ClaudeWorkerRunner::new(bin.join("claude").to_string_lossy()))
        .with(CodexWorkerRunner::new(bin.join("codex").to_string_lossy()))
        .with(AgyWorkerRunner::new(bin.join("agy").to_string_lossy()))
}

#[test]
fn daihon_source_of_truth_loads_existing_checks_without_overwriting_file() {
    let e = E2e::new();
    let root = e.dir.path().join("sot-repo");
    init_git_repo(&root);

    let original_md = r#"---
id: remote-dev-flow
title: 他端末のアプリを操作できる
priority: P0
status: pending
---

# 概要
ユーザーが直接書いた大事なシナリオ本文。これは絶対に上書きされてはいけない。

## ステップ

### Step 1: 一覧と操作
- [ ] [auto] s1-c1: 他端末のアプリ一覧を出せる
- [ ] [manual] s1-c2: キーボード入力を受け付ける
"#;
    let scen_path = write_user_daihon_scenario(&root, original_md);

    // Brain tries to propose completely different capabilities; Kantoku MUST ignore them
    // and treat the existing Daihon scenario checks as the authoritative source of truth.
    let brain = Arc::new(MockOverseerBrain::with_plan(PlanDraft {
        goal: "アプリ一覧と入力対応".into(),
        summary: "2 パーツで実装する".into(),
        approach: "既存 Daihon シナリオに紐づけて実装".into(),
        steps: vec![
            StepDraft {
                title: "アプリ一覧 API".into(),
                kind: Some(TaskKind::Implement),
                instructions: "アプリ一覧を返す".into(),
                expected_paths: vec!["src/list.txt".into()],
                recommended_worker: Some(WorkerKind::Agy),
                part_key: Some("app-list".into()),
                depends_on: vec![],
                capability_ids: vec!["s1-c1".into()],
                acceptance_criteria: vec!["一覧が返る".into()],
                verification_commands: vec![],
            },
            StepDraft {
                title: "キーボード転送".into(),
                kind: Some(TaskKind::Implement),
                instructions: "キー入力を転送する".into(),
                expected_paths: vec!["src/kbd.txt".into()],
                recommended_worker: Some(WorkerKind::Agy),
                part_key: Some("kbd-input".into()),
                depends_on: vec![],
                capability_ids: vec!["s1-c2".into()],
                acceptance_criteria: vec!["入力が届く".into()],
                verification_commands: vec![],
            },
        ],
        verification_commands: vec![],
        usage_commands: vec![],
        command_purposes: Default::default(),
        deliverable: Some("アプリ操作機能".into()),
        memory_references: vec![],
        assumptions: vec![],
        capabilities: vec![CapabilityDraft {
            daihon_check_id: "s9-c9".into(),
            title: "LLM が勝手に作った別項目（採用してはいけない）".into(),
            mode: "auto".into(),
            manual_steps: vec![],
            manual_commands: vec![],
        }],
    }));

    let store = Arc::new(Mutex::new(MemoryStore::open(&e.db).unwrap()));
    let project = store
        .lock()
        .unwrap()
        .upsert_project("sot", Some(&root.to_string_lossy()), None)
        .unwrap();

    let mut cfg = OrchestratorConfig::new(&e.state_dir);
    cfg.daihon_mode = SnapshotMode::FilesOnly;
    cfg.daihon_auto_sync = true;
    cfg.parallel_parts_mode = true;

    let orch = Orchestrator::new(store.clone(), brain, e.cli_workers(), cfg);
    let resp = orch
        .handle_message(&project.id, None, "他端末のアプリを操作できる機能を作って")
        .unwrap();
    let plan = resp.plan.expect("plan created");
    let details = PlanDetails::from_plan(&plan);

    // 1. Capabilities came verbatim from Daihon (not LLM), with required daihon_check_id and Daihon origin.
    assert_eq!(details.capabilities.len(), 2);
    assert_eq!(details.capabilities[0].daihon_check_id, "s1-c1");
    assert_eq!(details.capabilities[0].title, "他端末のアプリ一覧を出せる");
    assert_eq!(details.capabilities[0].origin, CapabilityOrigin::Daihon);
    assert_eq!(details.capabilities[1].daihon_check_id, "s1-c2");
    assert_eq!(details.capabilities[1].title, "キーボード入力を受け付ける");
    assert_eq!(details.capabilities[1].mode, "manual");
    assert_eq!(details.capabilities[1].origin, CapabilityOrigin::Daihon);

    // 2. Approving with daihon_auto_sync MUST NOT overwrite the user's Daihon scenario file!
    let approved = orch.approve_plan(&plan.id).unwrap();
    let approved_details = PlanDetails::from_plan(&approved);
    assert_eq!(approved_details.daihon_scenario_id.as_deref(), Some("remote-dev-flow"));
    let after_md = fs::read_to_string(&scen_path).unwrap();
    assert_eq!(after_md, original_md, "user-authored Daihon scenario must remain byte-for-byte intact");

    // 3. Empty-Daihon case: proposed items can be edited by the user, and ONLY approved items are written to Daihon.
    let empty_root = e.dir.path().join("empty-daihon-repo");
    init_git_repo(&empty_root);
    let project2 = store
        .lock()
        .unwrap()
        .upsert_project("empty-sot", Some(&empty_root.to_string_lossy()), None)
        .unwrap();
    let resp2 = orch
        .handle_message(&project2.id, None, "新しいツールを作って欲しい")
        .unwrap();
    let plan2 = resp2.plan.expect("plan2 created");
    let d2 = PlanDetails::from_plan(&plan2);
    assert!(!d2.capabilities.is_empty());
    assert!(d2.capabilities.iter().all(|c| c.origin == CapabilityOrigin::Proposed));

    // User reviews and replaces candidates before approval.
    let reviewed = vec![
        CapabilityItem::new("s1-c1", None, "ユーザーが承認した項目 A", "auto", CapabilityOrigin::Proposed),
        CapabilityItem::new("s1-c2", None, "ユーザーが承認した項目 B", "manual", CapabilityOrigin::Proposed),
    ];
    orch.update_plan_capabilities(&plan2.id, reviewed).unwrap();
    let approved2 = orch.approve_plan(&plan2.id).unwrap();
    let d2_approved = PlanDetails::from_plan(&approved2);
    assert!(d2_approved.daihon_scenario_id.is_some());

    let scen_files: Vec<_> = fs::read_dir(empty_root.join("scenarios"))
        .unwrap()
        .filter_map(|r| r.ok())
        .map(|ent| ent.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("md"))
        .collect();
    assert_eq!(scen_files.len(), 1);
    let generated_md = fs::read_to_string(&scen_files[0]).unwrap();
    assert!(generated_md.contains("- [ ] [auto] s1-c1: ユーザーが承認した項目 A"), "{generated_md}");
    assert!(generated_md.contains("- [ ] [manual] s1-c2: ユーザーが承認した項目 B"), "{generated_md}");
    assert!(!generated_md.contains("LLM が勝手に作った別項目"), "{generated_md}");
}

#[test]
fn verify_pending_triggers_immediate_daihon_watch_request_and_persists_self_reports() {
    let e = E2e::new();
    let root = e.dir.path().join("instant-verify-repo");
    init_git_repo(&root);

    let scen_path = write_user_daihon_scenario(
        &root,
        r#"---
id: instant-verify
title: 即時検証テスト
priority: P0
status: pending
---

## ステップ

### Step 1: できること
- [ ] [auto] s1-c1: 一覧ファイルが出力される
- [ ] [auto] s1-c2: 入力ハンドラが追加される
"#,
    );

    let watch_log = e.dir.path().join("daihon_watch.log");
    // Fake `daihon` binary: on `watch`, logs invocation and marks ONLY `s1-c1` passed
    // once `src/part_a.txt` exists in the repo (leaving `s1-c2` unpassed to prove
    // merge alone never promotes `s1-c2` to Passed).
    let fake_daihon = e.bin.join("fake-daihon");
    write_script(
        &fake_daihon,
        &format!(
            r##"LOG='{log}'
SCEN='{scen}'
ROOT='{root}'
if printf ' %s ' "$*" | grep -q ' watch '; then
  echo "WATCH $(date -u +%Y-%m-%dT%H:%M:%SZ) $*" >> "$LOG"
  if [ -f "$ROOT/src/part_a.txt" ]; then
    NOW="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
    cat > "$SCEN" <<EOF
---
id: instant-verify
title: 即時検証テスト
priority: P0
status: failed
last_checked_at: $NOW
last_checked_by: fake-daihon
---

## ステップ

### Step 1: できること
- [x] [auto] s1-c1: 一覧ファイルが出力される
- [ ] [auto] s1-c2: 入力ハンドラが追加される
EOF
  fi
  exit 0
fi
exit 1
"##,
            log = watch_log.display(),
            scen = scen_path.display(),
            root = root.display(),
        ),
    );

    let worker_script = r##"for a in "$@"; do last="$a"; done
prompt="${last#--print=}"
mkdir -p src
case "$prompt" in
  *"- タイトル: 一覧パーツ"*)
    echo "ok-a" > src/part_a.txt
    echo "KANTOKU_SUMMARY: 一覧出力を実装しました"
    echo "KANTOKU_ACHIEVED: アプリ一覧ファイル src/part_a.txt を生成できるようになった"
    echo "KANTOKU_DECISION: 出力形式は改行区切りテキストにした"
    echo "KANTOKU_SPEC_CHANGE: 空一覧時はプレースホルダー行を出すように調整した"
    ;;
  *"- タイトル: 入力パーツ"*)
    echo "ok-b" > src/part_b.txt
    echo "KANTOKU_SUMMARY: 入力ハンドラを実装しました"
    echo "KANTOKU_ACHIEVED: キー入力ハンドラ src/part_b.txt を追加した"
    echo "KANTOKU_DECISION: タイムアウトは 500ms にした"
    ;;
esac
exit 0
"##;

    let brain = Arc::new(MockOverseerBrain::with_plan(PlanDraft {
        goal: "即時検証と小出し報告".into(),
        summary: "2 パーツを順番に統合".into(),
        approach: "Wave 0 → Wave 1".into(),
        steps: vec![
            StepDraft {
                title: "一覧パーツ".into(),
                kind: Some(TaskKind::Implement),
                instructions: "src/part_a.txt を作る".into(),
                expected_paths: vec!["src/part_a.txt".into()],
                recommended_worker: Some(WorkerKind::Agy),
                part_key: Some("part-a".into()),
                depends_on: vec![],
                capability_ids: vec!["s1-c1".into()],
                acceptance_criteria: vec!["src/part_a.txt が存在する".into()],
                verification_commands: vec!["test -f src/part_a.txt".into()],
            },
            StepDraft {
                title: "入力パーツ".into(),
                kind: Some(TaskKind::Implement),
                instructions: "src/part_b.txt を作る".into(),
                expected_paths: vec!["src/part_b.txt".into()],
                recommended_worker: Some(WorkerKind::Agy),
                part_key: Some("part-b".into()),
                depends_on: vec!["part-a".into()],
                capability_ids: vec!["s1-c2".into()],
                acceptance_criteria: vec!["src/part_b.txt が存在する".into()],
                verification_commands: vec!["test -f src/part_b.txt".into()],
            },
        ],
        verification_commands: vec!["test -f src/part_a.txt".into()],
        usage_commands: vec![],
        command_purposes: Default::default(),
        deliverable: Some("2 パーツ構成".into()),
        memory_references: vec![],
        assumptions: vec![],
        capabilities: vec![],
    }));

    let store = Arc::new(Mutex::new(MemoryStore::open(&e.db).unwrap()));
    let project = store
        .lock()
        .unwrap()
        .upsert_project("instant", Some(&root.to_string_lossy()), None)
        .unwrap();

    let mut cfg = OrchestratorConfig::new(&e.state_dir);
    cfg.daihon_binary = fake_daihon.to_string_lossy().into();
    cfg.daihon_mode = SnapshotMode::FilesOnly;
    cfg.daihon_auto_sync = true;
    cfg.daihon_watch_after_plan = false; // Explicitly OFF — immediate VerifyPending trigger alone must fire daihon watch!
    cfg.parallel_parts_mode = true;
    cfg.max_parallel_workers = 2;

    let sink = Arc::new(CollectingSink::new());
    let orch = Orchestrator::new(
        store.clone(),
        brain,
        worker_set_from_script(&e.bin, worker_script),
        cfg,
    )
    .with_sink(sink.clone());

    let resp = orch
        .handle_message(&project.id, None, "一覧と入力を作って欲しい")
        .unwrap();
    let plan = resp.plan.unwrap();
    orch.approve_plan(&plan.id).unwrap();
    let outcome = orch.run_plan(&plan.id).unwrap();
    assert_eq!(outcome.plan.status, "completed", "{:?}", outcome.failure);

    // Wait briefly for the background immediate `daihon watch` thread to finish updating SQLite.
    let deadline = Instant::now() + Duration::from_secs(6);
    let mut final_details = PlanDetails::from_plan(&store.lock().unwrap().get_plan(&plan.id).unwrap());
    while Instant::now() < deadline {
        final_details = PlanDetails::from_plan(&store.lock().unwrap().get_plan(&plan.id).unwrap());
        let c1_passed = final_details
            .capabilities
            .iter()
            .any(|c| c.daihon_check_id == "s1-c1" && c.status == CapabilityStatus::Passed);
        if c1_passed {
            break;
        }
        std::thread::sleep(Duration::from_millis(80));
    }

    // 1. Immediate verification request event was emitted even though daihon_watch_after_plan == false!
    let events = sink.events();
    assert!(
        events.iter().any(|ev| matches!(
            ev,
            OrchestratorEvent::CapabilityVerifyRequested { capability_ids, .. }
            if capability_ids.iter().any(|id| id == "s1-c1")
        )),
        "expected CapabilityVerifyRequested for s1-c1, got {events:?}"
    );
    assert!(watch_log.exists(), "fake daihon watch should have been invoked immediately");
    assert!(
        fs::read_to_string(&watch_log).unwrap().contains("WATCH"),
        "watch log must record immediate watch call"
    );

    // 2. s1-c1 passed ONLY after Daihon marked it [x]; s1-c2 merged but Daihon did NOT pass it → stays VerifyPending!
    let c1 = final_details
        .capabilities
        .iter()
        .find(|c| c.daihon_check_id == "s1-c1")
        .unwrap();
    let c2 = final_details
        .capabilities
        .iter()
        .find(|c| c.daihon_check_id == "s1-c2")
        .unwrap();
    assert_eq!(c1.status, CapabilityStatus::Passed);
    assert!(c1.verify_requested_at.is_some());
    assert_eq!(
        c2.status,
        CapabilityStatus::VerifyPending,
        "merged part without Daihon pass MUST remain VerifyPending, never Passed"
    );
    assert!(c2.verify_pending_since.is_some());

    // 3. Worker self-reports, autonomous decisions, spec changes & report files are all persisted!
    assert_eq!(final_details.progress_reports.len(), 2);
    let r1 = final_details
        .progress_reports
        .iter()
        .find(|r| r.part_key == "part-a")
        .unwrap();
    assert_eq!(
        r1.achieved_self_report,
        "アプリ一覧ファイル src/part_a.txt を生成できるようになった"
    );
    assert_eq!(r1.decisions, vec!["出力形式は改行区切りテキストにした"]);
    assert_eq!(
        r1.spec_changes,
        vec!["空一覧時はプレースホルダー行を出すように調整した"]
    );
    assert!(events.iter().any(|ev| matches!(ev, OrchestratorEvent::ProgressReportAdded { .. })));

    let decisions = store.lock().unwrap().list_decisions(&project.id).unwrap();
    assert!(
        decisions
            .iter()
            .any(|d| d.conclusion.contains("出力形式は改行区切りテキストにした")),
        "worker KANTOKU_DECISION must be saved into MemoryStore: {decisions:?}"
    );

    let short_id: String = plan.id.chars().filter(|c| c.is_ascii_alphanumeric()).take(8).collect();
    let report_md = root.join(".kantoku/reports").join(format!("{short_id}.md"));
    let report_jsonl = root.join(".kantoku/reports").join(format!("{short_id}.jsonl"));
    assert!(report_md.exists(), "markdown progress report should exist");
    assert!(report_jsonl.exists(), "jsonl progress report should exist");
    let md_body = fs::read_to_string(&report_md).unwrap();
    assert!(md_body.contains("自己申告"));
    assert!(md_body.contains("出力形式は改行区切りテキストにした"));
    let exclude = fs::read_to_string(root.join(".git/info/exclude")).unwrap();
    assert!(exclude.contains(".kantoku/"));
}

#[test]
fn passed_capability_reverts_to_verify_pending_after_new_linked_merge_e2e() {
    let e = E2e::new();
    let root = e.dir.path().join("stale-pass-repo");
    init_git_repo(&root);

    // Pre-existing Daihon scenario where `s1-c1` was ALREADY passed earlier (`2026-01-01T00:00:00Z`).
    let scen_path = write_user_daihon_scenario(
        &root,
        r#"---
id: stale-pass-check
title: 再検証テスト
priority: P0
status: passed
last_checked_at: 2026-01-01T00:00:00Z
last_checked_by: daihon
---

## ステップ

### Step 1: 基本機能
- [x] [auto] s1-c1: キー入力を処理できる
"#,
    );

    let allow_reverify = e.dir.path().join("allow_reverify.flag");
    let fake_daihon = e.bin.join("fake-daihon-reverify");
    // Until `allow_reverify.flag` exists, `daihon watch` exits 1 without updating `last_checked_at`,
    // simulating a watch that has NOT re-verified the newly merged code yet.
    write_script(
        &fake_daihon,
        &format!(
            r##"FLAG='{flag}'
SCEN='{scen}'
if printf ' %s ' "$*" | grep -q ' watch '; then
  if [ -f "$FLAG" ]; then
    cat > "$SCEN" <<'EOF'
---
id: stale-pass-check
title: 再検証テスト
priority: P0
status: passed
last_checked_at: 2099-01-01T00:00:00Z
last_checked_by: fake-daihon
---

## ステップ

### Step 1: 基本機能
- [x] [auto] s1-c1: キー入力を処理できる
EOF
    exit 0
  fi
  exit 1
fi
exit 1
"##,
            flag = allow_reverify.display(),
            scen = scen_path.display(),
        ),
    );

    let worker_script = r##"mkdir -p src
echo "updated" > src/input.txt
echo "KANTOKU_SUMMARY: 入力処理を更新"
echo "KANTOKU_ACHIEVED: 入力処理の新しい実装をマージした"
exit 0
"##;

    let brain = Arc::new(MockOverseerBrain::with_plan(PlanDraft {
        goal: "既存の入力処理を改善".into(),
        summary: "1 パーツで更新".into(),
        approach: "既存 s1-c1 に紐づけて更新".into(),
        steps: vec![StepDraft {
            title: "入力処理のリファクタ".into(),
            kind: Some(TaskKind::Implement),
            instructions: "src/input.txt を更新する".into(),
            expected_paths: vec!["src/input.txt".into()],
            recommended_worker: Some(WorkerKind::Agy),
            part_key: Some("input-refactor".into()),
            depends_on: vec![],
            capability_ids: vec!["s1-c1".into()],
            acceptance_criteria: vec!["src/input.txt がある".into()],
            verification_commands: vec!["test -f src/input.txt".into()],
        }],
        verification_commands: vec!["test -f src/input.txt".into()],
        usage_commands: vec![],
        command_purposes: Default::default(),
        deliverable: Some("入力処理更新".into()),
        memory_references: vec![],
        assumptions: vec![],
        capabilities: vec![],
    }));

    let store = Arc::new(Mutex::new(MemoryStore::open(&e.db).unwrap()));
    let project = store
        .lock()
        .unwrap()
        .upsert_project("stale-pass", Some(&root.to_string_lossy()), None)
        .unwrap();

    let mut cfg = OrchestratorConfig::new(&e.state_dir);
    cfg.daihon_binary = fake_daihon.to_string_lossy().into();
    cfg.daihon_mode = SnapshotMode::FilesOnly;
    cfg.daihon_auto_sync = true;
    cfg.daihon_watch_after_plan = false;
    cfg.parallel_parts_mode = true;

    let orch = Orchestrator::new(
        store.clone(),
        brain,
        worker_set_from_script(&e.bin, worker_script),
        cfg,
    );

    let resp = orch
        .handle_message(&project.id, None, "入力処理を改善して欲しい")
        .unwrap();
    let plan = resp.plan.unwrap();
    // Before execution, `s1-c1` starts as Passed from the existing Daihon file.
    let before = PlanDetails::from_plan(&plan);
    assert_eq!(before.capabilities[0].status, CapabilityStatus::Passed);

    orch.approve_plan(&plan.id).unwrap();
    let outcome = orch.run_plan(&plan.id).unwrap();
    assert_eq!(outcome.plan.status, "completed");

    // Allow the immediate watch attempt (which exits 1) to complete, then refresh against the stale snapshot.
    std::thread::sleep(Duration::from_millis(300));
    let client = DaihonClient::new(&root)
        .with_binary(&fake_daihon)
        .with_mode(SnapshotMode::FilesOnly);
    let stale_snap = client.snapshot().unwrap();
    orch.refresh_capabilities_from_daihon(&plan.id, &stale_snap, None)
        .unwrap();
    let after_merge = PlanDetails::from_plan(&store.lock().unwrap().get_plan(&plan.id).unwrap());
    assert_eq!(
        after_merge.capabilities[0].status,
        CapabilityStatus::VerifyPending,
        "previously Passed capability MUST revert to VerifyPending after a new linked part merges"
    );
    assert!(after_merge.capabilities[0].needs_reverify);

    // Now allow Daihon watch to re-verify AFTER the merge timestamp → promotes back to Passed!
    fs::write(&allow_reverify, "ok").unwrap();
    let watch_started_at = chrono::Utc::now().to_rfc3339();
    let watch_out = client
        .watch(&WatchOptions {
            scenario: Some("stale-pass-check".into()),
            dry_run_notify: true,
            env: vec![],
        })
        .unwrap();
    assert!(watch_out.success);
    let fresh_snap = client.snapshot().unwrap();
    orch.refresh_capabilities_from_daihon(&plan.id, &fresh_snap, Some(&watch_started_at))
        .unwrap();
    let after_reverify = PlanDetails::from_plan(&store.lock().unwrap().get_plan(&plan.id).unwrap());
    assert_eq!(after_reverify.capabilities[0].status, CapabilityStatus::Passed);
    assert!(!after_reverify.capabilities[0].needs_reverify);
}

#[test]
fn manual_capability_guide_and_mark_check_updates_daihon_and_plan() {
    let e = E2e::new();
    let root = e.dir.path().join("manual-check-repo");
    init_git_repo(&root);

    let scen_path = write_user_daihon_scenario(
        &root,
        r#"---
id: manual-flow
title: 手動確認フローテスト
priority: P0
status: pending
---

## ステップ

### Step 1: できること
- [ ] [manual] s1-c1: 実機でクリップボード日本語が化けない
"#,
    );

    let brain = Arc::new(MockOverseerBrain::with_plan(PlanDraft {
        goal: "クリップボード UTF-8 化".into(),
        summary: "pbpaste に LC_ALL を付与".into(),
        approach: "### 手動確認\n- `cargo install --path .` で入れ直して確認する".into(),
        steps: vec![StepDraft {
            title: "ロケール設定".into(),
            kind: Some(TaskKind::Implement),
            instructions: "LC_ALL を付ける".into(),
            expected_paths: vec!["src/clip.txt".into()],
            recommended_worker: Some(WorkerKind::Agy),
            part_key: Some("clip-utf8".into()),
            depends_on: vec![],
            capability_ids: vec!["s1-c1".into()],
            acceptance_criteria: vec!["日本語が化けない".into()],
            verification_commands: vec![],
        }],
        verification_commands: vec![],
        usage_commands: vec!["echo clip-ok".into()],
        command_purposes: Default::default(),
        deliverable: Some("クリップボード修正".into()),
        memory_references: vec![],
        assumptions: vec![],
        capabilities: vec![],
    }));

    let worker_script = r#"mkdir -p src
echo "utf8" > src/clip.txt
echo "KANTOKU_SUMMARY: LC_ALL=en_US.UTF-8 を付与しました"
echo "KANTOKU_ACHIEVED: 日本語クリップボード対応を実装"
"#;

    let store = Arc::new(Mutex::new(MemoryStore::open(&e.db).unwrap()));
    let project = store
        .lock()
        .unwrap()
        .upsert_project("manual-flow", Some(&root.to_string_lossy()), None)
        .unwrap();

    let mut cfg = OrchestratorConfig::new(&e.state_dir);
    cfg.daihon_mode = SnapshotMode::FilesOnly;
    cfg.daihon_auto_sync = true;
    cfg.daihon_watch_after_plan = false;
    cfg.parallel_parts_mode = true;

    let sink = Arc::new(CollectingSink::default());
    let orch = Orchestrator::new(
        store.clone(),
        brain,
        worker_set_from_script(&e.bin, worker_script),
        cfg,
    )
    .with_sink(sink.clone());

    let resp = orch
        .handle_message(&project.id, None, "クリップボードの日本語が化けないように修正して欲しい")
        .unwrap();
    let plan = resp.plan.unwrap();
    orch.approve_plan(&plan.id).unwrap();
    let outcome = orch.run_plan(&plan.id).unwrap();
    assert_eq!(outcome.plan.status, "completed");

    // 1. After merge, `[manual]` capability enters VerifyPending WITHOUT dispatching auto `daihon watch`.
    let after_merge = PlanDetails::from_plan(&store.lock().unwrap().get_plan(&plan.id).unwrap());
    assert_eq!(after_merge.capabilities[0].status, CapabilityStatus::VerifyPending);
    assert!(after_merge.capabilities[0].verify_requested_at.is_none());
    let watch_requests = sink
        .events()
        .into_iter()
        .filter(|ev| matches!(ev, OrchestratorEvent::CapabilityVerifyRequested { .. }))
        .count();
    assert_eq!(watch_requests, 0, "manual-only checks must not dispatch automatic daihon watch");

    // 2. Generating a manual guide persists concrete steps & commands onto the capability.
    let with_guide = orch.generate_manual_guide(&plan.id, "s1-c1").unwrap();
    let d_guide = PlanDetails::from_plan(&with_guide);
    assert!(!d_guide.capabilities[0].manual_steps.is_empty());
    assert_eq!(d_guide.capabilities[0].manual_commands, vec!["echo clip-ok"]);

    // 3. Marking manual check NG updates Daihon file to `[!]` + reason and sets capability Stuck.
    let after_ng = orch
        .mark_manual_capability(&plan.id, "s1-c1", false, Some("まだ一部が文字化けする"))
        .unwrap();
    let d_ng = PlanDetails::from_plan(&after_ng);
    assert_eq!(d_ng.capabilities[0].status, CapabilityStatus::Stuck);
    assert_eq!(
        d_ng.capabilities[0].latest_note.as_deref(),
        Some("まだ一部が文字化けする")
    );
    let md_ng = fs::read_to_string(&scen_path).unwrap();
    assert!(md_ng.contains("- [!] [manual] s1-c1:"), "{md_ng}");
    assert!(md_ng.contains("まだ一部が文字化けする"), "{md_ng}");

    // 4. Marking manual check OK updates Daihon file to `[x]` (status: passed) and promotes capability to Passed.
    let after_ok = orch
        .mark_manual_capability(&plan.id, "s1-c1", true, None)
        .unwrap();
    let d_ok = PlanDetails::from_plan(&after_ok);
    assert_eq!(d_ok.capabilities[0].status, CapabilityStatus::Passed);
    assert!(d_ok.capabilities[0].latest_note.is_none());
    let md_ok = fs::read_to_string(&scen_path).unwrap();
    assert!(md_ok.contains("- [x] [manual] s1-c1:"), "{md_ok}");
    assert!(md_ok.contains("status: passed"), "{md_ok}");
}

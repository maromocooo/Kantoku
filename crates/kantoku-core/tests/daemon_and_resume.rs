//! End-to-end tests for interrupted-plan resume and the background daemon
//! socket server + event polling bridge.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kantoku_core::app_state::AppState;
use kantoku_core::daemon::{self, DaemonClient};
use kantoku_core::llm::DeterministicBrain;
use kantoku_core::memory::{MemoryStore, StepUpdate};
use kantoku_core::orchestrator::{NullSink, OrchestratorEvent};
use kantoku_core::workers::{MockResponse, MockWorkerRunner, WorkerKind, WorkerSet};

fn mock_workers(log: Arc<std::sync::Mutex<Vec<String>>>) -> WorkerSet {
    let make = |kind: WorkerKind| {
        let log = log.clone();
        MockWorkerRunner::new(kind, move |task, _| {
            log.lock().unwrap().push(format!("{}:{}", kind, task.prompt.lines().next().unwrap_or("")));
            let file = match kind {
                WorkerKind::Agy => "README.md".to_string(),
                WorkerKind::Codex => "tests/test_cli.sh".to_string(),
                WorkerKind::Claude | WorkerKind::Command => "src/main.sh".to_string(),
            };
            MockResponse {
                exit_code: 0,
                stdout: "KANTOKU_SUMMARY: step done\n".into(),
                writes: vec![(file, "ok\n".into())],
                ..Default::default()
            }
        })
    };
    WorkerSet::new()
        .with(make(WorkerKind::Claude))
        .with(make(WorkerKind::Codex))
        .with(make(WorkerKind::Agy))
}

#[test]
fn interrupted_plan_reports_can_resume_and_skips_completed_steps() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let db_path = dir.path().join("kantoku.db");
    let state_dir = dir.path().join("state");

    let executed = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let state = AppState::new(MemoryStore::open(&db_path).unwrap(), &state_dir)
        .with_db_path(&db_path)
        .with_overrides(Some(Arc::new(DeterministicBrain::new())), Some(mock_workers(executed.clone())));
    let project = state.create_project("demo", Some(repo.to_str().unwrap()), None).unwrap();
    let resp = state
        .send_message(&project.id, None, "挨拶 CLI を作ってテストも追加して欲しい", Arc::new(NullSink))
        .unwrap();
    let plan = resp.plan.unwrap();
    assert!(plan.steps.len() >= 2, "need at least 2 steps to test partial resume");

    // Simulate a crash mid-run: plan is `executing`, step 1 is `completed`,
    // step 2 was left `running` with no active worker thread.
    state
        .with_store(|s| {
            s.set_plan_status(&plan.id, "executing").unwrap();
            s.update_step(
                &plan.steps[0].id,
                StepUpdate {
                    status: Some("completed".into()),
                    result_summary: Some("already finished".into()),
                    ..Default::default()
                },
            )
            .unwrap();
            s.update_step(
                &plan.steps[1].id,
                StepUpdate {
                    status: Some("running".into()),
                    ..Default::default()
                },
            )
            .unwrap();
            Ok(())
        })
        .unwrap();

    let rs = state.plan_run_state(&plan.id).unwrap();
    assert!(!rs.running);
    assert!(rs.can_resume);
    assert_eq!(rs.runner_mode, "idle");
    assert_eq!(rs.completed_steps, 1);
    assert_eq!(rs.total_steps, plan.steps.len());

    // Resuming runs only the remaining steps (step 1 is never re-executed).
    let outcome = state.run_plan_blocking(&plan.id, Arc::new(NullSink)).unwrap();
    assert_eq!(outcome.plan.status, "completed");
    assert!(
        outcome
            .worker_runs
            .iter()
            .all(|r| r.plan_step_id.as_deref() != Some(plan.steps[0].id.as_str())),
        "completed step 1 must never be re-executed on resume"
    );
    assert_eq!(
        executed.lock().unwrap().len(),
        plan.steps.len() - 1,
        "only remaining steps run on resume"
    );
    let after = state.plan_run_state(&plan.id).unwrap();
    assert!(!after.can_resume);
    assert_eq!(after.completed_steps, plan.steps.len());
}

#[cfg(unix)]
#[test]
fn daemon_socket_executes_plan_and_streams_events_for_reconnecting_clients() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let db_path = dir.path().join("kantoku.db");
    let state_dir = dir.path().join("state");

    // Prepare a deterministic project & approved plan using the shared SQLite DB.
    let plan_id = {
        let state = AppState::new(MemoryStore::open(&db_path).unwrap(), &state_dir).with_db_path(&db_path);
        state
            .update_settings(&serde_json::json!({
                "brain": {"provider": "deterministic"},
                "daihon_auto_sync": false,
                "workers": {"claude_binary": "/nonexistent/claude", "codex_binary": "/nonexistent/codex", "agy_binary": "/nonexistent/agy"}
            }))
            .unwrap();
        let project = state.create_project("demo", Some(repo.to_str().unwrap()), None).unwrap();
        let resp = state
            .send_message(&project.id, None, "簡単なスクリプトを作って欲しい", Arc::new(NullSink))
            .unwrap();
        let plan = resp.plan.unwrap();
        state.approve_plan(&plan.id, false, Arc::new(NullSink)).unwrap();
        plan.id
    };

    // Start the daemon server in a thread serving the same DB + state_dir.
    let shutdown = Arc::new(AtomicBool::new(false));
    let s_db = db_path.clone();
    let s_dir = state_dir.clone();
    let s_flag = shutdown.clone();
    let handle = std::thread::spawn(move || daemon::serve(&s_db, &s_dir, s_flag).unwrap());

    let client = DaemonClient::new(&state_dir);
    let started = Instant::now();
    while client.ping().is_err() && started.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(40));
    }
    assert!(client.ping().is_ok());

    let res = client.start_plan(&plan_id).unwrap();
    assert!(res.started);

    // Poll until we receive at least one OrchestratorEvent from the daemon.
    let mut seen = Vec::new();
    let mut cursor = 0;
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        let (_pid, evs, running) = client.poll_events(cursor).unwrap();
        for ev in evs {
            cursor = cursor.max(ev.id);
            seen.push(ev.event);
        }
        if running.is_empty()
            && seen
                .iter()
                .any(|e| matches!(e, OrchestratorEvent::PlanCompleted { .. } | OrchestratorEvent::PlanFailed { .. }))
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(60));
    }
    assert!(
        seen.iter()
            .any(|e| matches!(e, OrchestratorEvent::StepStarted { .. } | OrchestratorEvent::PlanUpdated { .. })),
        "expected live daemon events, got {seen:?}"
    );

    client.shutdown().unwrap();
    shutdown.store(true, Ordering::SeqCst);
    handle.join().unwrap();
}

#[test]
fn chat_investigation_spawns_background_subagent_tracks_active_agent_and_reports_back() {
    use kantoku_core::active_agents::AgentRole;
    use kantoku_core::orchestrator::{CollectingSink, Intent};
    use std::sync::mpsc;

    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let db_path = dir.path().join("kantoku.db");
    let state_dir = dir.path().join("state");

    let (started_tx, started_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Arc::new(std::sync::Mutex::new(release_rx));

    let agy = MockWorkerRunner::new(WorkerKind::Agy, move |_task, _| {
        let _ = started_tx.send(());
        let _ = release_rx.lock().unwrap().recv_timeout(Duration::from_secs(5));
        MockResponse {
            exit_code: 0,
            stdout: "## 結論\n`dummy_profile` は正常に読み込め、遅延は 79ms でした。\nKANTOKU_SUMMARY: 遅延 79ms で正常\n"
                .into(),
            ..Default::default()
        }
    });
    let workers = WorkerSet::new().with(agy);
    let state = AppState::new(MemoryStore::open(&db_path).unwrap(), &state_dir)
        .with_db_path(&db_path)
        .with_overrides(Some(Arc::new(DeterministicBrain::new())), Some(workers));
    let project = state.create_project("veilvoice", Some(repo.to_str().unwrap()), None).unwrap();
    let sink = Arc::new(CollectingSink::new());

    let resp = state
        .send_message(
            &project.id,
            None,
            "追加で stream --dry-run のエラー原因を agy で調べて",
            sink.clone(),
        )
        .unwrap();
    assert_eq!(resp.intent, Intent::Investigate);
    assert!(resp.investigation.is_some());
    assert!(resp.reply.content.contains("裏調査サブエージェント（**agy**）"));

    // Wait until the background subagent thread has entered the worker runner.
    started_rx.recv_timeout(Duration::from_secs(3)).expect("subagent did not start");

    // 1. Live active-agent registry shows the running subagent.
    let active = state.all_active_agents();
    assert_eq!(active.len(), 1, "expected 1 live subagent, got {active:?}");
    assert_eq!(active[0].role, AgentRole::Subagent);
    assert_eq!(active[0].agent, "agy");
    assert_eq!(active[0].log_source, "subagent:agy");
    assert_eq!(active[0].project_name.as_deref(), Some("veilvoice"));

    // 2. Chatting while the subagent runs sees the live active agent in ground truth.
    let status_reply = state
        .send_message(&project.id, Some(&resp.session_id), "こんにちは", sink.clone())
        .unwrap();
    assert_eq!(status_reply.intent, Intent::Chat);
    assert!(
        status_reply.reply.content.contains("現在稼働中のエージェント（1 台）"),
        "overseer chat should see real active subagent: {}",
        status_reply.reply.content
    );

    // 3. Release the subagent and wait for its formatted report in the chat.
    let _ = release_tx.send(());
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut found_report = false;
    while Instant::now() < deadline {
        let msgs = state.with_store(|s| Ok(s.list_messages(&resp.session_id).unwrap())).unwrap();
        if msgs.iter().any(|m| m.content.contains("裏調査の結果（`agy`")) {
            found_report = true;
            assert!(msgs.iter().any(|m| m.content.contains("遅延は 79ms")));
            break;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    assert!(found_report, "subagent report was never posted back to chat");

    // Active agent entry must be cleaned up immediately on completion.
    let deadline = Instant::now() + Duration::from_secs(2);
    while !state.all_active_agents().is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(state.all_active_agents().is_empty());

    // Runtime log recorded the subagent under `subagent:agy`.
    assert!(
        state.get_runtime_logs().iter().any(|l| l.source == "subagent:agy"),
        "expected subagent:agy in runtime logs"
    );
}

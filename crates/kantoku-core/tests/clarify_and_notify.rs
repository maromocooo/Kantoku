//! End-to-end integration tests for:
//! 1. Pre-plan design clarification interview (unbounded question count — 6
//!    questions), Decision persistence in SQLite, and PlanCard assumptions.
//! 2. Non-blocking worker blocker questions (`KANTOKU_QUESTION:` /
//!    `KANTOKU_OPTIONS:`): pauses ONLY the blocked part in `NeedsInput` while
//!    independent peer parts keep running & merging in parallel, then resumes
//!    in the same worktree once answered.
//! 3. Unified Daihon & Kantoku two-way `ntfy` integration against a local HTTP
//!    mock server: outbound push notifications, echo-tag filtering
//!    (`kantoku-out`), phone replies resolving pre-plan questions and approving
//!    `review_pending` parts, and `DAIHON_NTFY_TOPIC` forwarding.

mod common;

use std::collections::HashSet;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::e2e::E2e;
use common::write_script;
use kantoku_core::app_state::AppState;
use kantoku_core::llm::{
    ClarificationOption, ClarificationQuestion, ClarifyDraft, MockOverseerBrain, PlanDraft, StepDraft,
};
use kantoku_core::memory::MemoryStore;
use kantoku_core::orchestrator::{
    ClarificationAnswerInput, CollectingSink, Intent, NullSink, Orchestrator, OrchestratorEvent, PartDecisionSignal,
    PartStatus, PendingQuestionKind, PlanDetails,
};
use kantoku_core::workers::{
    AgyWorkerRunner, ClaudeWorkerRunner, CodexWorkerRunner, TaskKind, WorkerKind, WorkerSet,
};

fn six_question_clarify() -> ClarifyDraft {
    ClarifyDraft {
        needs_clarification: true,
        intro: Some("方針の大きな分岐点だけ先に確認します。".into()),
        questions: (1..=6)
            .map(|i| ClarificationQuestion {
                id: format!("q{i}"),
                question: format!("設計判断ポイント {i} はどれにしますか？"),
                why: Some(format!("後から変えると手戻りが大きいため ({i})")),
                options: vec![
                    ClarificationOption {
                        label: format!("案A-{i}"),
                        recommended: true,
                        detail: Some("シンプル構成".into()),
                    },
                    ClarificationOption {
                        label: format!("案B-{i}"),
                        recommended: false,
                        detail: Some("拡張重視".into()),
                    },
                ],
            })
            .collect(),
    }
}

fn draft_with_assumptions() -> PlanDraft {
    PlanDraft {
        goal: "確認済み仕様で並列開発デモ".into(),
        summary: "回答を反映した 2 パーツ構成".into(),
        approach: "### 構成\n\n- Alpha と Beta を並列開発".into(),
        steps: vec![
            StepDraft {
                title: "Alpha パーツ".into(),
                kind: Some(TaskKind::Implement),
                instructions: "Alpha を実装する".into(),
                expected_paths: vec!["src/alpha.sh".into()],
                recommended_worker: Some(WorkerKind::Claude),
                part_key: Some("part-alpha".into()),
                depends_on: vec![],
                capability_ids: vec![],
                acceptance_criteria: vec!["src/alpha.sh が動く".into()],
                verification_commands: vec!["test -x src/alpha.sh".into()],
            },
            StepDraft {
                title: "Beta パーツ".into(),
                kind: Some(TaskKind::Implement),
                instructions: "Beta を実装する".into(),
                expected_paths: vec!["src/beta.sh".into()],
                recommended_worker: Some(WorkerKind::Codex),
                part_key: Some("part-beta".into()),
                depends_on: vec![],
                capability_ids: vec![],
                acceptance_criteria: vec!["src/beta.sh が動く".into()],
                verification_commands: vec!["test -x src/beta.sh".into()],
            },
        ],
        verification_commands: vec!["test -x src/alpha.sh".into(), "test -x src/beta.sh".into()],
        usage_commands: vec!["./src/alpha.sh".into()],
        command_purposes: Default::default(),
        deliverable: Some("Alpha + Beta CLI".into()),
        memory_references: vec![],
        assumptions: vec![
            "設定ファイルは TOML 形式を既定にする".into(),
            "ログは stderr に出力する".into(),
        ],
        capabilities: vec![],
    }
}

#[test]
fn pre_plan_clarification_has_no_question_cap_saves_decisions_and_creates_plan_with_assumptions() {
    let e = E2e::new();
    let store = e.open_store();
    let project = e.project(&store);
    let sink = Arc::new(CollectingSink::new());
    let mut cfg = e.config();
    cfg.clarify_before_plan = true;
    cfg.parallel_parts_mode = true;

    let brain = Arc::new(
        MockOverseerBrain::with_plan(draft_with_assumptions()).with_clarification(six_question_clarify()),
    );
    let orch = Orchestrator::new(store.clone(), brain, e.cli_workers(), cfg).with_sink(sink.clone());

    // 1. Request triggers pre-plan clarification with all 6 questions (no 2-4 cap).
    let res = orch
        .handle_message(&project.id, None, "マルチデバイス同期アプリを作って欲しい")
        .unwrap();
    assert_eq!(res.intent, Intent::DevRequest);
    assert!(res.plan.is_none());
    let pq = res.pending_question.expect("pending question returned");
    assert_eq!(pq.kind, PendingQuestionKind::PrePlan);
    assert_eq!(pq.questions.len(), 6);
    assert!(sink
        .events()
        .iter()
        .any(|ev| matches!(ev, OrchestratorEvent::QuestionOpened { question } if question.id == pq.id)));

    // 2. Submitting answers persists all 6 answers as Decisions in SQLite and creates the Plan with assumptions.
    let answers: Vec<ClarificationAnswerInput> = (1..=6)
        .map(|i| ClarificationAnswerInput {
            question_id: format!("q{i}"),
            answer: if i == 2 {
                "SQLite + CRDT で同期".into()
            } else {
                format!("案A-{i}")
            },
        })
        .collect();
    let (plan_opt, _reply) = orch
        .resolve_pending_question(&pq.id, &answers, false, "ui")
        .unwrap();
    let plan = plan_opt.expect("plan generated after answering");
    let details = PlanDetails::from_plan(&plan);
    assert_eq!(details.assumptions.len(), 2);
    assert!(details.assumptions[0].contains("TOML"));

    // All 6 decisions persisted with clarification provenance.
    let decisions = store.lock().unwrap().list_decisions(&project.id).unwrap();
    let clarify_decisions: Vec<_> = decisions
        .iter()
        .filter(|d| d.source_ref.as_deref() == Some(&format!("clarification:{}", pq.id)))
        .collect();
    assert_eq!(clarify_decisions.len(), 6);
    assert!(clarify_decisions
        .iter()
        .any(|d| d.conclusion.contains("SQLite + CRDT")));

    // Pending question is now cleared.
    assert!(kantoku_core::orchestrator::clarify::list_open_questions(
        &store.lock().unwrap(),
        Some(&project.id)
    )
    .unwrap()
    .is_empty());
    // User's answer summary was posted immediately into the chat timeline.
    let session_msgs = store.lock().unwrap().list_messages(&pq.session_id).unwrap();
    assert!(
        session_msgs
            .iter()
            .any(|m| m.role == "user" && m.content.contains("SQLite + CRDT")),
        "expected user answer bubble in chat messages: {session_msgs:?}"
    );
    assert!(sink
        .events()
        .iter()
        .any(|ev| matches!(ev, OrchestratorEvent::QuestionResolved { question_id, .. } if question_id == &pq.id)));
}

fn blocker_worker_script(log: &std::path::Path) -> String {
    format!(
        r##"LOG='{log}'
for a in "$@"; do last="$a"; done
prompt="${{last#--print=}}"
echo "RUN cwd=$PWD" >> "$LOG"
case "$prompt" in
  *"- タイトル: Alpha パーツ"*)
    if echo "$prompt" | grep -q "JSON 形式"; then
      mkdir -p src
      printf '#!/bin/sh\necho "{{\\"ok\\":true}}"\n' > src/alpha.sh
      chmod +x src/alpha.sh
      echo "KANTOKU_SUMMARY: JSON 形式で Alpha パーツを実装しました"
    else
      echo "KANTOKU_QUESTION: Alpha の出力フォーマットは JSON 形式と YAML 形式のどちらにしますか？"
      echo "KANTOKU_OPTIONS: JSON 形式|YAML 形式"
    fi
    ;;
  *"- タイトル: Beta パーツ"*)
    mkdir -p src
    printf '#!/bin/sh\necho "beta ok"\n' > src/beta.sh
    chmod +x src/beta.sh
    echo "KANTOKU_SUMMARY: Beta パーツを並列で実装しました"
    ;;
esac
exit 0
"##,
        log = log.display()
    )
}

#[test]
fn worker_blocker_question_pauses_only_that_part_while_peer_runs_then_resumes_on_answer() {
    let e = E2e::new();
    let store = e.open_store();
    let project = e.project(&store);
    let signal = Arc::new(PartDecisionSignal::new());

    let script = blocker_worker_script(&e.log);
    for w in ["claude", "codex", "agy"] {
        write_script(&e.bin.join(w), &script);
    }
    let workers = WorkerSet::new()
        .with(ClaudeWorkerRunner::new(e.bin.join("claude").to_string_lossy()))
        .with(CodexWorkerRunner::new(e.bin.join("codex").to_string_lossy()))
        .with(AgyWorkerRunner::new(e.bin.join("agy").to_string_lossy()));

    let mut cfg = e.config();
    cfg.clarify_before_plan = false;
    cfg.parallel_parts_mode = true;
    cfg.max_parallel_workers = 2;
    cfg.require_part_approval = false;
    cfg.daihon_watch_after_plan = false;

    let brain: Arc<dyn kantoku_core::llm::OverseerBrain> = Arc::new(MockOverseerBrain::with_plan(draft_with_assumptions()));
    let orch = Orchestrator::new(store.clone(), brain.clone(), workers.clone(), cfg.clone())
        .with_part_signal(signal.clone());
    let plan = orch
        .handle_message(&project.id, None, "Alpha と Beta を並列実装して欲しい")
        .unwrap()
        .plan
        .unwrap();
    let plan_id = plan.id.clone();

    // Run autonomous execution on a background thread.
    let store_bg = store.clone();
    let cfg_bg = cfg.clone();
    let signal_bg = signal.clone();
    let plan_id_bg = plan_id.clone();
    let handle = std::thread::spawn(move || {
        let bg = Orchestrator::new(store_bg, brain, workers, cfg_bg).with_part_signal(signal_bg);
        bg.approve_and_run_plan(&plan_id_bg).unwrap()
    });

    // Wait until Beta is already Merged while Alpha is paused in NeedsInput!
    let deadline = Instant::now() + Duration::from_secs(15);
    let qid = loop {
        assert!(Instant::now() < deadline, "timed out waiting for Alpha NeedsInput & Beta Merged");
        let current = store.lock().unwrap().get_plan(&plan_id).unwrap();
        let d = PlanDetails::from_plan(&current);
        let alpha = d.parts.iter().find(|p| p.part_key == "part-alpha").unwrap();
        let beta = d.parts.iter().find(|p| p.part_key == "part-beta").unwrap();
        if alpha.status == PartStatus::NeedsInput && beta.status == PartStatus::Merged {
            assert!(alpha
                .blocker_question
                .as_deref()
                .unwrap_or("")
                .contains("出力フォーマット"));
            break alpha.pending_question_id.clone().expect("pending_question_id set");
        }
        std::thread::sleep(Duration::from_millis(50));
    };

    // Answer the blocker question -> Alpha resumes in its worktree and completes!
    orch.resolve_pending_question(
        &qid,
        &[ClarificationAnswerInput {
            question_id: "q1".into(),
            answer: "JSON 形式".into(),
        }],
        false,
        "ui",
    )
    .unwrap();

    let outcome = handle.join().unwrap();
    assert_eq!(outcome.plan.status, "completed", "{:?}", outcome.failure);
    let final_details = PlanDetails::from_plan(&outcome.plan);
    assert!(final_details.parts.iter().all(|p| p.status == PartStatus::Merged));
    assert!(e.root.join("src/alpha.sh").is_file());
    assert!(e.root.join("src/beta.sh").is_file());
    let alpha_content = std::fs::read_to_string(e.root.join("src/alpha.sh")).unwrap();
    assert!(alpha_content.contains("ok"));
}

#[derive(Default)]
struct MockNtfyState {
    published: Vec<serde_json::Value>,
    poll_lines: Vec<String>,
}

fn read_http_request(stream: &mut std::net::TcpStream) -> Option<(String, String)> {
    let mut data = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        data.extend_from_slice(&chunk[..n]);
        if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let head = String::from_utf8_lossy(&data[..header_end]).to_string();
    let content_len: usize = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    while data.len() < header_end + content_len {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            break;
        }
        data.extend_from_slice(&chunk[..n]);
    }
    let body = String::from_utf8_lossy(&data[header_end..(header_end + content_len).min(data.len())]).to_string();
    Some((head, body))
}

fn spawn_mock_ntfy_server(state: Arc<Mutex<MockNtfyState>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let Some((head, body)) = read_http_request(&mut stream) else {
                continue;
            };
            let first_line = head.lines().next().unwrap_or("");
            if first_line.starts_with("POST ") {
                if let Ok(json) = serde_json::from_str::<serde_json::Value>(&body) {
                    state.lock().unwrap().published.push(json);
                }
                let resp = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"id\":\"ok\"}";
                let _ = stream.write_all(resp.as_bytes());
            } else if first_line.starts_with("GET ") {
                let payload = {
                    let guard = state.lock().unwrap();
                    guard.poll_lines.join("\n")
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    payload.len(),
                    payload
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        }
    });
    format!("http://{addr}")
}

#[test]
fn two_way_ntfy_server_receives_question_and_applies_phone_replies_for_question_and_part_review() {
    let e = E2e::new();
    let ntfy_state = Arc::new(Mutex::new(MockNtfyState::default()));
    let ntfy_url = spawn_mock_ntfy_server(ntfy_state.clone());

    let brain: Arc<dyn kantoku_core::llm::OverseerBrain> = Arc::new(
        MockOverseerBrain::with_plan(draft_with_assumptions()).with_clarification(six_question_clarify()),
    );
    let mem = MemoryStore::open(&e.db).unwrap();
    let state = AppState::new(mem, &e.state_dir)
        .with_overrides(Some(brain), Some(e.cli_workers()));
    let project = state
        .create_project("ntfy-demo", Some(&e.root.to_string_lossy()), None)
        .unwrap();

    // Configure ntfy settings pointing at our local mock server.
    state
        .update_settings(&serde_json::json!({
            "clarify_before_plan": true,
            "parallel_parts_mode": true,
            "notify": {
                "enabled": true,
                "ntfy_url": ntfy_url,
                "topic": "kantoku-test-topic",
                "on_question": true,
                "on_part_review": true,
                "on_daihon_pass": true
            }
        }))
        .unwrap();

    // 1. Test notification reaches mock ntfy server with `kantoku-out` tag.
    let test_msg = state.send_test_notification().unwrap();
    assert!(test_msg.contains("kantoku-test-topic"));
    {
        let pub_list = &ntfy_state.lock().unwrap().published;
        assert_eq!(pub_list.len(), 1);
        assert_eq!(pub_list[0]["topic"], "kantoku-test-topic");
        assert!(pub_list[0]["tags"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t == "kantoku-out"));
    }

    // 2. Dev request opens a 6-question clarification and publishes it asynchronously to ntfy.
    let chat = state
        .send_message(&project.id, None, "同期機能を作って欲しい", Arc::new(NullSink))
        .unwrap();
    let pq = chat.pending_question.expect("clarification opened");
    assert_eq!(pq.questions.len(), 6);

    // Wait briefly for async push notification thread to reach mock ntfy server.
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if ntfy_state.lock().unwrap().published.len() >= 2 {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for clarification ntfy publish");
        std::thread::sleep(Duration::from_millis(25));
    }

    // 3. Mock phone replies: include an echo message with `kantoku-out` (MUST be ignored!)
    //    plus a real reply `KANTOKU_REPLY <qid> recommended`.
    let now_ts = chrono::Utc::now().timestamp();
    {
        let mut g = ntfy_state.lock().unwrap();
        g.poll_lines.push(
            serde_json::json!({
                "id": "echo-1",
                "time": now_ts,
                "event": "message",
                "topic": "kantoku-test-topic",
                "message": "おすすめ",
                "tags": ["kantoku-out"]
            })
            .to_string(),
        );
        g.poll_lines.push(
            serde_json::json!({
                "id": "phone-1",
                "time": now_ts + 1,
                "event": "message",
                "topic": "kantoku-test-topic",
                "message": format!("KANTOKU_REPLY {} recommended", pq.id),
                "tags": []
            })
            .to_string(),
        );
    }

    let mut seen = HashSet::new();
    let applied = state
        .poll_ntfy_replies_once(now_ts - 5, &mut seen, Arc::new(NullSink))
        .unwrap();
    assert_eq!(applied, 1);
    assert!(state.list_pending_questions(Some(&project.id)).unwrap().is_empty());

    // Plan was generated from the smartphone reply!
    let plan = state.get_active_plan(&project.id).unwrap().expect("plan created via ntfy reply");
    assert_eq!(plan.status, "planning");

    // 4. Simulate a review_pending part and approve it via a natural smartphone "OK" reply.
    {
        let guard = state.memory.lock().unwrap();
        let mut details = PlanDetails::from_plan(&plan);
        details.parts[0].status = PartStatus::ReviewPending;
        guard
            .set_plan_details(&plan.id, &details.to_json())
            .unwrap();
        guard.set_plan_status(&plan.id, "executing").unwrap();
    }
    ntfy_state.lock().unwrap().poll_lines.push(
        serde_json::json!({
            "id": "phone-ok-1",
            "time": now_ts + 2,
            "event": "message",
            "topic": "kantoku-test-topic",
            "message": "OK",
            "tags": []
        })
        .to_string(),
    );
    let applied_ok = state
        .poll_ntfy_replies_once(now_ts - 5, &mut seen, Arc::new(NullSink))
        .unwrap();
    assert_eq!(applied_ok, 1);
    let updated_plan = state.memory.lock().unwrap().get_plan(&plan.id).unwrap();
    let updated_details = PlanDetails::from_plan(&updated_plan);
    assert_eq!(updated_details.parts[0].status, PartStatus::Approved);
}

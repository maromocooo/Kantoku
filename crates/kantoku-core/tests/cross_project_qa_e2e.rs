//! Scenario `kantoku-cross-project-memory-qa` (02) Steps 3–4 and
//! `kantoku-overseer-e2e-dev-persistent-memory` (03) Step 3, through the
//! orchestrator's single chat entry point.

mod common;

use std::sync::{Arc, Mutex};

use common::e2e::E2e;
use common::{seed, write_script};
use kantoku_core::llm::{CliCompleter, CliOverseerBrain, DeterministicBrain, MockOverseerBrain, OverseerBrain};
use kantoku_core::memory::{HitKind, MemoryStore, NewDecision};
use kantoku_core::orchestrator::{Intent, Orchestrator, OrchestratorConfig, OverseerContext};
use kantoku_core::settings::{BrainSettings, CliKind};
use kantoku_core::workers::WorkerSet;

fn orch(store: Arc<Mutex<MemoryStore>>, brain: Arc<dyn OverseerBrain>, state: &std::path::Path) -> Orchestrator {
    let mut config = OrchestratorConfig::new(state);
    config.daihon_binary = "/nonexistent/daihon".into();
    Orchestrator::new(store, brain, WorkerSet::new(), config)
}

// ---------------------------------------------------------------------------
// 02 Step 3: 出典プロジェクトと文脈を含めた正確な回答生成
// ---------------------------------------------------------------------------

/// s3-c1: the answer states the meaning, the source project and record
/// reference, and the background — matching the stored record exactly, and
/// not mixing in the same-named term of the current project.
#[test]
fn s3_c1_answer_has_meaning_source_and_background_from_records() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Mutex::new(MemoryStore::open_in_memory().unwrap()));
    let s = seed(&store.lock().unwrap());
    let o = orch(store.clone(), Arc::new(DeterministicBrain::new()), dir.path());

    // Working in Kantoku, asking about seguito.
    let resp = o
        .handle_message(&s.kantoku.id, None, "seguito プロジェクトのト書きってどういう意味だっけ？")
        .unwrap();
    assert_eq!(resp.intent, Intent::MemoryQuestion);
    let qa = resp.qa.unwrap();
    assert!(qa.found);
    let term = store.lock().unwrap().find_term(&s.seguito.id, "ト書き").unwrap().unwrap();
    // meaning / source project / record reference / background
    assert!(qa.answer.contains(&term.meaning), "{}", qa.answer);
    assert!(qa.answer.contains("プロジェクト「seguito」"));
    assert!(qa.answer.contains(term.source_ref.as_deref().unwrap()));
    assert!(qa.answer.contains(term.context.as_deref().unwrap()));
    assert!(qa.answer.contains("背景・文脈"));
    // Kantoku's own 「ト書き」 is a different concept and must not leak in.
    assert!(!qa.answer.contains("補足の演出指示"));
    assert_eq!(qa.projects, ["seguito"]);
    let c = qa.citations.iter().find(|c| c.record_id == term.id).expect("term cited");
    assert_eq!((c.kind, c.project_id.as_str()), (HitKind::Term, s.seguito.id.as_str()));
    assert_eq!(c.session_id.as_deref(), Some(s.seguito_session.id.as_str()));
    assert!(qa.citations.iter().all(|c| c.project_id == s.seguito.id));

    // Decision background ("why") from another project.
    let resp = o
        .handle_message(&s.kantoku.id, None, "seguito でシナリオを親とト書きに分割した理由は？")
        .unwrap();
    let qa = resp.qa.unwrap();
    let decision = &store.lock().unwrap().list_decisions(&s.seguito.id).unwrap()[0];
    assert!(qa.answer.contains(&decision.conclusion));
    assert!(qa.answer.contains(decision.rationale.as_deref().unwrap()));
    assert!(qa.answer.contains("file:docs/adr/0003-togaki.md"));
    assert!(qa.citations.iter().any(|c| c.record_id == decision.id && c.kind == HitKind::Decision));
}

/// s3-c1: a term defined in several projects is answered per project, each
/// with its own source.
#[test]
fn s3_c1_same_term_in_two_projects_is_answered_per_project() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Mutex::new(MemoryStore::open_in_memory().unwrap()));
    let s = seed(&store.lock().unwrap());
    let o = orch(store.clone(), Arc::new(DeterministicBrain::new()), dir.path());
    let qa = o
        .handle_message(&s.istesso.id, None, "ト書きってどういう意味だっけ？")
        .unwrap()
        .qa
        .unwrap();
    assert!(qa.answer.contains("複数のプロジェクト"));
    assert!(qa.answer.contains("### プロジェクト「seguito」"));
    assert!(qa.answer.contains("### プロジェクト「Kantoku」"));
    assert!(qa.answer.contains("親シナリオに付随する枝葉の条件や派生ユースケース"));
    assert!(qa.answer.contains("俯瞰エージェントが作業エージェントへ渡す補足の演出指示"));
    let mut projects = qa.projects.clone();
    projects.sort();
    assert_eq!(projects, ["Kantoku", "seguito"]);
}

/// s3-c2: unknown projects / terms get an honest "no record" answer without
/// invented content, and the brain is not even asked to compose one.
#[test]
fn s3_c2_missing_records_are_never_fabricated() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Mutex::new(MemoryStore::open_in_memory().unwrap()));
    let s = seed(&store.lock().unwrap());
    let brain = Arc::new(MockOverseerBrain::new());
    let o = orch(store.clone(), brain.clone(), dir.path());

    let stored: Vec<String> = {
        let st = store.lock().unwrap();
        st.list_all_terms().unwrap().into_iter().map(|t| t.meaning).collect()
    };
    for q in [
        "zzz プロジェクトのフガってどういう意味？",
        "seguito プロジェクトのワープ航法ってどういう意味だっけ？",
    ] {
        let resp = o.handle_message(&s.kantoku.id, None, q).unwrap();
        assert_eq!(resp.intent, Intent::MemoryQuestion);
        let qa = resp.qa.unwrap();
        assert!(!qa.found, "{q}");
        assert!(qa.citations.is_empty());
        assert!(qa.answer.contains("見つかりませんでした"));
        assert!(qa.answer.contains("推測でお答えすることは控えます"));
        assert!(qa.answer.contains("用語: 〇〇 = 意味"), "offers to record it");
        for m in &stored {
            assert!(!qa.answer.contains(m.as_str()), "fabricated from unrelated record: {m}");
        }
    }
    let unknown = o
        .handle_message(&s.kantoku.id, None, "zzz プロジェクトのフガってどういう意味？")
        .unwrap()
        .qa
        .unwrap();
    assert_eq!(unknown.unknown_project.as_deref(), Some("zzz"));
    assert!(unknown.answer.contains("プロジェクト「zzz」は記録にありません"));
    assert!(brain.qa_requests.lock().unwrap().is_empty(), "brain must not be asked without records");
}

/// s3-c1 with the real CLI brain path: the LLM's answer is kept only when it
/// cites real record ids; a fabricated citation is replaced by the grounded
/// rendering.
#[test]
fn s3_c1_cli_brain_answers_are_checked_against_citations() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Mutex::new(MemoryStore::open_in_memory().unwrap()));
    let s = seed(&store.lock().unwrap());
    let term = store.lock().unwrap().find_term(&s.seguito.id, "ト書き").unwrap().unwrap();

    let make_brain = |answer_json: &str, name: &str| {
        let script = dir.path().join(name);
        let reply = dir.path().join(format!("{name}.json"));
        std::fs::write(&reply, answer_json).unwrap();
        // Reads the prompt from stdin (like `claude -p`) and records it.
        write_script(
            &script,
            &format!(
                "cat > '{}.prompt'\necho '考えました:'\ncat '{}'",
                script.display(),
                reply.display()
            ),
        );
        let mut b = BrainSettings {
            cli_kind: CliKind::Claude,
            cli_binary: script.to_string_lossy().into_owned(),
            ..Default::default()
        };
        b.cli_timeout_secs = 10;
        let mut c = CliCompleter::from_settings(&b);
        c.scratch_dir = dir.path().join("scratch");
        (Arc::new(CliOverseerBrain::new(c)), script)
    };

    // Grounded LLM answer citing the real record → kept.
    let (brain, script) = make_brain(
        &format!(
            r#"{{"answer": "seguito の「ト書き」は親シナリオに付随する枝葉の条件です（出典: file:docs/glossary.md#togaki）。", "cited_record_ids": ["{}"]}}"#,
            term.id
        ),
        "llm-ok",
    );
    let o = orch(store.clone(), brain, dir.path());
    let qa = o
        .handle_message(&s.kantoku.id, None, "seguito プロジェクトのト書きってどういう意味だっけ？")
        .unwrap()
        .qa
        .unwrap();
    assert!(qa.answer.starts_with("seguito の「ト書き」は"));
    assert_eq!(qa.citations.len(), 1);
    assert_eq!(qa.citations[0].record_id, term.id);
    // The clean session only received the question and the found records.
    let prompt = std::fs::read_to_string(format!("{}.prompt", script.display())).unwrap();
    assert!(prompt.contains(&term.id) && prompt.contains("seguito プロジェクトのト書き"));
    assert!(!prompt.contains("バッチ境界"), "unrelated project memory leaked into the prompt");

    // Fabricated citation → replaced by the grounded answer.
    let (brain, _) = make_brain(
        r#"{"answer": "ト書きとは宇宙船の航法装置です。", "cited_record_ids": ["made-up-id"]}"#,
        "llm-bad",
    );
    let o = orch(store.clone(), brain, dir.path());
    let qa = o
        .handle_message(&s.kantoku.id, None, "seguito プロジェクトのト書きってどういう意味だっけ？")
        .unwrap()
        .qa
        .unwrap();
    assert!(!qa.answer.contains("宇宙船"));
    assert!(qa.answer.contains(&term.meaning));
    assert!(qa.citations.iter().all(|c| c.record_id != "made-up-id"));
}

// ---------------------------------------------------------------------------
// 02 Step 4: 別プロジェクト作業中・再起動後の E2E 記憶参照
// ---------------------------------------------------------------------------

/// s4-c1: record a term in project A, restart, work on project B (with an
/// active plan), ask about A's term → accurate sourced answer, and B's plan,
/// memories and overseer context are untouched.
#[test]
fn s4_c1_qa_after_restart_does_not_touch_project_b_context() {
    let e = E2e::new();
    let source_message_id;
    // --- process 1: conversation in project A records memory -----------
    {
        let store = e.open_store();
        let st = store.lock().unwrap();
        let a = st.upsert_project("seguito", None, Some("台本管理")).unwrap();
        let sa = st.start_session(&a.id, Some("用語整理")).unwrap();
        let out = st
            .ingest_message(
                &sa.id,
                "user",
                "用語: 台本差分 = 前回の見張り実行から変わったシナリオ記述のこと\n決定: 台本差分だけを見張り役に渡す\n理由: 見張りのトークン消費を抑えるため",
            )
            .unwrap();
        assert_eq!((out.terms.len(), out.decisions.len()), (1, 1));
        source_message_id = out.message.id.clone();
    } // app exits

    // --- process 2: working on project B ---------------------------------
    let store = e.open_store();
    let b = e.project(&store);
    let brain = Arc::new(MockOverseerBrain::with_plan(common::e2e::greet_plan()));
    let o = e.orchestrator(store.clone(), brain.clone(), Arc::new(kantoku_core::orchestrator::NullSink));
    let planned = o.handle_message(&b.id, None, common::e2e::REQUEST).unwrap();
    let plan_before = planned.plan.clone().unwrap();
    let ctx_before = o.overseer_context(&plan_before.id).unwrap();
    let dump_before = std::fs::read_to_string(o.context_dump_path(&plan_before.id)).unwrap();
    let (b_decisions, b_terms) = {
        let st = store.lock().unwrap();
        (st.list_decisions(&b.id).unwrap(), st.list_terms(&b.id).unwrap())
    };

    let resp = o
        .handle_message(&b.id, Some(&planned.session_id), "seguito プロジェクトの台本差分ってどういう意味だっけ？")
        .unwrap();
    assert_eq!(resp.intent, Intent::MemoryQuestion);
    let qa = resp.qa.unwrap();
    assert!(qa.found);
    assert!(qa.answer.contains("前回の見張り実行から変わったシナリオ記述のこと"));
    assert!(qa.answer.contains("プロジェクト「seguito」"));
    assert!(qa.answer.contains(&format!("message:{source_message_id}")));
    assert!(qa.citations.iter().all(|c| c.project_name == "seguito"));

    // Project B's work context is exactly as before.
    let st = store.lock().unwrap();
    assert_eq!(st.get_plan(&plan_before.id).unwrap(), plan_before);
    assert_eq!(st.list_decisions(&b.id).unwrap(), b_decisions);
    assert_eq!(st.list_terms(&b.id).unwrap(), b_terms);
    drop(st);
    assert_eq!(o.overseer_context(&plan_before.id).unwrap(), ctx_before);
    assert_eq!(std::fs::read_to_string(o.context_dump_path(&plan_before.id)).unwrap(), dump_before);
    assert_eq!(o.active_plan(&b.id).unwrap().unwrap().id, plan_before.id);
    assert_eq!(o.active_plan(&b.id).unwrap().unwrap().status, "planning");

    // The Q&A exchange is kept in the chat as `qa` and is excluded from the
    // conversation fed into later planning.
    let msgs = store.lock().unwrap().list_messages(&planned.session_id).unwrap();
    let kinds: Vec<_> = msgs.iter().map(|m| m.kind.as_str()).collect();
    assert_eq!(kinds, ["chat", "plan", "qa", "qa"]);
    o.handle_message(&b.id, Some(&planned.session_id), "README は英語でお願いします").unwrap();
    let last_req = brain.plan_requests.lock().unwrap().last().unwrap().clone();
    assert!(last_req
        .conversation
        .iter()
        .all(|(_, c)| !c.contains("台本差分ってどういう意味") && !c.contains("前回の見張り実行から変わった")));
    assert!(last_req.request.contains("README は英語"), "refinement keeps original request");
    assert!(last_req.request.contains(common::e2e::REQUEST));
}

// ---------------------------------------------------------------------------
// 03 Step 3: 永続記憶を活かした設計判断・会話への反映
// ---------------------------------------------------------------------------

/// s3-c1 (persistent memory): decisions agreed in a past session and a
/// similar decision of another project are reflected in a new plan after a
/// restart, each with its origin (project / session / record), and the
/// overseer can explain the history when asked.
#[test]
fn persistent_memory_s3_c1_past_decisions_shape_new_plans_and_answers() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("kantoku.db");
    let (past_session, past_decision_id, other_decision_id) = {
        let st = MemoryStore::open(&db).unwrap();
        let k = st.upsert_project("Kantoku", None, None).unwrap();
        let other = st.upsert_project("istesso", None, None).unwrap();
        let s1 = st.start_session(&k.id, Some("設計相談")).unwrap();
        let out = st
            .ingest_message(
                &s1.id,
                "assistant",
                "決定: 設定の永続化は SQLite の settings テーブルに保存する\n理由: 記憶 DB と同じファイルでバックアップが一度で済む",
            )
            .unwrap();
        st.end_session(&s1.id).unwrap();
        let od = st
            .record_decision(NewDecision {
                project_id: other.id.clone(),
                session_id: None,
                title: "設定の永続化を環境変数から設定ファイルへ移行".into(),
                conclusion: "設定は JSON ファイルに保存し、環境変数は上書きにのみ使う".into(),
                rationale: Some("運用者ごとの差分を管理しやすくするため".into()),
                tradeoffs: None,
                source_ref: Some("file:docs/adr/0007-settings.md".into()),
            })
            .unwrap();
        (s1.id, out.decisions[0].id.clone(), od.id)
    }; // restart

    let store = Arc::new(Mutex::new(MemoryStore::open(&db).unwrap()));
    let kantoku = store.lock().unwrap().find_project_by_name("Kantoku").unwrap().unwrap();
    let o = orch(store.clone(), Arc::new(DeterministicBrain::new()), dir.path());
    let resp = o
        .handle_message(&kantoku.id, None, "設定画面で API キーを保存できる機能が欲しい。設定の永続化も必要")
        .unwrap();
    assert_eq!(resp.intent, Intent::DevRequest);
    assert_ne!(resp.session_id, past_session, "new session after restart");
    let plan = resp.plan.unwrap();
    let details = kantoku_core::orchestrator::PlanDetails::from_plan(&plan);

    // Both memories were fed into planning with provenance kept apart.
    let mine = details
        .related_memories
        .iter()
        .find(|m| m.record_id == past_decision_id)
        .expect("past-session decision recalled");
    assert!(mine.is_current_project);
    assert_eq!(mine.session_id.as_deref(), Some(past_session.as_str()));
    let theirs = details
        .related_memories
        .iter()
        .find(|m| m.record_id == other_decision_id)
        .expect("other project's decision recalled");
    assert!(!theirs.is_current_project);
    assert_eq!(theirs.project_name, "istesso");

    // Reflected in the plan and the reply, with origin.
    let approach = plan.approach.unwrap();
    assert!(approach.contains("過去の設計判断を踏襲"), "{approach}");
    assert!(approach.contains("SQLite の settings テーブルに保存する"));
    assert!(approach.contains(&past_session), "mentions the past session");
    assert!(approach.contains("他プロジェクト「istesso」の設計判断を参考（このプロジェクトの決定ではない）"));
    assert!(approach.contains("file:docs/adr/0007-settings.md"));
    assert!(resp.reply.content.contains("参照した過去の判断・用語"));
    assert!(plan.steps[0].instructions.as_deref().unwrap().contains("過去の判断との一貫性"));

    // Handed to workers through the persistent context.
    let ctx: OverseerContext = o.overseer_context(&plan.id).unwrap();
    let rendered = ctx.render_prompt();
    assert!(rendered.contains("SQLite の settings テーブルに保存する"));
    assert!(rendered.contains("他プロジェクト（参考情報）"));

    // And the overseer can explain how the decision came about.
    let qa = o
        .handle_message(&kantoku.id, Some(&resp.session_id), "設定の永続化を SQLite にした理由は？")
        .unwrap()
        .qa
        .unwrap();
    assert!(qa.answer.contains("記憶 DB と同じファイルでバックアップが一度で済む"));
    assert!(qa.answer.contains("プロジェクト「Kantoku」"));
    assert!(qa.answer.contains(&past_session));
}

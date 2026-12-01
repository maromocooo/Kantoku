//! Togaki `kantoku-overseer-e2e-dev-persistent-memory` (03), Steps 1–2.

mod common;

use common::seed;
use kantoku_core::memory::{HitKind, MemoryError, MemoryStore, NewDecision, NewTerm};

// ---------------------------------------------------------------------------
// Step 1: 対話・設計判断・用語のローカル DB への構造化永続保存
// ---------------------------------------------------------------------------

/// s1-c1: dialogue, planning and design agreements are stored with project
/// and session ids in SQLite and read back intact after a restart.
#[test]
fn s1_c1_dialogue_plan_and_agreements_persist_across_restart() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("nested/dir/kantoku.db"); // parent dirs are created

    let (project_id, session_id, plan_id, messages, decisions, terms) = {
        let store = MemoryStore::open(&db).unwrap();
        let project = store
            .upsert_project("Kantoku", Some("/work/kantoku"), None)
            .unwrap();
        let session = store
            .start_session(&project.id, Some("初回プランニング"))
            .unwrap();

        store
            .ingest_message(&session.id, "user", "Claude Desktop 風のチャットアプリが欲しい")
            .unwrap();
        store
            .ingest_message(
                &session.id,
                "assistant",
                "決定: UI は Tauri v2 + React で作る\n理由: macOS ネイティブ配布と Web 技術の両立\nトレードオフ: Rust と TypeScript の二言語になる\n用語: 俯瞰エージェント = ユーザーとの唯一の対話窓口",
            )
            .unwrap();
        store
            .ingest_message(&session.id, "user", "それで合意します。永続化は SQLite に決めました。")
            .unwrap();
        let plan = store
            .create_plan(
                &project.id,
                Some(&session.id),
                "チャットアプリを作る",
                &["スキャフォールド", "永続記憶", "グラフ"],
            )
            .unwrap();
        store.set_plan_status(&plan.id, "approved").unwrap();
        store.end_session(&session.id).unwrap();

        let messages = store.list_messages(&session.id).unwrap();
        let decisions = store.list_decisions(&project.id).unwrap();
        let terms = store.list_terms(&project.id).unwrap();
        (project.id, session.id, plan.id, messages, decisions, terms)
    };

    // --- process restart ---
    let store = MemoryStore::open(&db).unwrap();
    assert_eq!(store.list_messages(&session_id).unwrap(), messages);
    assert_eq!(messages.len(), 3);
    assert!(messages.iter().all(|m| m.project_id == project_id && m.session_id == session_id));

    let reloaded = store.list_decisions(&project_id).unwrap();
    assert_eq!(reloaded, decisions);
    assert_eq!(reloaded.len(), 2, "{reloaded:?}");
    let tauri = reloaded.iter().find(|d| d.conclusion.contains("Tauri")).unwrap();
    assert_eq!(tauri.rationale.as_deref(), Some("macOS ネイティブ配布と Web 技術の両立"));
    assert_eq!(tauri.tradeoffs.as_deref(), Some("Rust と TypeScript の二言語になる"));
    assert_eq!(tauri.session_id.as_deref(), Some(session_id.as_str()));
    assert!(reloaded.iter().any(|d| d.conclusion.contains("SQLite")));

    assert_eq!(store.list_terms(&project_id).unwrap(), terms);
    assert_eq!(terms[0].term, "俯瞰エージェント");

    let plan = store.get_plan(&plan_id).unwrap();
    assert_eq!(plan.status, "approved");
    assert_eq!(plan.steps.len(), 3);
    assert_eq!(plan.session_id.as_deref(), Some(session_id.as_str()));
    assert!(store.get_session(&session_id).unwrap().ended_at.is_some());
}

/// s1-c2: two projects × two sessions in one DB are separated by metadata;
/// same-named terms never overwrite each other, cross-project writes fail.
#[test]
fn s1_c2_projects_and_sessions_are_isolated_in_one_db() {
    let store = MemoryStore::open_in_memory().unwrap();
    let a = store.upsert_project("alpha", None, None).unwrap();
    let b = store.upsert_project("beta", None, None).unwrap();
    let a1 = store.start_session(&a.id, Some("a1")).unwrap();
    let a2 = store.start_session(&a.id, Some("a2")).unwrap();
    let b1 = store.start_session(&b.id, Some("b1")).unwrap();
    let b2 = store.start_session(&b.id, Some("b2")).unwrap();

    for (session, text) in [(&a1, "a1-msg"), (&a2, "a2-msg"), (&b1, "b1-msg"), (&b2, "b2-msg")] {
        store.append_message(&session.id, "user", text).unwrap();
    }
    for (project, session, meaning) in [
        (&a, &a1, "alpha の意味 v1"),
        (&b, &b1, "beta の意味 v1"),
        (&a, &a2, "alpha の意味 v2"),
    ] {
        store
            .upsert_term(NewTerm {
                project_id: project.id.clone(),
                session_id: Some(session.id.clone()),
                term: "キャッシュ層".into(),
                meaning: meaning.into(),
                ..Default::default()
            })
            .unwrap();
    }

    let at = store.find_term(&a.id, "キャッシュ層").unwrap().unwrap();
    let bt = store.find_term(&b.id, "キャッシュ層").unwrap().unwrap();
    assert_eq!(at.meaning, "alpha の意味 v2");
    assert_eq!(at.session_id.as_deref(), Some(a2.id.as_str()));
    assert_eq!(bt.meaning, "beta の意味 v1");
    assert_eq!(bt.session_id.as_deref(), Some(b1.id.as_str()));

    let a_sessions: Vec<_> = store.list_sessions(&a.id).unwrap().into_iter().map(|s| s.id).collect();
    assert_eq!(a_sessions, vec![a1.id.clone(), a2.id.clone()]);
    assert_eq!(store.list_messages(&a2.id).unwrap()[0].content, "a2-msg");
    let a_msgs: Vec<_> = store
        .list_project_messages(&a.id)
        .unwrap()
        .into_iter()
        .map(|m| m.content)
        .collect();
    assert_eq!(a_msgs, vec!["a1-msg", "a2-msg"]);

    // Writing a record for project A with a session of project B is refused.
    let err = store
        .record_decision(NewDecision {
            project_id: a.id.clone(),
            session_id: Some(b2.id.clone()),
            title: "混線".into(),
            conclusion: "されてはいけない".into(),
            ..Default::default()
        })
        .unwrap_err();
    assert!(matches!(err, MemoryError::ProjectMismatch { .. }));
    let err = store
        .upsert_term(NewTerm {
            project_id: b.id.clone(),
            session_id: Some(a1.id.clone()),
            term: "キャッシュ層".into(),
            meaning: "上書き".into(),
            ..Default::default()
        })
        .unwrap_err();
    assert!(matches!(err, MemoryError::ProjectMismatch { .. }));
    assert_eq!(store.get_term(&bt.id).unwrap().meaning, "beta の意味 v1");
    assert!(store.create_plan(&a.id, Some(&b1.id), "x", &[]).is_err());
}

// ---------------------------------------------------------------------------
// Step 2: 過去セッション・別プロジェクト横断での関連コンテキスト検索と参照
// ---------------------------------------------------------------------------

/// s2-c1: after a restart (new session) or after switching project, the
/// overseer retrieves related decisions / terms from past sessions and from
/// other projects.
#[test]
fn s2_c1_recall_from_past_sessions_and_other_projects_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("kantoku.db");
    let (kantoku_id, seguito_id, past_session_id) = {
        let store = MemoryStore::open(&db).unwrap();
        let s = seed(&store);
        (s.kantoku.id, s.seguito.id, s.kantoku_session.id)
    };

    // New process, new session in Kantoku.
    let store = MemoryStore::open(&db).unwrap();
    let new_session = store.start_session(&kantoku_id, Some("翌日")).unwrap();
    store
        .append_message(&new_session.id, "user", "記憶の保存先をどうするか再確認したい")
        .unwrap();

    let bundle = store
        .recall_for_project(&kantoku_id, "SQLite の永続記憶の方針を確認したい", 10)
        .unwrap();
    let past = bundle
        .current
        .iter()
        .find(|h| h.kind == HitKind::Decision)
        .expect("past-session decision recalled");
    assert_eq!(past.title, "永続記憶に SQLite を採用");
    assert_eq!(past.session_id.as_deref(), Some(past_session_id.as_str()));
    assert_ne!(past.session_id.as_deref(), Some(new_session.id.as_str()));

    // Switched to seguito: Kantoku's related decision is offered from the other project.
    let bundle = store
        .recall_for_project(&seguito_id, "俯瞰エージェントの記憶は SQLite にする？", 10)
        .unwrap();
    assert!(bundle
        .other_projects
        .iter()
        .any(|h| h.project_id == kantoku_id && h.title == "永続記憶に SQLite を採用"));
    assert!(bundle
        .other_projects
        .iter()
        .any(|h| h.project_id == kantoku_id && h.title == "俯瞰エージェント"));
}

/// s2-c2: other-project memories are kept separate from the current project,
/// weakly related ones are dropped, and every line of the prompt input carries
/// its source project / session.
#[test]
fn s2_c2_recall_keeps_other_projects_separate_and_relevant() {
    let store = MemoryStore::open_in_memory().unwrap();
    let s = seed(&store);
    // A seguito conversation that merely mentions ト書き in passing.
    store
        .append_message(&s.seguito_session.id, "user", "昨日ト書きの件で少し話した")
        .unwrap();
    // A weakly related istesso decision (only a passing word in the rationale).
    store
        .record_decision(NewDecision {
            project_id: s.istesso.id.clone(),
            session_id: None,
            title: "夜間バッチは 2 時に開始".into(),
            conclusion: "請求処理は深夜 2 時に開始する".into(),
            rationale: Some("ト書きとは無関係だが運用都合".into()),
            ..Default::default()
        })
        .unwrap();

    let bundle = store
        .recall_for_project(&s.kantoku.id, "ト書きをどう扱うか", 10)
        .unwrap();

    // Current project: Kantoku's own definition.
    assert!(!bundle.current.is_empty());
    assert!(bundle.current.iter().all(|h| h.project_id == s.kantoku.id));
    assert!(bundle.current.iter().any(|h| h.body.contains("演出指示")));

    // Other projects: seguito's strongly related records only.
    assert!(bundle.other_projects.iter().all(|h| h.project_id != s.kantoku.id));
    assert!(bundle
        .other_projects
        .iter()
        .any(|h| h.project_id == s.seguito.id && h.kind == HitKind::Term));
    assert!(
        bundle.other_projects.iter().all(|h| h.kind != HitKind::Message),
        "other-project chatter must not pollute the context"
    );
    assert!(
        bundle.other_projects.iter().all(|h| h.project_id != s.istesso.id),
        "weakly related istesso decision must be excluded: {:?}",
        bundle.other_projects
    );

    // Prompt input: current section first, provenance on every record line.
    let prompt = bundle.to_prompt_section();
    let cur = prompt.find("現在のプロジェクト「Kantoku」").unwrap();
    let other = prompt.find("他プロジェクトの関連記憶").unwrap();
    assert!(cur < other);
    let (current_part, other_part) = prompt.split_at(other);
    assert!(current_part.contains(&format!("project=Kantoku ({})", s.kantoku.id)));
    assert!(current_part.contains(&format!("session={}", s.kantoku_session.id)));
    assert!(!current_part.contains("project=seguito"));
    assert!(other_part.contains(&format!("project=seguito ({})", s.seguito.id)));
    assert!(other_part.contains("ref=file:docs/glossary.md#togaki"));
    for line in prompt.lines().filter(|l| l.starts_with("- [")) {
        assert!(line.contains("〔出典: project="), "missing provenance: {line}");
    }
}

#[test]
fn recall_with_no_related_memory_is_empty() {
    let store = MemoryStore::open_in_memory().unwrap();
    let s = seed(&store);
    let bundle = store
        .recall_for_project(&s.kantoku.id, "量子暗号の鍵配送", 10)
        .unwrap();
    assert!(bundle.is_empty());
    assert!(bundle.to_prompt_section().contains("（該当する記録なし）"));
    assert!(store.recall_for_project("missing", "x", 5).is_err());
}

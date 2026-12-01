//! Scenario `kantoku-cross-project-memory-qa` (02), Steps 1–2.

mod common;

use common::seed;
use kantoku_core::memory::{group_by_project, HitKind, MemoryStore, NewTerm};

// ---------------------------------------------------------------------------
// Step 1: 複数プロジェクトのコンテキストと意思決定記録の永続蓄積
// ---------------------------------------------------------------------------

/// s1-c1: records of 2+ projects are stored with project id, topic, background
/// context and source reference, and survive a process restart intact.
#[test]
fn s1_c1_multi_project_records_survive_restart_with_provenance() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("memory.db");

    let (seeded_ids, terms_before, decisions_before, messages_before) = {
        let store = MemoryStore::open(&db).unwrap();
        let s = seed(&store);
        store
            .append_message(&s.seguito_session.id, "user", "ト書きは親シナリオの枝葉として扱おう")
            .unwrap();
        let ids = (s.seguito.id.clone(), s.kantoku.id.clone(), s.istesso.id.clone());
        let terms = store.list_all_terms().unwrap();
        let decisions = store.list_all_decisions().unwrap();
        let messages = store.list_project_messages(&s.seguito.id).unwrap();
        (ids, terms, decisions, messages)
        // store dropped here: simulates the app process exiting
    };

    let store = MemoryStore::open(&db).unwrap();
    assert_eq!(store.list_projects().unwrap().len(), 3);
    assert_eq!(store.list_all_terms().unwrap(), terms_before);
    assert_eq!(store.list_all_decisions().unwrap(), decisions_before);
    assert_eq!(
        store.list_project_messages(&seeded_ids.0).unwrap(),
        messages_before
    );

    // Provenance is intact on every record.
    let seguito_term = store.find_term(&seeded_ids.0, "ト書き").unwrap().unwrap();
    assert_eq!(seguito_term.project_id, seeded_ids.0);
    assert!(seguito_term.session_id.is_some());
    assert_eq!(
        seguito_term.source_ref.as_deref(),
        Some("file:docs/glossary.md#togaki")
    );
    assert!(seguito_term.context.as_deref().unwrap().contains("P0"));
    let kantoku_decision = &store.list_decisions(&seeded_ids.1).unwrap()[0];
    assert_eq!(kantoku_decision.title, "永続記憶に SQLite を採用");
    assert!(kantoku_decision.rationale.is_some());
    assert!(kantoku_decision.tradeoffs.is_some());
    assert!(!kantoku_decision.created_at.is_empty());
    assert_eq!(store.list_terms(&seeded_ids.2).unwrap().len(), 1);
}

/// s1-c2: terms and decisions accumulate from normal conversation (and
/// explicit registration) and stay separated per project.
#[test]
fn s1_c2_conversation_accumulates_memory_without_cross_project_mixing() {
    let store = MemoryStore::open_in_memory().unwrap();
    let s = seed(&store);

    // Normal dialogue in each project; the overseer states agreements.
    let out_k = store
        .ingest_message(
            &s.kantoku_session.id,
            "assistant",
            "決定: 作業エージェントの選定は俯瞰エージェントが行う\n理由: 全体文脈を持つのは俯瞰エージェントだけだから\n用語: 作業エージェント = claude / codex / agy の CLI ランナー",
        )
        .unwrap();
    let out_s = store
        .ingest_message(
            &s.seguito_session.id,
            "user",
            "「作業エージェント」とは、seguito ではシナリオを検証する見張り役のことです。",
        )
        .unwrap();
    assert_eq!(out_k.decisions.len(), 1);
    assert_eq!(out_k.terms.len(), 1);
    assert_eq!(out_s.terms.len(), 1);

    let k_term = store.find_term(&s.kantoku.id, "作業エージェント").unwrap().unwrap();
    let s_term = store.find_term(&s.seguito.id, "作業エージェント").unwrap().unwrap();
    assert_ne!(k_term.id, s_term.id);
    assert_eq!(k_term.meaning, "claude / codex / agy の CLI ランナー");
    assert!(s_term.meaning.contains("見張り役"));
    assert_eq!(
        k_term.source_ref,
        Some(format!("message:{}", out_k.message.id))
    );

    // Updating seguito's term must not touch kantoku's same-named term.
    store
        .upsert_term(NewTerm {
            project_id: s.seguito.id.clone(),
            term: "作業エージェント".into(),
            meaning: "seguito の見張り役（更新）".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        store.get_term(&k_term.id).unwrap().meaning,
        "claude / codex / agy の CLI ランナー"
    );
    assert_eq!(store.get_term(&s_term.id).unwrap().meaning, "seguito の見張り役（更新）");

    // Each project only sees its own decisions.
    assert!(store
        .list_decisions(&s.seguito.id)
        .unwrap()
        .iter()
        .all(|d| d.project_id == s.seguito.id));
    assert_eq!(store.list_decisions(&s.kantoku.id).unwrap().len(), 2);
    assert!(store.list_decisions(&s.istesso.id).unwrap().is_empty());
}

// ---------------------------------------------------------------------------
// Step 2: 自然言語質問からのプロジェクト横断検索と根拠の特定
// ---------------------------------------------------------------------------

/// s2-c1: 「xxx プロジェクトの xxx ってどういう意味だっけ？」 finds the named
/// project's record even while working in a different project.
#[test]
fn s2_c1_named_project_question_finds_that_projects_record() {
    let store = MemoryStore::open_in_memory().unwrap();
    let s = seed(&store);
    // The user is currently working in Kantoku; the question is about seguito.
    let _current = &s.kantoku;

    for question in [
        "`seguito` プロジェクトの `ト書き` ってどういう意味だっけ？",
        "seguitoプロジェクトのト書きってどういう意味だっけ?",
        "ＳＥＧＵＩＴＯ　プロジェクトの「ト書き」って何？",
        "seguitoのト書きって何だっけ",
    ] {
        let hits = store.search_cross_project(question, None, 10).unwrap();
        assert!(!hits.is_empty(), "no hit for {question}");
        let top = &hits[0];
        assert_eq!(top.kind, HitKind::Term, "{question}");
        assert_eq!(top.title, "ト書き");
        assert_eq!(top.project_id, s.seguito.id);
        assert_eq!(top.project_name, "seguito");
        assert_eq!(top.body, "親シナリオに付随する枝葉の条件や派生ユースケース");
        assert_eq!(top.source_ref, "file:docs/glossary.md#togaki");
        assert!(top.context.as_deref().unwrap().contains("本筋"));
        assert_eq!(top.session_id.as_deref(), Some(s.seguito_session.id.as_str()));
        // Kantoku's own 「ト書き」 must not leak into an answer about seguito.
        assert!(
            hits.iter().all(|h| h.project_id == s.seguito.id),
            "{question}: {hits:?}"
        );
    }

    // The related decision (with its rationale) is found as well.
    let hits = store
        .search_cross_project("seguito プロジェクトのト書きってどういう意味だっけ？", None, 10)
        .unwrap();
    let decision = hits.iter().find(|h| h.kind == HitKind::Decision).unwrap();
    assert_eq!(decision.title, "シナリオを親とト書きに分割する");
    assert!(decision.context.as_deref().unwrap().contains("ドリフト"));
    assert_eq!(decision.source_ref, "file:docs/adr/0003-togaki.md");
}

/// s2-c1 (decision records): "why did we choose X" questions find the
/// decision with its rationale and trade-offs.
#[test]
fn s2_c1_decision_question_returns_rationale() {
    let store = MemoryStore::open_in_memory().unwrap();
    let s = seed(&store);
    let hits = store
        .search_cross_project("Kantoku で SQLite を選んだ理由は？", None, 5)
        .unwrap();
    let top = &hits[0];
    assert_eq!(top.kind, HitKind::Decision);
    assert_eq!(top.project_id, s.kantoku.id);
    assert_eq!(top.title, "永続記憶に SQLite を採用");
    assert!(top.context.as_deref().unwrap().contains("バックアップ"));
    assert_eq!(top.tradeoffs.as_deref(), Some("同時書き込みには弱い"));
    assert!(top.matched_keywords.iter().any(|k| k == "sqlite"));
}

/// s2-c2: without a project name, same-named terms of every project are
/// returned, each with its own provenance.
#[test]
fn s2_c2_unnamed_project_returns_candidates_per_project() {
    let store = MemoryStore::open_in_memory().unwrap();
    let s = seed(&store);
    let hits = store
        .search_cross_project("ト書きってどういう意味だっけ？", None, 20)
        .unwrap();
    let terms: Vec<_> = hits.iter().filter(|h| h.kind == HitKind::Term).collect();
    assert_eq!(terms.len(), 2, "{hits:?}");
    assert!(terms.iter().all(|t| t.title == "ト書き" && t.score >= 100.0));

    let groups = group_by_project(&hits);
    let names: Vec<_> = groups.iter().map(|g| g.project_name.as_str()).collect();
    assert!(names.contains(&"seguito") && names.contains(&"Kantoku"), "{names:?}");
    assert!(!names.contains(&"istesso"));
    let kantoku_group = groups.iter().find(|g| g.project_id == s.kantoku.id).unwrap();
    assert!(kantoku_group
        .hits
        .iter()
        .any(|h| h.body.contains("演出指示") && h.source_ref == "message:seed-kantoku-1"));
    let seguito_group = groups.iter().find(|g| g.project_id == s.seguito.id).unwrap();
    assert!(seguito_group
        .hits
        .iter()
        .any(|h| h.source_ref == "file:docs/glossary.md#togaki"));
}

/// s2-c2: unknown terms and unknown projects yield "no record" (empty),
/// never a guessed answer.
#[test]
fn s2_c2_unknown_terms_or_projects_return_nothing() {
    let store = MemoryStore::open_in_memory().unwrap();
    seed(&store);
    for question in [
        "seguito プロジェクトのフーバー機構ってどういう意味だっけ？",
        "クォンタム台帳って何？",
        "unknownproj プロジェクトのト書きって何？",
        "って何だっけ？",
        "",
    ] {
        let hits = store.search_cross_project(question, None, 10).unwrap();
        assert!(hits.is_empty(), "{question}: expected no record, got {hits:?}");
    }
    // Explicit hint of an unknown project.
    assert!(store
        .search_cross_project("ト書きって何？", Some("nope"), 10)
        .unwrap()
        .is_empty());
}

/// An explicit `project_hint` argument scopes the search like a named project.
#[test]
fn explicit_project_hint_scopes_search() {
    let store = MemoryStore::open_in_memory().unwrap();
    let s = seed(&store);
    let hits = store
        .search_cross_project("ト書きって何？", Some("kantoku"), 10)
        .unwrap();
    assert!(!hits.is_empty());
    assert!(hits.iter().all(|h| h.project_id == s.kantoku.id));
    assert_eq!(hits[0].body, "俯瞰エージェントが作業エージェントへ渡す補足の演出指示");
}

/// Asking about a project itself returns the project record.
#[test]
fn question_about_a_project_returns_project_record() {
    let store = MemoryStore::open_in_memory().unwrap();
    let s = seed(&store);
    let hits = store
        .search_cross_project("istesso プロジェクトって何だっけ？", None, 5)
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].kind, HitKind::Project);
    assert_eq!(hits[0].project_id, s.istesso.id);
    assert_eq!(hits[0].body, "請求書の一括処理バッチ");
}

/// Logged conversation is searchable, and the question itself (already logged
/// by the chat) is not returned as its own answer.
#[test]
fn messages_are_searchable_but_the_question_itself_is_skipped() {
    let store = MemoryStore::open_in_memory().unwrap();
    let s = seed(&store);
    let question = "istesso プロジェクトの再実行キューって何？";
    store
        .append_message(&s.seguito_session.id, "user", question)
        .unwrap();
    let istesso_session = store.start_session(&s.istesso.id, None).unwrap();
    store
        .append_message(
            &istesso_session.id,
            "assistant",
            "失敗した請求書は再実行キューに積んで翌朝リトライします",
        )
        .unwrap();
    let hits = store.search_cross_project(question, None, 10).unwrap();
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0].kind, HitKind::Message);
    assert_eq!(hits[0].project_id, s.istesso.id);
    assert_eq!(hits[0].session_id.as_deref(), Some(istesso_session.id.as_str()));
    assert!(hits[0].source_ref.starts_with("message:"));
}

#[test]
fn results_are_deterministic_and_limited() {
    let store = MemoryStore::open_in_memory().unwrap();
    seed(&store);
    let a = store.search_cross_project("ト書き", None, 20).unwrap();
    let b = store.search_cross_project("ト書き", None, 20).unwrap();
    assert_eq!(a, b);
    assert!(a.windows(2).all(|w| w[0].score >= w[1].score));
    assert_eq!(store.search_cross_project("ト書き", None, 1).unwrap().len(), 1);
}

//! Togaki `kantoku-overseer-e2e-dev-context-graph` (04), Step 1.

mod common;

use std::collections::HashMap;

use common::{copy_dir, daihon_fixture, seed, Seeded};
use kantoku_core::daihon::{DaihonClient, DaihonSnapshot, SnapshotMode};
use kantoku_core::graph::{
    build_context_graph, decision_node_id, load_project_snapshots, project_node_id,
    scenario_node_id, term_node_id, ContextGraph, Direction, EdgeKind, EdgeOrigin, GraphError,
    GraphFilter, NodeKind,
};
use kantoku_core::memory::{MemoryStore, NewDecision, NewTerm};

fn snapshot(root: &std::path::Path) -> DaihonSnapshot {
    DaihonClient::new(root)
        .with_mode(SnapshotMode::FilesOnly)
        .snapshot()
        .unwrap()
}

struct World {
    store: MemoryStore,
    s: Seeded,
    /// Kantoku ↔ alpha fixture, seguito ↔ beta fixture.
    snapshots: Vec<(String, DaihonSnapshot)>,
    informed_decision: String,
    derived_term: String,
    derived_decision: String,
}

fn world(alpha_root: &std::path::Path) -> World {
    let store = MemoryStore::open_in_memory().unwrap();
    let s = seed(&store);
    // A decision informed by the alpha onboarding scenario.
    let informed = store
        .record_decision(NewDecision {
            project_id: s.kantoku.id.clone(),
            session_id: None,
            title: "チャット応答のタイムアウトを 60 秒に延長".into(),
            conclusion: "onboarding の Step 2 停止を受けて延長する".into(),
            rationale: Some("[DRIFT] で 3 回連続停止したため".into()),
            tradeoffs: None,
            source_ref: Some("scenario:onboarding".into()),
        })
        .unwrap();
    // A decision and a term extracted from the same message.
    let out = store
        .ingest_message(
            &s.kantoku_session.id,
            "assistant",
            "決定: 作業結果は構造化して回収する\n用語: 作業ログ = 作業エージェントの構造化された実行結果",
        )
        .unwrap();
    // Explicit cross-project link: Kantoku's ト書き borrows from seguito's.
    let k_togaki = store.find_term(&s.kantoku.id, "ト書き").unwrap().unwrap();
    let s_togaki = store.find_term(&s.seguito.id, "ト書き").unwrap().unwrap();
    store
        .add_graph_link(
            None,
            &term_node_id(&k_togaki.id),
            &term_node_id(&s_togaki.id),
            "derived_from",
            Some("seguito の概念を流用"),
        )
        .unwrap();
    let snapshots = vec![
        (s.kantoku.id.clone(), snapshot(alpha_root)),
        (s.seguito.id.clone(), snapshot(&daihon_fixture("beta"))),
    ];
    World {
        informed_decision: informed.id,
        derived_term: out.terms[0].id.clone(),
        derived_decision: out.decisions[0].id.clone(),
        store,
        s,
        snapshots,
    }
}

fn kind_count(g: &ContextGraph, kind: NodeKind) -> usize {
    g.nodes_of_kind(kind).count()
}

// ---------------------------------------------------------------------------
// s1-c1: プロジェクト・設計決定・用語・Daihon シナリオを統合したグラフ構造
// ---------------------------------------------------------------------------

#[test]
fn s1_c1_graph_integrates_four_node_kinds_with_typed_edges() {
    let w = world(&daihon_fixture("alpha"));
    let g = build_context_graph(&w.store, &w.snapshots).unwrap();
    assert!(g.validate().is_empty(), "{:?}", g.validate());

    // Four node kinds.
    assert_eq!(kind_count(&g, NodeKind::Project), 3);
    assert_eq!(kind_count(&g, NodeKind::Decision), 4);
    assert_eq!(kind_count(&g, NodeKind::Term), 5);
    assert_eq!(kind_count(&g, NodeKind::DaihonScenario), 5);

    // Same scenario id in two projects → two distinct nodes.
    let k_onb = scenario_node_id(&w.s.kantoku.id, "onboarding");
    let s_onb = scenario_node_id(&w.s.seguito.id, "onboarding");
    assert!(g.node(&k_onb).is_some() && g.node(&s_onb).is_some());

    // Every non-project node belongs to exactly its own project.
    for n in g.nodes.iter().filter(|n| n.kind != NodeKind::Project) {
        let owners: Vec<_> = g
            .edges_of_kind(EdgeKind::BelongsTo)
            .filter(|e| e.source == n.id)
            .collect();
        assert_eq!(owners.len(), 1, "{}", n.id);
        assert_eq!(owners[0].target, project_node_id(n.project_id.as_ref().unwrap()));
        assert_eq!(owners[0].origin, EdgeOrigin::Structural);
    }

    // Parent scenario → togaki.
    let parent_of: Vec<_> = g.edges_of_kind(EdgeKind::ParentOf).collect();
    assert_eq!(parent_of.len(), 2);
    assert!(g.has_edge(
        EdgeKind::ParentOf,
        &k_onb,
        &scenario_node_id(&w.s.kantoku.id, "onboarding-offline")
    ));
    assert!(g.has_edge(
        EdgeKind::ParentOf,
        &s_onb,
        &scenario_node_id(&w.s.seguito.id, "onboarding-dark-mode")
    ));

    // Scenario metadata.
    let main = g.node(&k_onb).unwrap();
    assert_eq!(main.metadata["is_togaki"], false);
    assert_eq!(main.metadata["status"], "failed");
    assert_eq!(main.metadata["priority"], "P0");
    assert_eq!(main.metadata["stopped_step"], 2);
    assert_eq!(main.metadata["stopped_step_title"], "チャット送受信");
    assert_eq!(main.metadata["failed_check"], "s2-c1");
    assert_eq!(main.metadata["is_drifting"], true);
    assert_eq!(main.metadata["consecutive_same_stop"], 3);
    let togaki = g
        .node(&scenario_node_id(&w.s.kantoku.id, "onboarding-offline"))
        .unwrap();
    assert_eq!(togaki.metadata["is_togaki"], true);
    assert_eq!(togaki.metadata["blocked_by_parent"], "onboarding");
    assert_eq!(togaki.metadata["is_drifting"], false);

    // References: decision text → term of the same project only.
    let k_togaki = w.store.find_term(&w.s.kantoku.id, "ト書き").unwrap().unwrap();
    let s_togaki = w.store.find_term(&w.s.seguito.id, "ト書き").unwrap().unwrap();
    let overseer = w.store.find_term(&w.s.kantoku.id, "俯瞰エージェント").unwrap().unwrap();
    let k_sqlite = &w.store.list_decisions(&w.s.kantoku.id).unwrap()[0];
    let s_split = &w.store.list_decisions(&w.s.seguito.id).unwrap()[0];
    assert!(g.has_edge(EdgeKind::References, &decision_node_id(&k_sqlite.id), &term_node_id(&overseer.id)));
    assert!(g.has_edge(EdgeKind::References, &decision_node_id(&s_split.id), &term_node_id(&s_togaki.id)));
    assert!(!g.has_edge(EdgeKind::References, &decision_node_id(&s_split.id), &term_node_id(&k_togaki.id)));
    // Scenario summary mentions ト書き → Kantoku's term (alpha belongs to Kantoku).
    assert!(g.has_edge(EdgeKind::References, &k_onb, &term_node_id(&k_togaki.id)));
    // Decision text mentions a scenario id.
    assert!(g.has_edge(EdgeKind::References, &decision_node_id(&w.informed_decision), &k_onb));

    // InformedBy (source_ref = scenario:<id>) and DerivedFrom (same message).
    assert!(g.has_edge(EdgeKind::InformedBy, &decision_node_id(&w.informed_decision), &k_onb));
    assert!(g.has_edge(
        EdgeKind::DerivedFrom,
        &term_node_id(&w.derived_term),
        &decision_node_id(&w.derived_decision)
    ));
    // Explicit cross-project link.
    let explicit = g
        .edges
        .iter()
        .find(|e| e.origin == EdgeOrigin::Explicit)
        .unwrap();
    assert_eq!(explicit.kind, EdgeKind::DerivedFrom);
    assert_eq!(explicit.source, term_node_id(&k_togaki.id));
    assert_eq!(explicit.target, term_node_id(&s_togaki.id));

    // Decision / term detail needed by the UI detail panel.
    let d = g.node(&decision_node_id(&k_sqlite.id)).unwrap();
    assert_eq!(d.metadata["project_name"], "Kantoku");
    assert!(d.metadata["rationale"].as_str().unwrap().contains("バックアップ"));
    let t = g.node(&term_node_id(&s_togaki.id)).unwrap();
    assert_eq!(t.metadata["source_ref"], "file:docs/glossary.md#togaki");
}

#[test]
fn s1_c1_graph_build_is_deterministic_and_serializable() {
    let w = world(&daihon_fixture("alpha"));
    let a = build_context_graph(&w.store, &w.snapshots).unwrap();
    let b = build_context_graph(&w.store, &w.snapshots).unwrap();
    assert_eq!(a, b);
    let json = serde_json::to_value(&a).unwrap();
    assert!(json["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|n| n["kind"] == "daihon_scenario"));
    assert!(json["edges"].as_array().unwrap().iter().any(|e| e["kind"] == "parent_of"));
    let back: ContextGraph = serde_json::from_value(json).unwrap();
    assert_eq!(back, a);
}

// ---------------------------------------------------------------------------
// s1-c2: 追加更新・状態変化後もノード重複・欠落・リンク不整合を起こさない
// ---------------------------------------------------------------------------

#[test]
fn s1_c2_rebuild_after_updates_has_no_duplicates_or_missing_nodes() {
    let tmp = tempfile::tempdir().unwrap();
    let alpha = tmp.path().join("alpha");
    copy_dir(&daihon_fixture("alpha"), &alpha);
    let mut w = world(&alpha);
    let before = build_context_graph(&w.store, &w.snapshots).unwrap();

    // 1. Memory updates in two projects.
    let new_decision = w
        .store
        .record_decision(NewDecision {
            project_id: w.s.seguito.id.clone(),
            title: "ト書きは親通過後に検証".into(),
            conclusion: "ト書きの見張りは親シナリオが通るまで保留".into(),
            ..Default::default()
        })
        .unwrap();
    let k_togaki = w
        .store
        .upsert_term(NewTerm {
            project_id: w.s.kantoku.id.clone(),
            term: "ト書き".into(),
            meaning: "作業エージェントへの補足指示（改訂）".into(),
            ..Default::default()
        })
        .unwrap();

    // 2. Daihon state changes: togaki passes, a new togaki appears.
    let togaki_path = alpha.join("scenarios/02-onboarding-offline.md");
    let text = std::fs::read_to_string(&togaki_path).unwrap();
    std::fs::write(&togaki_path, text.replace("status: pending", "status: passed")).unwrap();
    std::fs::write(
        alpha.join("scenarios/04-export-csv.md"),
        "---\nid: export-csv\ntitle: CSV でも書き出せる\nkind: togaki\nparent: export\npriority: P2\nstatus: pending\n---\n\n## ステップ\n\n### Step 1: CSV\n- status: pending\n\n- [ ] [auto] s1-c1: CSV に書き出せる\n",
    )
    .unwrap();
    w.snapshots[0].1 = snapshot(&alpha);

    let after = build_context_graph(&w.store, &w.snapshots).unwrap();
    assert!(after.validate().is_empty(), "{:?}", after.validate());

    // Nothing that existed before is lost; ids are stable.
    for n in &before.nodes {
        assert!(after.node(&n.id).is_some(), "lost node {}", n.id);
    }
    // Structural and explicit edges all survive. Inferred edges follow the
    // current text: the revised ト書き meaning no longer mentions
    // 俯瞰エージェント, so exactly that inferred edge is gone.
    let k_term_node = term_node_id(&k_togaki.id);
    let overseer = w.store.find_term(&w.s.kantoku.id, "俯瞰エージェント").unwrap().unwrap();
    for e in &before.edges {
        let stale = e.origin == EdgeOrigin::Inferred && e.source == k_term_node;
        assert_eq!(after.has_edge(e.kind, &e.source, &e.target), !stale, "edge {}", e.id);
    }
    assert!(before.has_edge(EdgeKind::References, &k_term_node, &term_node_id(&overseer.id)));
    assert!(!after.has_edge(EdgeKind::References, &k_term_node, &term_node_id(&overseer.id)));
    // Exactly the new entities were added.
    assert_eq!(after.nodes.len(), before.nodes.len() + 2);
    assert!(after.node(&decision_node_id(&new_decision.id)).is_some());
    let csv = scenario_node_id(&w.s.kantoku.id, "export-csv");
    assert!(after.has_edge(EdgeKind::ParentOf, &scenario_node_id(&w.s.kantoku.id, "export"), &csv));

    // Updated term: same node, latest meaning.
    let term = after.node(&term_node_id(&k_togaki.id)).unwrap();
    assert_eq!(term.metadata["meaning"], "作業エージェントへの補足指示（改訂）");
    assert_eq!(after.nodes.iter().filter(|n| n.label == "ト書き").count(), 2);
    // Updated scenario state is reflected.
    let offline = after
        .node(&scenario_node_id(&w.s.kantoku.id, "onboarding-offline"))
        .unwrap();
    assert_eq!(offline.metadata["status"], "passed");
    // New seguito decision links to seguito's term, never to Kantoku's.
    let s_togaki = w.store.find_term(&w.s.seguito.id, "ト書き").unwrap().unwrap();
    assert!(after.has_edge(EdgeKind::References, &decision_node_id(&new_decision.id), &term_node_id(&s_togaki.id)));
    assert!(!after.has_edge(EdgeKind::References, &decision_node_id(&new_decision.id), &term_node_id(&k_togaki.id)));
}

#[test]
fn s1_c2_removed_scenario_leaves_no_dangling_edges() {
    let tmp = tempfile::tempdir().unwrap();
    let alpha = tmp.path().join("alpha");
    copy_dir(&daihon_fixture("alpha"), &alpha);
    let mut w = world(&alpha);

    // The parent disappears; its togaki stays (orphaned) and the decision
    // that referenced it loses only those edges.
    std::fs::remove_file(alpha.join("scenarios/01-onboarding.md")).unwrap();
    w.snapshots[0].1 = snapshot(&alpha);
    let g = build_context_graph(&w.store, &w.snapshots).unwrap();
    assert!(g.validate().is_empty(), "{:?}", g.validate());
    let gone = scenario_node_id(&w.s.kantoku.id, "onboarding");
    assert!(g.node(&gone).is_none());
    assert!(g.edges.iter().all(|e| e.source != gone && e.target != gone));
    assert!(g
        .node(&scenario_node_id(&w.s.kantoku.id, "onboarding-offline"))
        .is_some());
    assert!(g.node(&decision_node_id(&w.informed_decision)).is_some());
}

#[test]
fn snapshot_for_unknown_project_is_rejected() {
    let w = world(&daihon_fixture("alpha"));
    let bad = vec![("no-such-project".to_string(), w.snapshots[0].1.clone())];
    assert!(matches!(
        build_context_graph(&w.store, &bad),
        Err(GraphError::UnknownProject(_))
    ));
}

// ---------------------------------------------------------------------------
// Filtering / exploration API (used by the graph view in Step 2–3)
// ---------------------------------------------------------------------------

#[test]
fn filters_search_and_neighbors() {
    let w = world(&daihon_fixture("alpha"));
    let g = build_context_graph(&w.store, &w.snapshots).unwrap();

    // Kind filter keeps only edges among the kept kinds.
    let scenarios = g.filter_kinds(&[NodeKind::DaihonScenario]);
    assert_eq!(scenarios.nodes.len(), 5);
    assert!(scenarios.edges.iter().all(|e| e.kind == EdgeKind::ParentOf));
    assert!(scenarios.validate().is_empty());

    // Project filter drops other projects, including cross-project links.
    let kantoku_only = g.filter_projects(std::slice::from_ref(&w.s.kantoku.id));
    assert!(kantoku_only
        .nodes
        .iter()
        .all(|n| n.project_id.as_deref() == Some(w.s.kantoku.id.as_str())));
    assert!(kantoku_only.edges.iter().all(|e| e.origin != EdgeOrigin::Explicit));
    assert!(kantoku_only.validate().is_empty());

    // Keyword search over labels and metadata (case / width insensitive).
    let hits: Vec<_> = g.search("ト書き").into_iter().map(|n| n.kind).collect();
    assert!(hits.contains(&NodeKind::Term));
    assert!(hits.contains(&NodeKind::Decision));
    assert!(hits.contains(&NodeKind::DaihonScenario));
    assert_eq!(g.search("ＳＱＬＩＴＥ").len(), g.search("sqlite").len());
    assert!(g.search("存在しない語").is_empty());

    // Neighbours of Kantoku's ト書き: its project, the seguito term it was
    // derived from, and the scenario that mentions it.
    let k_togaki = w.store.find_term(&w.s.kantoku.id, "ト書き").unwrap().unwrap();
    let s_togaki = w.store.find_term(&w.s.seguito.id, "ト書き").unwrap().unwrap();
    let neighbors = g.neighbors(&term_node_id(&k_togaki.id));
    let by_id: HashMap<_, _> = neighbors.iter().map(|n| (n.node.id.clone(), n)).collect();
    assert_eq!(
        by_id[&project_node_id(&w.s.kantoku.id)].direction,
        Direction::Outgoing
    );
    assert_eq!(by_id[&term_node_id(&s_togaki.id)].edge.kind, EdgeKind::DerivedFrom);
    assert_eq!(
        by_id[&scenario_node_id(&w.s.kantoku.id, "onboarding")].direction,
        Direction::Incoming
    );

    // Combined filter: scenarios + terms of Kantoku matching "onboarding",
    // with neighbours.
    let focused = g.apply(&GraphFilter {
        kinds: Some(vec![NodeKind::DaihonScenario, NodeKind::Term]),
        project_ids: Some(vec![w.s.kantoku.id.clone()]),
        keyword: Some("オフライン".into()),
        include_neighbors: true,
    });
    let ids: Vec<_> = focused.nodes.iter().map(|n| n.id.as_str()).collect();
    assert!(ids.contains(&scenario_node_id(&w.s.kantoku.id, "onboarding-offline").as_str()));
    assert!(ids.contains(&scenario_node_id(&w.s.kantoku.id, "onboarding").as_str()));
    assert!(focused.validate().is_empty());

    // Ego network.
    let ego = g.subgraph_around(&project_node_id(&w.s.istesso.id), 1);
    assert_eq!(ego.nodes.len(), 2); // istesso + バッチ境界
}

#[test]
fn load_project_snapshots_uses_project_root_paths() {
    let store = MemoryStore::open_in_memory().unwrap();
    let alpha = store
        .upsert_project("alpha", Some(daihon_fixture("alpha").to_str().unwrap()), None)
        .unwrap();
    let beta = store
        .upsert_project("beta", Some(daihon_fixture("beta").to_str().unwrap()), None)
        .unwrap();
    store
        .upsert_project("plain", Some("/nonexistent/plain"), None)
        .unwrap();
    store.upsert_project("no-root", None, None).unwrap();

    let (ok, failed) = load_project_snapshots(&store, SnapshotMode::FilesOnly).unwrap();
    assert!(failed.is_empty());
    let ids: Vec<_> = ok.iter().map(|(id, _)| id.clone()).collect();
    assert_eq!(ids.len(), 2);
    assert!(ids.contains(&alpha.id) && ids.contains(&beta.id));
    let g = build_context_graph(&store, &ok).unwrap();
    assert_eq!(g.nodes_of_kind(NodeKind::DaihonScenario).count(), 5);
    assert!(g.validate().is_empty());
}

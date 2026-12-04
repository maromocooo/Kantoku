//! The database sample `tests/data/before-rusqlite-upgrade.db` was written by
//! Kantoku while it still used `rusqlite 0.32` (bundled SQLite from
//! `libsqlite3-sys 0.30`). These tests make sure the current Kantoku opens a
//! database made by that older version as-is, keeps every row and can keep
//! reading and writing it.
//!
//! The sample holds made-up data only: no real paths, user names, host names
//! or mail addresses (no `/Users/`, `/home/` or `@` in any value).
//!
//! `make_before_upgrade_sample` is how the sample was produced. It is ignored
//! by default; it only makes sense to run it again on a Kantoku that still
//! uses the old rusqlite, so the file stays a sample of the *old* version:
//!
//! ```sh
//! KANTOKU_MAKE_SAMPLE_DB=<out>.db \
//!   cargo test -p kantoku-core --test before_rusqlite_upgrade -- --ignored make_before_upgrade_sample
//! ```

use std::path::{Path, PathBuf};

use kantoku_core::memory::{
    ChangedFile, FileChange, MemoryStore, NewDecision, NewEvent, NewPlan, NewPlanStep, NewTerm,
    NewWorkerRun, StepUpdate, WorkerRunCompletion,
};

const SAMPLE_TABLES: &[&str] = &[
    "decisions",
    "glossary_terms",
    "graph_links",
    "messages",
    "orchestration_events",
    "plan_steps",
    "plans",
    "projects",
    "sessions",
    "settings",
    "worker_runs",
];

fn sample_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/before-rusqlite-upgrade.db")
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "kantoku-before-upgrade-{tag}-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn row_counts(path: &Path) -> Vec<(String, i64)> {
    let conn = rusqlite::Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let names: Vec<String> = conn
        .prepare(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'
             ORDER BY name",
        )
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    names
        .into_iter()
        .map(|name| {
            let n: i64 = conn
                .query_row(&format!("SELECT COUNT(*) FROM \"{name}\""), [], |r| r.get(0))
                .unwrap();
            (name, n)
        })
        .collect()
}

#[test]
fn sample_has_rows_in_every_table_and_schema_v2() {
    let counts = row_counts(&sample_path());
    let names: Vec<&str> = counts.iter().map(|(n, _)| n.as_str()).collect();
    for table in SAMPLE_TABLES {
        assert!(names.contains(table), "table {table} missing from the sample");
    }
    for (name, n) in &counts {
        assert!(*n > 0, "table {name} of the sample is empty");
    }
    let conn = rusqlite::Connection::open_with_flags(
        sample_path(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let v: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
    assert_eq!(v, 2);
}

#[test]
fn sample_holds_no_real_paths_or_addresses() {
    let conn = rusqlite::Connection::open_with_flags(
        sample_path(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let mut texts: Vec<String> = conn
        .prepare("SELECT COALESCE(sql, '') FROM sqlite_master")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    for (table, _) in row_counts(&sample_path()) {
        let mut stmt = conn.prepare(&format!("SELECT * FROM \"{table}\"")).unwrap();
        let cols = stmt.column_count();
        let mut rows = stmt.query([]).unwrap();
        while let Some(row) = rows.next().unwrap() {
            for i in 0..cols {
                if let rusqlite::types::ValueRef::Text(t) = row.get_ref(i).unwrap() {
                    texts.push(String::from_utf8_lossy(t).into_owned());
                }
            }
        }
    }
    for t in texts {
        for bad in ["/Users/", "/home/", "@"] {
            assert!(!t.contains(bad), "sample contains {bad:?}: {t}");
        }
    }
}

#[test]
fn current_kantoku_opens_the_old_sample_and_keeps_every_row() {
    let dir = temp_dir("open");
    let db = dir.join("copy.db");
    std::fs::copy(sample_path(), &db).unwrap();
    let before = row_counts(&sample_path());

    let store = MemoryStore::open(&db).unwrap();
    assert_eq!(store.schema_version().unwrap(), 2);

    // Reads.
    let projects = store.list_projects().unwrap();
    let project = projects
        .iter()
        .find(|p| p.name == "sample-shop")
        .expect("project from the sample");
    let sessions = store.list_sessions(&project.id).unwrap();
    assert!(!sessions.is_empty());
    assert!(!store.list_messages(&sessions[0].id).unwrap().is_empty());
    assert!(!store.list_decisions(&project.id).unwrap().is_empty());
    assert!(!store.list_terms(&project.id).unwrap().is_empty());
    let plan = store.latest_plan(&project.id).unwrap().expect("plan from the sample");
    assert!(!plan.steps.is_empty());
    assert!(!store.list_worker_runs(&project.id, None).unwrap().is_empty());
    assert!(!store.list_graph_links().unwrap().is_empty());
    assert_eq!(
        store.get_setting("sample.mode").unwrap().as_deref(),
        Some("watch-only")
    );
    drop(store);
    assert_eq!(row_counts(&db), before, "opening must not change any table");

    // Writes after the upgrade still work and keep the old rows.
    let store = MemoryStore::open(&db).unwrap();
    store
        .append_message(&sessions[0].id, "user", "written after the upgrade")
        .unwrap();
    store.set_setting("sample.after", "yes").unwrap();
    drop(store);
    let after = row_counts(&db);
    for (table, n) in &before {
        let m = after.iter().find(|(t, _)| t == table).map(|(_, m)| *m).unwrap();
        let added = match table.as_str() {
            "messages" | "settings" => 1,
            _ => 0,
        };
        assert_eq!(m, n + added, "row count of {table}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Writes the sample database. See the module docs for when to run it.
#[test]
#[ignore]
fn make_before_upgrade_sample() {
    let out = PathBuf::from(
        std::env::var("KANTOKU_MAKE_SAMPLE_DB").expect("set KANTOKU_MAKE_SAMPLE_DB=<out>.db"),
    );
    if out.exists() {
        std::fs::remove_file(&out).unwrap();
    }
    let store = MemoryStore::open(&out).unwrap();

    let shop = store
        .upsert_project("sample-shop", Some("projects/sample-shop"), Some("A made-up web shop"))
        .unwrap();
    let notes = store
        .upsert_project("sample-notes", None, Some("A made-up note app"))
        .unwrap();

    let s1 = store.start_session(&shop.id, Some("First talk")).unwrap();
    store
        .ingest_message(
            &s1.id,
            "user",
            "We decided to use SQLite because it needs no server. \
             \"Cart\" means the list of items a visitor wants to buy.",
        )
        .unwrap();
    store
        .append_message(&s1.id, "assistant", "Noted. I will keep the cart in SQLite.")
        .unwrap();
    store
        .append_message_kind(&s1.id, "user", "qa", "How long will this take?")
        .unwrap();
    store.end_session(&s1.id).unwrap();
    let s2 = store.start_session(&notes.id, Some("Kickoff")).unwrap();
    store
        .append_message(&s2.id, "user", "Start with a plain list of notes.")
        .unwrap();

    store
        .record_decision(NewDecision {
            project_id: shop.id.clone(),
            session_id: Some(s1.id.clone()),
            title: "Payment".into(),
            conclusion: "Use a fake payment provider in tests".into(),
            rationale: Some("Tests never call real services".into()),
            tradeoffs: Some("The fake can drift from the real one".into()),
            source_ref: None,
        })
        .unwrap();
    store
        .upsert_term(NewTerm {
            project_id: shop.id.clone(),
            session_id: None,
            term: "Checkout".into(),
            meaning: "The last page before an order is placed".into(),
            context: Some("cart, order".into()),
            source_ref: None,
        })
        .unwrap();

    let plan = store
        .create_detailed_plan(NewPlan {
            project_id: shop.id.clone(),
            session_id: Some(s1.id.clone()),
            goal: "Add a cart page".into(),
            status: "running".into(),
            request: Some("Please add a cart page".into()),
            summary: Some("Two steps: data, then page".into()),
            approach: Some("Small steps, tests first".into()),
            details_json: Some("{\"risk\":\"low\"}".into()),
            steps: vec![
                NewPlanStep {
                    title: "Cart table".into(),
                    kind: Some("code".into()),
                    instructions: Some("Add the cart table".into()),
                    expected_paths: vec!["src/cart.rs".into()],
                    assigned_agent: Some("worker".into()),
                    routing_reason: Some("small change".into()),
                },
                NewPlanStep {
                    title: "Cart page".into(),
                    kind: Some("code".into()),
                    instructions: Some("Show the cart".into()),
                    expected_paths: vec!["src/pages/cart.rs".into()],
                    assigned_agent: None,
                    routing_reason: None,
                },
            ],
        })
        .unwrap();
    let step = plan.steps[0].clone();
    store
        .update_step(
            &step.id,
            StepUpdate {
                status: Some("done".into()),
                result_summary: Some("Table added".into()),
                attempts: Some(1),
                ..Default::default()
            },
        )
        .unwrap();
    store.create_plan(&notes.id, Some(&s2.id), "List notes", &["List page"]).unwrap();

    let run = store
        .start_worker_run_detailed(NewWorkerRun {
            project_id: shop.id.clone(),
            plan_step_id: Some(step.id.clone()),
            agent: "worker".into(),
            prompt: "Add the cart table".into(),
            workdir: Some("projects/sample-shop".into()),
            routing_reason: Some("small change".into()),
            attempt: 1,
        })
        .unwrap();
    store
        .complete_worker_run(
            &run.id,
            WorkerRunCompletion {
                status: "succeeded".into(),
                exit_code: Some(0),
                output_summary: Some("Added the cart table".into()),
                command: Some("worker run".into()),
                stdout: Some("ok".into()),
                stderr: Some(String::new()),
                changed_files: vec![ChangedFile {
                    path: "src/cart.rs".into(),
                    change: FileChange::Added,
                }],
                duration_ms: Some(1200),
            },
        )
        .unwrap();
    let run2 = store
        .start_worker_run(&notes.id, None, "worker", "Draft the list page")
        .unwrap();
    store
        .finish_worker_run(&run2.id, "failed", Some(1), Some("Stopped on purpose"))
        .unwrap();

    store
        .append_event(NewEvent {
            project_id: shop.id.clone(),
            plan_id: Some(plan.id.clone()),
            step_id: Some(step.id.clone()),
            kind: "step_done".into(),
            summary: "Cart table is done".into(),
            payload: Some("{\"attempt\":1}".into()),
        })
        .unwrap();
    store
        .add_graph_link(
            Some(&shop.id),
            &format!("plan:{}", plan.id),
            &format!("project:{}", shop.id),
            "belongs_to",
            Some("made-up link"),
        )
        .unwrap();
    store.set_setting("sample.mode", "watch-only").unwrap();
    store.set_setting("sample.language", "en").unwrap();
    drop(store);

    // One self-contained file: fold the WAL back and leave rollback journaling.
    let conn = rusqlite::Connection::open(&out).unwrap();
    conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
        .unwrap();
    let _: String = conn
        .query_row("PRAGMA journal_mode = DELETE", [], |r| r.get(0))
        .unwrap();
    conn.execute_batch("VACUUM").unwrap();
    drop(conn);
    for (table, n) in row_counts(&out) {
        eprintln!("{table}\t{n}");
    }
}

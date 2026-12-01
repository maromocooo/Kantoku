//! Shared helpers for integration tests.
#![allow(dead_code)]

pub mod e2e;

use std::path::{Path, PathBuf};

use kantoku_core::memory::{MemoryStore, NewDecision, NewTerm, Project, Session};

pub fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

pub fn daihon_fixture(name: &str) -> PathBuf {
    fixtures().join("daihon").join(name)
}

/// Recursively copy a fixture so a test can mutate it.
pub fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &dest);
        } else {
            std::fs::copy(entry.path(), dest).unwrap();
        }
    }
}

/// Write an executable shell script (used as a mock `daihon` binary).
pub fn write_script(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    let mut perm = std::fs::metadata(path).unwrap().permissions();
    perm.set_mode(0o755);
    std::fs::set_permissions(path, perm).unwrap();
}

pub struct Seeded {
    pub seguito: Project,
    pub kantoku: Project,
    pub istesso: Project,
    pub seguito_session: Session,
    pub kantoku_session: Session,
}

/// Three projects; `seguito` and `kantoku` both define the term 「ト書き」
/// with different meanings, `istesso` is unrelated.
pub fn seed(store: &MemoryStore) -> Seeded {
    let seguito = store
        .upsert_project("seguito", Some("/work/seguito"), Some("シナリオ駆動の台本管理ツール"))
        .unwrap();
    let kantoku = store
        .upsert_project("Kantoku", Some("/work/kantoku"), Some("俯瞰エージェントのデスクトップアプリ"))
        .unwrap();
    let istesso = store
        .upsert_project("istesso", Some("/work/istesso"), Some("請求書の一括処理バッチ"))
        .unwrap();
    let seguito_session = store.start_session(&seguito.id, Some("用語整理")).unwrap();
    let kantoku_session = store.start_session(&kantoku.id, Some("設計相談")).unwrap();

    store
        .upsert_term(NewTerm {
            project_id: seguito.id.clone(),
            session_id: Some(seguito_session.id.clone()),
            term: "ト書き".into(),
            meaning: "親シナリオに付随する枝葉の条件や派生ユースケース".into(),
            context: Some("本筋のシナリオと枝葉を分け、P0 の開通が後回しにならないよう導入した".into()),
            source_ref: Some("file:docs/glossary.md#togaki".into()),
        })
        .unwrap();
    store
        .record_decision(NewDecision {
            project_id: seguito.id.clone(),
            session_id: Some(seguito_session.id.clone()),
            title: "シナリオを親とト書きに分割する".into(),
            conclusion: "親シナリオの本筋を先に通し、ト書きは親の通過後に検証する".into(),
            rationale: Some("枝葉の条件で本筋の開通が埋もれるドリフトを防ぐため".into()),
            tradeoffs: Some("ト書きの検証開始が遅れる".into()),
            source_ref: Some("file:docs/adr/0003-togaki.md".into()),
        })
        .unwrap();

    store
        .upsert_term(NewTerm {
            project_id: kantoku.id.clone(),
            session_id: Some(kantoku_session.id.clone()),
            term: "ト書き".into(),
            meaning: "俯瞰エージェントが作業エージェントへ渡す補足の演出指示".into(),
            context: Some("作業エージェントへの指示を本文と補足に分けるため".into()),
            source_ref: Some("message:seed-kantoku-1".into()),
        })
        .unwrap();
    store
        .upsert_term(NewTerm {
            project_id: kantoku.id.clone(),
            session_id: Some(kantoku_session.id.clone()),
            term: "俯瞰エージェント".into(),
            meaning: "ユーザーとの唯一の対話窓口で、高レベル文脈と記憶だけを持つエージェント".into(),
            context: None,
            source_ref: None,
        })
        .unwrap();
    store
        .record_decision(NewDecision {
            project_id: kantoku.id.clone(),
            session_id: Some(kantoku_session.id.clone()),
            title: "永続記憶に SQLite を採用".into(),
            conclusion: "俯瞰エージェントの記憶はローカルの SQLite 1 ファイルに保存する".into(),
            rationale: Some("ローカル完結でバックアップが容易、配布物に DB サーバーが不要".into()),
            tradeoffs: Some("同時書き込みには弱い".into()),
            source_ref: Some("message:seed-kantoku-2".into()),
        })
        .unwrap();

    store
        .upsert_term(NewTerm {
            project_id: istesso.id.clone(),
            session_id: None,
            term: "バッチ境界".into(),
            meaning: "請求書の一括処理を区切る単位".into(),
            context: None,
            source_ref: Some("file:README.md".into()),
        })
        .unwrap();

    Seeded {
        seguito,
        kantoku,
        istesso,
        seguito_session,
        kantoku_session,
    }
}

/// A watch runner made of a closure (tests stand in for the daihon-core
/// runner with it).
pub struct FnRunner<F>(pub F);

impl<F> kantoku_core::watch::WatchRunner for FnRunner<F>
where
    F: Fn(&kantoku_core::watch::WatchRequest<'_>) -> kantoku_core::watch::RunnerOutput + Send + Sync,
{
    fn name(&self) -> &str {
        "fn-mock"
    }

    fn run_once(&self, req: &kantoku_core::watch::WatchRequest<'_>) -> kantoku_core::watch::RunnerOutput {
        (self.0)(req)
    }
}

/// Record a check result the way the watch does (`by: script`, through daihon-core).
pub fn record_script_check(root: &Path, scenario: &str, check: &str, passed: bool) {
    use kantoku_core::daihon::daihon_core::{By, CheckRecord, Evidence, Project, RecordState};
    let mut ev = Evidence {
        script: Some("test.sh".into()),
        exit_code: Some(if passed { 0 } else { 1 }),
        ..Default::default()
    };
    if !passed {
        ev.summary = Some("落ちた".into());
    }
    let state = if passed { RecordState::Passed } else { RecordState::Failed };
    Project::open(root)
        .unwrap()
        .record_check(scenario, check, CheckRecord::new(state, By::Script).evidence(ev))
        .unwrap();
}

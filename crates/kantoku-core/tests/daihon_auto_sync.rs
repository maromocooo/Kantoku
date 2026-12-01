//! Approve a plan in Kantoku → Daihon is initialised and the plan is
//! registered as a scenario / togaki automatically (no `daihon register`).

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use kantoku_core::daihon::{split_frontmatter, DaihonClient, FmValue, SnapshotMode, SyncOutcome, PLAN_ID_KEY};
use kantoku_core::graph::{build_context_graph, project_node_id, scenario_node_id, EdgeKind, NodeKind};
use kantoku_core::llm::DeterministicBrain;
use kantoku_core::memory::{MemoryStore, Project};
use kantoku_core::orchestrator::{
    CollectingSink, Intent, Orchestrator, OrchestratorConfig, OrchestratorEvent, PlanDetails,
};
use kantoku_core::workers::WorkerSet;

/// The real `daihon` executable on `PATH`, if installed.
fn real_daihon() -> Option<PathBuf> {
    std::env::var_os("PATH")?
        .to_str()?
        .split(':')
        .map(|d| Path::new(d).join("daihon"))
        .find(|p| p.is_file())
}

/// `daihon --workdir <root> validate [path]` must exit 0 (skipped without the CLI).
fn assert_daihon_validates(root: &Path, path: Option<&Path>) {
    let Some(bin) = real_daihon() else {
        eprintln!("[skip] daihon not on PATH: real-CLI validation skipped");
        return;
    };
    let mut cmd = Command::new(bin);
    cmd.arg("--workdir").arg(root).arg("validate");
    if let Some(p) = path {
        cmd.arg(p);
    }
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "daihon validate failed:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

struct World {
    _dir: tempfile::TempDir,
    root: PathBuf,
    store: Arc<Mutex<MemoryStore>>,
    project: Project,
    sink: Arc<CollectingSink>,
    orch: Orchestrator,
}

fn world(daihon_binary: &str, auto_sync: bool) -> World {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("kakeibo");
    std::fs::create_dir_all(&root).unwrap();
    let store = Arc::new(Mutex::new(MemoryStore::open_in_memory().unwrap()));
    let project = store
        .lock()
        .unwrap()
        .upsert_project("kakeibo", Some(root.to_str().unwrap()), Some("家計簿 CLI"))
        .unwrap();
    let mut config = OrchestratorConfig::new(dir.path().join("state"));
    config.daihon_binary = daihon_binary.into();
    config.daihon_auto_sync = auto_sync;
    let sink = Arc::new(CollectingSink::new());
    let orch = Orchestrator::new(store.clone(), Arc::new(DeterministicBrain::new()), WorkerSet::new(), config)
        .with_sink(sink.clone());
    World {
        _dir: dir,
        root,
        store,
        project,
        sink,
        orch,
    }
}

fn scenario_files(root: &Path) -> Vec<PathBuf> {
    let dir = root.join("scenarios");
    if !dir.is_dir() {
        return vec![];
    }
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "md"))
        .collect();
    v.sort();
    v
}

fn fm(path: &Path) -> std::collections::BTreeMap<String, FmValue> {
    split_frontmatter(&std::fs::read_to_string(path).unwrap()).0
}

fn fm_str(path: &Path, key: &str) -> Option<String> {
    fm(path).get(key).and_then(FmValue::as_str).map(str::to_string)
}

fn file_name(p: &Path) -> String {
    p.file_name().unwrap().to_string_lossy().into_owned()
}

/// Full flow through the chat entry point with the real `daihon` CLI when
/// installed (Rust fallback otherwise).
#[test]
fn approve_initialises_daihon_registers_root_then_togaki_and_graphs_them() {
    let bin = real_daihon().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|| "daihon".into());
    let w = world(&bin, true);
    assert!(!w.root.join(".daihon.toml").exists());
    assert!(!w.root.join("scenarios").exists());

    // 1st request → plan → approve: Daihon init + root scenario.
    let r = w
        .orch
        .handle_message(&w.project.id, None, "支出と収入を記録できる家計簿 CLI ツールが欲しい")
        .unwrap();
    assert_eq!(r.intent, Intent::DevRequest);
    let plan1 = r.plan.unwrap();
    assert!(scenario_files(&w.root).is_empty(), "nothing is registered before approval");
    let a = w.orch.handle_message(&w.project.id, Some(&r.session_id), "承認します").unwrap();
    assert_eq!(a.intent, Intent::ApprovePlan);

    assert!(w.root.join(".daihon.toml").is_file());
    let gitignore = std::fs::read_to_string(w.root.join(".gitignore")).unwrap();
    assert!(gitignore.lines().any(|l| l.trim() == ".daihon/"), "{gitignore}");
    let files = scenario_files(&w.root);
    assert_eq!(files.len(), 1);
    let first = files[0].clone();
    assert!(file_name(&first).starts_with("01-"), "{}", file_name(&first));
    let root_id = fm_str(&first, "id").unwrap();
    assert!(kantoku_core::daihon::is_valid_scenario_id(&root_id));
    assert_eq!(fm_str(&first, "priority").as_deref(), Some("P0"));
    assert_eq!(fm_str(&first, "status").as_deref(), Some("pending"));
    assert_eq!(fm_str(&first, "kind"), None);
    assert_eq!(fm_str(&first, PLAN_ID_KEY).as_deref(), Some(plan1.id.as_str()));
    let text = std::fs::read_to_string(&first).unwrap();
    assert!(text.contains("家計簿 CLI ツールが欲しい"), "original request is in 概要");
    assert!(text.contains("### Step 1: "));
    assert!(text.contains("- [ ] [auto] s1-c1: "));
    assert_daihon_validates(&w.root, Some(&first));

    // Plan details and context remember the link; event + chat log emitted.
    let plan1 = w.store.lock().unwrap().get_plan(&plan1.id).unwrap();
    assert_eq!(PlanDetails::from_plan(&plan1).daihon_scenario_id.as_deref(), Some(root_id.as_str()));
    assert_eq!(w.orch.overseer_context(&plan1.id).unwrap().daihon_scenario_id.as_deref(), Some(root_id.as_str()));
    let synced: Vec<_> = w
        .sink
        .events()
        .into_iter()
        .filter_map(|e| match e {
            OrchestratorEvent::DaihonSynced {
                scenario_id,
                is_togaki,
                initialized,
                created,
                ..
            } => Some((scenario_id, is_togaki, initialized, created)),
            _ => None,
        })
        .collect();
    assert_eq!(synced, vec![(root_id.clone(), false, true, true)]);
    let msgs = w.store.lock().unwrap().list_messages(&r.session_id).unwrap();
    assert!(msgs
        .iter()
        .any(|m| m.kind == "progress" && m.content.contains("Daihon 台本へ自動登録しました") && m.content.contains("scenarios/01-")));

    // 2nd (additional) request → togaki under the root; 01 untouched.
    let first_bytes = std::fs::read(&first).unwrap();
    let config_bytes = std::fs::read(w.root.join(".daihon.toml")).unwrap();
    let r2 = w
        .orch
        .handle_message(&w.project.id, Some(&r.session_id), "月ごとの集計を CSV にエクスポートする機能も追加して")
        .unwrap();
    assert_eq!(r2.intent, Intent::DevRequest);
    let plan2 = w.orch.approve_plan(&r2.plan.unwrap().id).unwrap();
    let files = scenario_files(&w.root);
    assert_eq!(files.len(), 2);
    assert_eq!(std::fs::read(&first).unwrap(), first_bytes, "01 is not modified by a single byte");
    assert_eq!(std::fs::read(w.root.join(".daihon.toml")).unwrap(), config_bytes);
    let second = files[1].clone();
    assert!(file_name(&second).starts_with("02-"), "{}", file_name(&second));
    assert_eq!(fm_str(&second, "kind").as_deref(), Some("togaki"));
    assert_eq!(fm_str(&second, "parent").as_deref(), Some(root_id.as_str()));
    assert_eq!(fm_str(&second, "priority").as_deref(), Some("P1"));
    assert_eq!(fm_str(&second, PLAN_ID_KEY).as_deref(), Some(plan2.id.as_str()));
    let togaki_id = fm_str(&second, "id").unwrap();
    assert_ne!(togaki_id, root_id);
    assert_daihon_validates(&w.root, Some(&second));
    assert_daihon_validates(&w.root, None);

    // Re-sync of the same plan is idempotent.
    let client = DaihonClient::new(&w.root).with_binary(&bin);
    let again = client
        .sync_approved_plan(&plan2, &PlanDetails::from_plan(&plan2))
        .unwrap();
    assert_eq!(again.outcome, SyncOutcome::AlreadySynced);
    assert_eq!(again.scenario_id, togaki_id);
    assert!(!again.initialized);
    assert_eq!(scenario_files(&w.root).len(), 2);

    // The context graph shows both right away with typed edges.
    let snap = DaihonClient::new(&w.root).with_mode(SnapshotMode::FilesOnly).snapshot().unwrap();
    let store = w.store.lock().unwrap();
    let g = build_context_graph(&store, &[(w.project.id.clone(), snap)]).unwrap();
    let root_node = scenario_node_id(&w.project.id, &root_id);
    let togaki_node = scenario_node_id(&w.project.id, &togaki_id);
    assert_eq!(g.node(&root_node).unwrap().kind, NodeKind::DaihonScenario);
    assert!(g.node(&togaki_node).is_some());
    assert!(g.has_edge(EdgeKind::ParentOf, &root_node, &togaki_node));
    assert!(g.has_edge(EdgeKind::BelongsTo, &root_node, &project_node_id(&w.project.id)));
    assert!(g.has_edge(EdgeKind::BelongsTo, &togaki_node, &project_node_id(&w.project.id)));
    assert!(g.validate().is_empty(), "{:?}", g.validate());
}

/// Without the CLI the Rust fallback creates a config Daihon accepts.
#[test]
fn fallback_without_cli_creates_valid_config_and_scenario() {
    let w = world("/nonexistent/daihon-bin", true);
    std::fs::write(w.root.join(".gitignore"), "target/").unwrap();
    let r = w
        .orch
        .handle_message(&w.project.id, None, "レシート画像から支出を読み取る機能を作って")
        .unwrap();
    w.orch.approve_plan(&r.plan.unwrap().id).unwrap();
    assert!(w.root.join(".daihon.toml").is_file());
    assert_eq!(std::fs::read_to_string(w.root.join(".gitignore")).unwrap(), "target/\n.daihon/\n");
    let files = scenario_files(&w.root);
    assert_eq!(files.len(), 1);
    assert!(file_name(&files[0]).starts_with("01-"));
    assert_daihon_validates(&w.root, None);
}

/// A plan made to continue an unpassed scenario reuses it.
#[test]
fn plan_continuing_an_unpassed_scenario_does_not_duplicate_it() {
    let w = world("/nonexistent/daihon-bin", true);
    let r = w.orch.handle_message(&w.project.id, None, "家計簿 CLI が欲しい").unwrap();
    w.orch.approve_plan(&r.plan.unwrap().id).unwrap();
    let root_id = fm_str(&scenario_files(&w.root)[0], "id").unwrap();

    let r2 = w
        .orch
        .handle_message(&w.project.id, None, "Step 1 で止まっているので通るように実装して")
        .unwrap();
    let plan2 = r2.plan.unwrap();
    assert_eq!(PlanDetails::from_plan(&plan2).target_scenario_id.as_deref(), Some(root_id.as_str()));
    let plan2 = w.orch.approve_plan(&plan2.id).unwrap();
    assert_eq!(scenario_files(&w.root).len(), 1, "no duplicate scenario");
    assert_eq!(PlanDetails::from_plan(&plan2).daihon_scenario_id.as_deref(), Some(root_id.as_str()));
}

/// Existing Daihon projects keep their files; turning the setting off skips sync.
#[test]
fn existing_setup_is_respected_and_sync_can_be_disabled() {
    let w = world("/nonexistent/daihon-bin", false);
    let r = w.orch.handle_message(&w.project.id, None, "家計簿 CLI が欲しい").unwrap();
    w.orch.approve_plan(&r.plan.unwrap().id).unwrap();
    assert!(!w.root.join(".daihon.toml").exists(), "auto-sync off: nothing written");
    assert!(!w
        .sink
        .events()
        .iter()
        .any(|e| matches!(e, OrchestratorEvent::DaihonSynced { .. })));

    // Already initialised project with a hand-written root scenario.
    let w = world("/nonexistent/daihon-bin", true);
    common::copy_dir(&common::daihon_fixture("alpha"), &w.root);
    let before: Vec<(PathBuf, Vec<u8>)> = scenario_files(&w.root)
        .into_iter()
        .map(|p| {
            let b = std::fs::read(&p).unwrap();
            (p, b)
        })
        .collect();
    let toml_before = std::fs::read(w.root.join(".daihon.toml")).ok();
    let r = w.orch.handle_message(&w.project.id, None, "グラフ表示機能を追加して").unwrap();
    let plan = w.orch.approve_plan(&r.plan.unwrap().id).unwrap();
    for (p, b) in &before {
        assert_eq!(&std::fs::read(p).unwrap(), b, "{} untouched", p.display());
    }
    assert_eq!(std::fs::read(w.root.join(".daihon.toml")).ok(), toml_before);
    let after = scenario_files(&w.root);
    assert_eq!(after.len(), before.len() + 1);
    let new = after.iter().find(|p| !before.iter().any(|(b, _)| b == *p)).unwrap();
    assert_eq!(fm_str(new, "kind").as_deref(), Some("togaki"));
    assert_eq!(fm_str(new, PLAN_ID_KEY).as_deref(), Some(plan.id.as_str()));
}

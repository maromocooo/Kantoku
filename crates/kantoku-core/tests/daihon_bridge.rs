//! Daihon bridge: snapshots read through daihon-core (no `daihon` command).

mod common;

use common::daihon_fixture;
use kantoku_core::daihon::{CheckMode, CheckState, DaihonClient, ScenarioKind, SnapshotMode, SnapshotSource};

#[test]
fn file_fallback_reads_scenarios_togaki_steps_runs_and_drift() {
    let snap = DaihonClient::new(daihon_fixture("alpha"))
        .with_mode(SnapshotMode::FilesOnly)
        .snapshot()
        .unwrap();
    assert_eq!(snap.source, SnapshotSource::Files);

    let ids: Vec<_> = snap.scenarios.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, ["onboarding", "onboarding-offline", "export"], "parent → togaki → next");

    let main = snap.scenario("onboarding").unwrap();
    assert_eq!(main.kind, ScenarioKind::Scenario);
    assert_eq!(main.priority, "P0");
    assert_eq!(main.status, "failed");
    assert_eq!((main.passed_steps, main.total_steps), (1, 3));
    assert_eq!(main.stopped_step, Some(2));
    assert_eq!(main.failed_check.as_deref(), Some("s2-c1"));
    assert!(main.summary.as_deref().unwrap().contains("SQLite"));
    assert_eq!(main.tags, vec!["e2e", "memory"]);
    let step2 = main.step(2).unwrap();
    assert_eq!(step2.title, "チャット送受信");
    assert_eq!(step2.checks.len(), 2);
    assert_eq!(step2.checks[1].mode, CheckMode::Manual);
    let failed = main.failed_check_item().unwrap();
    assert_eq!(failed.state, CheckState::Failed);
    assert_eq!(failed.reason.as_deref(), Some("応答が返らずタイムアウトした"));

    // Drift comes from the *latest* run (3 consecutive stops, drifting).
    let drift = main.drift.as_ref().unwrap();
    assert!(drift.is_drifting);
    assert_eq!(drift.consecutive_same_stop, 3);
    assert!(main.is_drifting());

    let togaki = snap.scenario("onboarding-offline").unwrap();
    assert!(togaki.is_togaki());
    assert_eq!(togaki.parent.as_deref(), Some("onboarding"));
    assert_eq!(togaki.blocked_by_parent.as_deref(), Some("onboarding"));
    assert_eq!(snap.togaki_of("onboarding").count(), 1);

    let export = snap.scenario("export").unwrap();
    assert!(export.is_passed());
    assert!(export.tags.is_empty());

    // [DRIFT] warnings: stagnation count, stopped step and failing check.
    assert_eq!(snap.drift_warnings.len(), 1);
    let w = &snap.drift_warnings[0];
    assert_eq!(w.scenario_id, "onboarding");
    assert_eq!(w.stopped_step, Some(2));
    assert_eq!(w.stopped_check.as_deref(), Some("s2-c1"));
    assert_eq!(w.consecutive_same_stop, 3);
    assert_eq!(
        w.failed_check_text.as_deref(),
        Some("チャット入力から俯瞰エージェントへ送信し応答を受け取れる")
    );
    assert!(w.to_line().starts_with("[DRIFT] [P0] onboarding"));

    // Latest run per scenario; the broken run file is skipped.
    let run_ids: Vec<_> = snap.latest_runs.iter().map(|r| r.run_id.as_str()).collect();
    assert_eq!(run_ids, ["20261125-100000-000", "20261124-090000-000"]);
    assert_eq!(snap.latest_runs[0].step_results[0].checks[0].evidence.as_deref(), Some("timeout after 30s"));

    let next = snap.next_task.as_ref().unwrap();
    assert_eq!(next.scenario_id.as_deref(), Some("onboarding"));
    assert_eq!(next.stopped_step, Some(2));
    assert_eq!(next.failed_check_id.as_deref(), Some("s2-c1"));
    assert!(next.drift_detected);

    assert_eq!(snap.top_priority_open().unwrap().id, "onboarding");
}

#[test]
fn file_fallback_honours_custom_dirs_from_daihon_toml() {
    let snap = DaihonClient::new(daihon_fixture("beta"))
        .with_mode(SnapshotMode::FilesOnly)
        .snapshot()
        .unwrap();
    assert_eq!(snap.scenarios.len(), 2);
    let togaki = snap.scenario("onboarding-dark-mode").unwrap();
    assert!(togaki.is_togaki());
    assert_eq!(togaki.status, "failed");
    assert_eq!(togaki.stopped_step, Some(1));
    // Parent passed → togaki is not blocked.
    assert_eq!(togaki.blocked_by_parent, None);
    assert!(snap.next_task.is_none());
    assert!(snap.latest_runs.is_empty());
    assert!(snap.drift_warnings.is_empty());
    assert_eq!(snap.top_priority_open().unwrap().id, "onboarding-dark-mode");
}

#[test]
fn snapshot_serializes_for_the_ui() {
    let snap = DaihonClient::new(daihon_fixture("alpha"))
        .with_mode(SnapshotMode::FilesOnly)
        .snapshot()
        .unwrap();
    let json = serde_json::to_value(&snap).unwrap();
    assert_eq!(json["source"], "files");
    assert_eq!(json["scenarios"][1]["kind"], "togaki");
    assert_eq!(json["drift_warnings"][0]["consecutive_same_stop"], 3);
    let back: kantoku_core::daihon::DaihonSnapshot = serde_json::from_value(json).unwrap();
    assert_eq!(back, snap);
}

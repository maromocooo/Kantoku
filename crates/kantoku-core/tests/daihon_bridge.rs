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

/// Daihon's v2 example (a copy of `examples/v2`): what the app's
/// "Daihon＆作業状況" view needs — the line, priority, personas, progress,
/// the grounds of each check, dependencies still waited for and the declined
/// scenarios with their reasons.
#[test]
fn v2_snapshot_carries_personas_evidence_dependencies_and_declined() {
    let snap = DaihonClient::new(daihon_fixture("v2-example")).snapshot().unwrap();
    assert_eq!(snap.script_version.as_deref(), Some("v2"));
    assert!(snap.personas.iter().any(|p| p.id == "solo-dev" && !p.name.is_empty()), "{:?}", snap.personas);

    let start = snap.scenario("session-start").unwrap();
    assert_eq!(start.title, "作業セッションを作り、一覧で確かめる");
    assert_eq!(start.priority, "P0");
    assert_eq!(start.personas, ["solo-dev"]);
    assert_eq!(start.group.as_deref(), Some("セッション"));
    assert_eq!(start.total_checks, 4);
    assert_eq!(start.passed_checks, 3);
    let c1 = start.steps[0].checks.iter().find(|c| c.id == "s1-c1").unwrap();
    let ev = c1.evidence.as_ref().expect("evidence of s1-c1");
    assert_eq!(ev.by, "script");
    assert_eq!(ev.state, "passed");
    assert_eq!(ev.exit_code, Some(0));
    assert_eq!(ev.script.as_deref(), Some("daihon/state/scripts/session-start/s1-c1.sh"));
    assert!(ev.at.is_some());
    let judged = start.steps[1].checks.iter().find(|c| c.id == "s2-c1").unwrap();
    assert_eq!(judged.evidence.as_ref().unwrap().by, "judge");
    assert!(start.steps[0].checks.iter().find(|c| c.id == "s1-c3").unwrap().evidence.is_none());

    let handoff = snap.scenario("session-handoff").unwrap();
    assert_eq!(handoff.personas, ["two-machine-dev"]);
    assert_eq!(handoff.blocked_by, ["session-start"]);

    let cloud = snap.declined.iter().find(|d| d.id == "cloud-sync").expect("declined scenario");
    assert!(cloud.reason.as_deref().unwrap().contains("外部サービス"), "{cloud:?}");
    assert!(snap.scenario("cloud-sync").is_none(), "declined scenarios are not in the main list");

    // Serialized for the UI and read back (older snapshots without the new
    // fields still deserialize).
    let json = serde_json::to_value(&snap).unwrap();
    let start_json = json["scenarios"].as_array().unwrap().iter().find(|s| s["id"] == "session-start").unwrap();
    assert_eq!(start_json["personas"][0], "solo-dev");
    assert_eq!(start_json["steps"][0]["checks"][0]["evidence"]["by"], "script");
    let back: kantoku_core::daihon::DaihonSnapshot = serde_json::from_value(json).unwrap();
    assert_eq!(back, snap);
}

/// The app's manual-check buttons record `by: human` through daihon-core.
#[test]
fn manual_checks_of_a_v2_script_are_recorded_by_a_human() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("v2");
    common::copy_dir(&daihon_fixture("v2-example"), &root);
    let client = DaihonClient::new(&root);
    let snap = client.snapshot().unwrap();
    let check = snap.scenario("done-notify").unwrap().steps[1].checks.iter().find(|c| c.id == "s2-c2").unwrap().clone();
    assert_eq!(check.mode, CheckMode::Manual);

    let marked = client.mark_check("done-notify", "s2-c2", false, Some("通知センターで文字が小さすぎた")).unwrap();
    assert!(!marked.passed);
    let st: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(root.join("daihon/state/scenarios/done-notify.json")).unwrap(),
    )
    .unwrap();
    let r = &st["checks"]["s2-c2"]["result"];
    assert_eq!(r["by"], "human", "{st:#}");
    assert_eq!(r["state"], "failed");
    assert_eq!(r["evidence"]["summary"], "通知センターで文字が小さすぎた");
    let after = client.snapshot().unwrap();
    let c = after.scenario("done-notify").unwrap().steps[1].checks.iter().find(|c| c.id == "s2-c2").unwrap().clone();
    assert_eq!(c.state, CheckState::Failed);
    assert_eq!(c.evidence.unwrap().by, "human");
}

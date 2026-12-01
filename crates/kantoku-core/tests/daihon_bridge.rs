//! Daihon bridge: CLI client (against a mock `daihon`) and file fallback.

mod common;

use std::time::Duration;

use common::{copy_dir, daihon_fixture, fixtures, write_script};
use kantoku_core::daihon::{
    CheckMode, CheckState, DaihonClient, DaihonError, ScenarioKind, SnapshotMode, SnapshotSource,
    WatchOptions,
};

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

fn mock_daihon(dir: &std::path::Path, root: &std::path::Path, extra: &str) -> std::path::PathBuf {
    let bin = dir.join("daihon");
    let log = dir.join("args.log");
    let status_json = fixtures().join("daihon/alpha-status.json");
    write_script(
        &bin,
        &format!(
            r#"echo "$@" >> "{log}"
{extra}
case "$*" in
  *"status --json"*) cat "{status}" ;;
  *" watch"*)
    cat > "{root}/.daihon/runs/20261126-000000-000-onboarding.json" <<'JSON'
{{"run_id":"20261126-000000-000","scenario_id":"onboarding","new_status":"passed","finished_at":"2026-11-26T00:00:00+09:00"}}
JSON
    echo "watch finished" ;;
  *) echo "unknown command" >&2; exit 2 ;;
esac"#,
            log = log.display(),
            status = status_json.display(),
            root = root.display(),
        ),
    );
    bin
}

#[test]
fn cli_snapshot_uses_status_json_and_merges_step_detail_from_files() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("alpha");
    copy_dir(&daihon_fixture("alpha"), &root);
    let bin = mock_daihon(tmp.path(), &root, "");

    let snap = DaihonClient::new(&root)
        .with_binary(&bin)
        .with_mode(SnapshotMode::CliOnly)
        .snapshot()
        .unwrap();
    assert_eq!(snap.source, SnapshotSource::Cli);
    assert!(snap.cli_error.is_none());
    let main = snap.scenario("onboarding").unwrap();
    // CLI is authoritative for computed fields (4 vs 3 in the run file)...
    assert_eq!(main.drift.as_ref().unwrap().consecutive_same_stop, 4);
    assert_eq!(snap.drift_warnings[0].consecutive_same_stop, 4);
    // ...while steps / checks / summary come from the scenario file.
    assert_eq!(main.steps.len(), 3);
    assert!(main.summary.is_some());
    assert_eq!(
        snap.scenario("onboarding-offline").unwrap().blocked_by_parent.as_deref(),
        Some("onboarding")
    );

    let args = std::fs::read_to_string(tmp.path().join("args.log")).unwrap();
    assert_eq!(args.trim(), format!("--workdir {} status --json", root.display()));
}

#[test]
fn cli_failure_falls_back_to_files_in_auto_mode() {
    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp.path().join("daihon");
    write_script(&bin, "echo 'boom' >&2\nexit 3");
    let client = DaihonClient::new(daihon_fixture("alpha")).with_binary(&bin);

    let snap = client.snapshot().unwrap();
    assert_eq!(snap.source, SnapshotSource::Files);
    assert!(snap.cli_error.as_deref().unwrap().contains("boom"));
    assert_eq!(snap.scenarios.len(), 3);

    let err = client.with_mode(SnapshotMode::CliOnly).snapshot().unwrap_err();
    assert!(matches!(err, DaihonError::CommandFailed { code: Some(3), .. }), "{err:?}");
}

#[test]
fn cli_invalid_json_falls_back_to_files() {
    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp.path().join("daihon");
    write_script(&bin, "echo 'not json'");
    let client = DaihonClient::new(daihon_fixture("alpha")).with_binary(&bin);
    let snap = client.snapshot().unwrap();
    assert_eq!(snap.source, SnapshotSource::Files);
    assert!(matches!(
        client.with_mode(SnapshotMode::CliOnly).snapshot(),
        Err(DaihonError::Parse(_))
    ));
}

#[test]
fn watch_passes_options_and_collects_new_runs() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("alpha");
    copy_dir(&daihon_fixture("alpha"), &root);
    let bin = mock_daihon(tmp.path(), &root, "");

    let outcome = DaihonClient::new(&root)
        .with_binary(&bin)
        .watch(&WatchOptions {
            scenario: Some("onboarding".into()),
            dry_run_notify: true,
            ..Default::default()
        })
        .unwrap();
    assert!(outcome.success);
    assert_eq!(outcome.exit_code, Some(0));
    assert!(outcome.stdout.contains("watch finished"));
    assert_eq!(outcome.new_runs.len(), 1);
    assert_eq!(outcome.new_runs[0].run_id, "20261126-000000-000");
    assert_eq!(outcome.new_runs[0].new_status.as_deref(), Some("passed"));

    let args = std::fs::read_to_string(tmp.path().join("args.log")).unwrap();
    assert_eq!(
        args.trim(),
        format!("--workdir {} watch --scenario onboarding --dry-run-notify", root.display())
    );
}

#[test]
fn watch_times_out_instead_of_hanging() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("alpha");
    copy_dir(&daihon_fixture("alpha"), &root);
    let bin = mock_daihon(tmp.path(), &root, "sleep 5");
    let err = DaihonClient::new(&root)
        .with_binary(&bin)
        .with_timeouts(Duration::from_millis(300), Duration::from_millis(300))
        .watch(&WatchOptions::default())
        .unwrap_err();
    assert!(matches!(err, DaihonError::Timeout { .. }), "{err:?}");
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

//! The watch run inside Kantoku's own process: the desktop app ("run the
//! watch now" and the automatic watch of edited scenarios) and the
//! orchestrator (the watch after a plan, the immediate verification of a
//! capability waiting for it).
//!
//! It is the same watch as `kantoku watch` and the daemon — a [`Watcher`]
//! (one run per repository, state under `.kantoku/`) around the daihon-core
//! runner ([`super::CoreWatchRunner`]); no `daihon` executable is involved.
//! The script is read through daihon-core before and after the run, so the
//! caller gets the scenario status changes (`greet-cli: failed → passed`)
//! and a fresh snapshot to reconcile plan capabilities against.

use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::{RunTrigger, TickOutcome, WatchReport, WatchRunner, WatchTarget, WatchVerdict, Watcher};
use crate::daihon::{DaihonClient, DaihonSnapshot, SnapshotMode};
use crate::settings::NotifySettings;

/// A scenario whose status the run changed (or the scenario it focused on).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusChange {
    pub scenario_id: String,
    pub title: String,
    /// Status before the run (`None` = the scenario was not there).
    #[serde(default)]
    pub from: Option<String>,
    pub to: String,
}

impl StatusChange {
    /// `greet-cli: failed → passed`
    pub fn line(&self) -> String {
        format!("{}: {} → {}", self.scenario_id, self.from.as_deref().unwrap_or("?"), self.to)
    }
}

/// What one in-process watch did (returned to the app by `run_daihon_watch`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppWatchOutcome {
    /// The runner ran to the end and examined the code (false when the run
    /// was skipped, or the watch could not run).
    pub completed: bool,
    /// `None` when the run was skipped (another watch was running, or the
    /// code is unchanged since the last run).
    #[serde(default)]
    pub verdict: Option<WatchVerdict>,
    /// One line for people.
    pub summary: String,
    /// Which runner did it (`daihon-core`).
    pub runner: String,
    #[serde(default)]
    pub scenario: Option<String>,
    /// The full report (per-check results in `verify`) when the run happened.
    #[serde(default)]
    pub report: Option<WatchReport>,
    #[serde(default)]
    pub changes: Vec<StatusChange>,
    pub started_at: String,
}

impl AppWatchOutcome {
    /// One line for plan reports and the event log, e.g.
    /// `見張り（daihon-core）合格: 通った 1・落ちた 0（モデル呼び出し 0 回） — greet-cli: failed → passed`.
    pub fn note(&self) -> String {
        let head = match self.verdict {
            Some(v) => format!("見張り（{}）{}: {}", self.runner, v.label_ja(), self.summary),
            None => format!("見張り（{}）: {}", self.runner, self.summary),
        };
        if self.changes.is_empty() {
            head
        } else {
            let lines: Vec<String> = self.changes.iter().map(StatusChange::line).collect();
            format!("{head} — {}", lines.join(" / "))
        }
    }

    /// Scenarios this run turned to `passed`.
    pub fn newly_passed(&self) -> impl Iterator<Item = &StatusChange> {
        self.changes
            .iter()
            .filter(|c| c.to == "passed" && c.from.as_deref() != Some("passed"))
    }
}

/// [`run`]'s result: the outcome and the script as it is after the run.
#[derive(Debug, Clone)]
pub struct InProcessWatch {
    pub outcome: AppWatchOutcome,
    /// The script after the run (`None` when it cannot be read).
    pub snapshot: Option<DaihonSnapshot>,
}

fn read_snapshot(root: &Path) -> Option<DaihonSnapshot> {
    DaihonClient::new(root).with_mode(SnapshotMode::FilesOnly).snapshot().ok()
}

/// Run the watch of `root` (one scenario or everything due) once in this
/// process. `force` runs even when the code is unchanged since the last
/// completed run (the app's button, the watch after a plan); without it an
/// unchanged tree is skipped (the automatic watch when a project opens).
pub fn run(
    root: &Path,
    scenario: Option<&str>,
    runner: Arc<dyn WatchRunner>,
    force: bool,
    progress: &(dyn Fn(&str) + Sync),
) -> Result<InProcessWatch, String> {
    let before = read_snapshot(root);
    let started_at = chrono::Utc::now().to_rfc3339();
    let runner_name = runner.name().to_string();
    let watcher = Watcher::new(WatchTarget::new(root, scenario.map(str::to_string)), runner).skip_unchanged(!force);
    let tick = watcher.tick_as(RunTrigger::App, progress).map_err(|e| e.to_string())?;
    let snapshot = read_snapshot(root);
    let outcome = match tick {
        TickOutcome::Ran { report } => {
            let completed = report.verdict.completed();
            AppWatchOutcome {
                completed,
                verdict: Some(report.verdict),
                summary: report.summary.clone(),
                runner: runner_name,
                scenario: scenario.map(str::to_string),
                changes: if completed {
                    status_changes(before.as_ref(), snapshot.as_ref(), scenario)
                } else {
                    Vec::new()
                },
                started_at: report.started_at.clone(),
                report: Some(report),
            }
        }
        other => AppWatchOutcome {
            completed: false,
            verdict: None,
            summary: other.summary_ja(),
            runner: runner_name,
            scenario: scenario.map(str::to_string),
            report: None,
            changes: Vec::new(),
            started_at,
        },
    };
    Ok(InProcessWatch { outcome, snapshot })
}

/// Scenarios whose status differs between `before` and `after`, plus the
/// focused scenario even when it did not change.
pub fn status_changes(
    before: Option<&DaihonSnapshot>,
    after: Option<&DaihonSnapshot>,
    focus: Option<&str>,
) -> Vec<StatusChange> {
    let Some(after) = after else {
        return Vec::new();
    };
    after
        .scenarios
        .iter()
        .filter_map(|s| {
            let from = before.and_then(|b| b.scenario(&s.id)).map(|b| b.status.clone());
            let changed = from.as_deref() != Some(s.status.as_str());
            (changed || focus == Some(s.id.as_str())).then(|| StatusChange {
                scenario_id: s.id.clone(),
                title: s.title.clone(),
                from,
                to: s.status.clone(),
            })
        })
        .collect()
}

/// Tell the phone (ntfy) about scenarios that just passed, when the
/// notification settings ask for it (`notify.enabled` and `on_daihon_pass`).
/// `None` when nothing was to be sent.
pub fn notify_passes(notify: &NotifySettings, project: &str, outcome: &AppWatchOutcome) -> Option<Result<(), String>> {
    if !(notify.enabled && notify.on_daihon_pass) {
        return None;
    }
    let passed: Vec<String> = outcome
        .newly_passed()
        .map(|c| format!("・{}（{}）", c.title, c.scenario_id))
        .collect();
    if passed.is_empty() {
        return None;
    }
    let client = crate::notify::NtfyClient::from_settings(notify)?;
    Some(client.send(
        &format!("✅ シナリオが通りました（{project}）"),
        &passed.join("\n"),
        &["white_check_mark"],
        &[],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::watch::{RunnerOutput, WatchRequest};

    struct Fixed(WatchVerdict);

    impl WatchRunner for Fixed {
        fn name(&self) -> &str {
            "fixed"
        }
        fn run_once(&self, _req: &WatchRequest<'_>) -> RunnerOutput {
            RunnerOutput::new(self.0, "決め打ち")
        }
    }

    #[test]
    fn a_run_without_a_script_reports_the_verdict_and_no_changes() {
        let dir = tempfile::tempdir().unwrap();
        let w = run(dir.path(), None, Arc::new(Fixed(WatchVerdict::Passed)), true, &|_| {}).unwrap();
        assert!(w.outcome.completed);
        assert_eq!(w.outcome.verdict, Some(WatchVerdict::Passed));
        assert!(w.outcome.changes.is_empty());
        assert_eq!(w.outcome.note(), "見張り（fixed）合格: 決め打ち");
        let state = crate::watch::load_state(&crate::watch::state_dir_for(dir.path()));
        let t = state.targets.values().next().unwrap();
        assert_eq!(t.last_tick_by, Some(RunTrigger::App));

        // Unchanged code without `force` is skipped (nothing ran).
        let again = run(dir.path(), None, Arc::new(Fixed(WatchVerdict::Passed)), false, &|_| {}).unwrap();
        assert!(!again.outcome.completed);
        assert_eq!(again.outcome.verdict, None);
        assert!(again.outcome.note().contains("飛ばしました"), "{}", again.outcome.note());
    }

    #[test]
    fn not_connected_runs_are_not_completed() {
        let dir = tempfile::tempdir().unwrap();
        let w = run(dir.path(), None, Arc::new(Fixed(WatchVerdict::NotConnected)), true, &|_| {}).unwrap();
        assert!(!w.outcome.completed);
        assert_eq!(w.outcome.verdict, Some(WatchVerdict::NotConnected));
    }

    #[test]
    fn notify_passes_needs_the_setting_and_a_new_pass() {
        let outcome = AppWatchOutcome {
            completed: true,
            verdict: Some(WatchVerdict::Passed),
            summary: String::new(),
            runner: "x".into(),
            scenario: None,
            report: None,
            changes: vec![StatusChange {
                scenario_id: "a".into(),
                title: "A".into(),
                from: Some("passed".into()),
                to: "passed".into(),
            }],
            started_at: String::new(),
        };
        assert_eq!(outcome.newly_passed().count(), 0);
        let off = NotifySettings::default();
        assert!(notify_passes(&off, "p", &outcome).is_none(), "disabled by default");
    }
}

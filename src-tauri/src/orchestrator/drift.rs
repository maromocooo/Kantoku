//! Deviation detection after each worker run, and the course corrections the
//! overseer issues to pull the work back on track.

use serde::{Deserialize, Serialize};

use crate::daihon::{DaihonSnapshot, DriftWarning};
use crate::llm::{DaihonBrief, Deviation, DeviationKind};
use crate::memory::{FileChange, PlanStep};
use crate::process::tail_lines;
use crate::workers::workspace::glob_match;
use crate::workers::{TaskKind, WorkerKind, WorkerRunResult};

/// Instruction issued by the overseer after a deviation, applied on the next
/// cycle of the same step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CourseCorrection {
    pub id: String,
    pub plan_id: String,
    pub step_id: String,
    pub step_position: i64,
    /// Attempt number (1-based) that deviated.
    pub attempt: u32,
    pub deviations: Vec<Deviation>,
    pub instruction: String,
    /// Files that must be reverted (checked again on the next cycle).
    pub offending_files: Vec<String>,
    pub previous_worker: WorkerKind,
    pub created_at: String,
}

impl CourseCorrection {
    /// One-line summary for the chat (no raw logs).
    pub fn chat_summary(&self, next_worker: Option<WorkerKind>) -> String {
        let kinds: Vec<&str> = {
            let mut k: Vec<&str> = self.deviations.iter().map(|d| d.kind.label_ja()).collect();
            k.dedup();
            k
        };
        let mut s = format!(
            "🧭 軌道修正: Step {} で{}を検知したため、本筋に戻す指示を出して",
            self.step_position,
            kinds.join("・")
        );
        match next_worker {
            Some(w) if w != self.previous_worker => s.push_str(&format!("{w} で再実行します。")),
            Some(w) => s.push_str(&format!("{w} に再実行させます。")),
            None => s.push_str("再実行します。"),
        }
        if !self.offending_files.is_empty() {
            let shown: Vec<_> = self.offending_files.iter().take(3).cloned().collect();
            s.push_str(&format!("（脇道の変更: {}）", shown.join(", ")));
        }
        s
    }
}

pub struct DriftInput<'a> {
    pub step: &'a PlanStep,
    pub result: &'a WorkerRunResult,
    /// Daihon state before this attempt (baseline for "new / worsened").
    pub before: Option<&'a DaihonSnapshot>,
    pub after: Option<&'a DaihonSnapshot>,
    /// Scenario the plan is pushing forward (from planning time).
    pub focus_scenario: Option<&'a str>,
    /// The correction this attempt was supposed to apply, if any.
    pub previous_correction: Option<&'a CourseCorrection>,
    pub workdir: &'a std::path::Path,
}

fn warning_for<'a>(s: &'a DaihonSnapshot, focus: Option<&str>) -> Vec<&'a DriftWarning> {
    s.drift_warnings
        .iter()
        .filter(|w| focus.map_or(true, |f| w.scenario_id == f))
        .collect()
}

/// Detect everything that makes this run off-track:
/// * Daihon `[DRIFT]` warning that is new or worse than before the attempt,
/// * changes outside the step's expected paths (or offending files from the
///   previous correction that were not reverted),
/// * non-zero exit / timeout / launch failure,
/// * no file changes in a step that must produce files.
pub fn detect_drift_or_deviation(input: &DriftInput<'_>) -> Vec<Deviation> {
    let mut out = Vec::new();
    let r = input.result;

    if !r.success {
        let detail = if let Some(e) = &r.spawn_error {
            format!("{} を起動できませんでした: {e}", r.worker)
        } else if r.timed_out {
            format!("{} がタイムアウトしました", r.worker)
        } else {
            let tail = tail_lines(&r.stderr, 2);
            let tail = if tail.is_empty() { tail_lines(&r.stdout, 2) } else { tail };
            format!(
                "exit {}{}",
                r.exit_code.map(|c| c.to_string()).unwrap_or_else(|| "?".into()),
                if tail.is_empty() { String::new() } else { format!(": {}", tail.replace('\n', " / ")) }
            )
        };
        out.push(Deviation {
            kind: DeviationKind::WorkerFailed,
            detail,
            files: vec![],
            scenario_id: None,
        });
    }

    // Off-track file changes.
    let mut offending: Vec<String> = Vec::new();
    if !input.step.expected_paths.is_empty() {
        for f in &r.changed_files {
            if f.change == FileChange::Deleted {
                continue;
            }
            if !input.step.expected_paths.iter().any(|p| glob_match(p, &f.path)) {
                offending.push(f.path.clone());
            }
        }
    }
    if let Some(prev) = input.previous_correction {
        for f in &prev.offending_files {
            if input.workdir.join(f).exists() && !offending.contains(f) {
                offending.push(f.clone());
            }
        }
    }
    if !offending.is_empty() {
        out.push(Deviation {
            kind: DeviationKind::OffTrackChanges,
            detail: format!(
                "このステップの範囲（{}）外のファイルを変更: {}",
                input.step.expected_paths.join(", "),
                offending.join(", ")
            ),
            files: offending,
            scenario_id: None,
        });
    }

    // Stagnation: nothing produced by a step that must produce something.
    let kind = input.step.kind.as_deref().and_then(TaskKind::parse);
    if r.success && r.changed_files.is_empty() && kind.is_some_and(TaskKind::expects_changes) {
        out.push(Deviation {
            kind: DeviationKind::NoProgress,
            detail: format!("「{}」なのにファイル変更がありません", input.step.title),
            files: vec![],
            scenario_id: None,
        });
    }

    // Daihon drift that appeared or worsened during this attempt.
    if let Some(after) = input.after {
        for w in warning_for(after, input.focus_scenario) {
            let prev = input
                .before
                .and_then(|b| b.drift_warnings.iter().find(|p| p.scenario_id == w.scenario_id));
            let worsened = match prev {
                None => true,
                Some(p) => {
                    w.consecutive_same_stop > p.consecutive_same_stop
                        || w.code_changes_without_progress > p.code_changes_without_progress
                }
            };
            if worsened {
                out.push(Deviation {
                    kind: DeviationKind::DaihonDrift,
                    detail: w.to_line(),
                    files: vec![],
                    scenario_id: Some(w.scenario_id.clone()),
                });
            }
        }
    }
    out
}

/// Orchestration-relevant summary of a Daihon snapshot.
pub fn brief_from_snapshot(s: &DaihonSnapshot) -> DaihonBrief {
    let next = s.next_task.as_ref();
    let from_next = next
        .and_then(|n| n.scenario_id.as_deref())
        .and_then(|id| s.scenario(id))
        .filter(|sc| !sc.is_passed());
    let top = from_next.or_else(|| s.top_priority_open());
    let mut drift_warnings: Vec<String> = s.drift_warnings.iter().map(DriftWarning::to_line).collect();
    if drift_warnings.is_empty() {
        if let Some(n) = next.filter(|n| n.drift_detected) {
            if let Some(st) = &n.stagnation {
                drift_warnings.push(st.clone());
            }
        }
    }
    match top {
        None => DaihonBrief {
            drift_warnings,
            source: format!("{:?}", s.source).to_lowercase(),
            ..Default::default()
        },
        Some(sc) => {
            let same_as_next = next.and_then(|n| n.scenario_id.as_deref()) == Some(sc.id.as_str());
            let stopped_step_title = sc
                .stopped_step
                .and_then(|n| sc.step(n))
                .map(|st| st.title.clone())
                .or_else(|| next.filter(|_| same_as_next).and_then(|n| n.stopped_step_title.clone()));
            let failed_check_text = sc
                .failed_check_item()
                .map(|c| c.description.clone())
                .or_else(|| next.filter(|_| same_as_next).and_then(|n| n.failed_check_text.clone()));
            DaihonBrief {
                scenario_id: Some(sc.id.clone()),
                scenario_title: Some(sc.title.clone()),
                priority: Some(sc.priority.clone()),
                status: Some(sc.status.clone()),
                stopped_step: sc.stopped_step,
                stopped_step_title,
                failed_check: sc.failed_check.clone(),
                failed_check_text,
                drift_warnings,
                source: format!("{:?}", s.source).to_lowercase(),
            }
        }
    }
}

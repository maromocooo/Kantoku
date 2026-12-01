//! User-observable capability checklist ("できること"), coverage-gap detection,
//! Daihon-verified status transitions, micro progress reports, and file export
//! under `<repo>/.kantoku/reports/`.
//!
//! Core invariants:
//! 1. **Daihon is the source of truth**: every [`CapabilityItem`] carries a
//!    required, non-empty `daihon_check_id`. Existing Daihon scenarios are read
//!    into Kantoku without overwriting them; only when Daihon has no checks yet
//!    does Kantoku propose candidates and persist the user-approved items.
//! 2. **Verification-based `Passed`**: merging all linked parts only moves a
//!    capability to [`CapabilityStatus::VerifyPending`]. Only a fresh pass from
//!    Daihon's watcher promotes it to [`CapabilityStatus::Passed`].
//! 3. **Stale-pass invalidation**: if a linked part merges after a capability
//!    had already reached `Passed`, it reverts immediately to `VerifyPending`
//!    until Daihon re-verifies it after that merge.

use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::parts::{PartState, PartStatus};
use crate::daihon::{CheckMode, CheckState, DaihonSnapshot, ScenarioState};
use crate::memory::Plan;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityStatus {
    #[default]
    Unstarted,
    InProgress,
    VerifyPending,
    Passed,
    Stuck,
}

impl CapabilityStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            CapabilityStatus::Unstarted => "unstarted",
            CapabilityStatus::InProgress => "in_progress",
            CapabilityStatus::VerifyPending => "verify_pending",
            CapabilityStatus::Passed => "passed",
            CapabilityStatus::Stuck => "stuck",
        }
    }

    pub fn label_ja(self) -> &'static str {
        match self {
            CapabilityStatus::Unstarted => "未着手",
            CapabilityStatus::InProgress => "作業中",
            CapabilityStatus::VerifyPending => "検証待ち",
            CapabilityStatus::Passed => "通った",
            CapabilityStatus::Stuck => "詰まり中",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityOrigin {
    /// Loaded from an existing Daihon scenario file (authoritative source of truth).
    #[default]
    Daihon,
    /// Proposed by Kantoku when Daihon had no check items yet (written to Daihon only after user approval).
    Proposed,
}

fn default_check_mode() -> String {
    "auto".into()
}

/// One user-observable "できること" item tied 1:1 to a Daihon check item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityItem {
    /// Required Daihon check ID (e.g. `"s1-c1"`). Never optional or empty.
    pub daihon_check_id: String,
    /// Daihon scenario ID owning this check (set when loaded from or synced to Daihon).
    #[serde(default)]
    pub daihon_scenario_id: Option<String>,
    /// User-facing description of what can be observed/tested.
    pub title: String,
    /// `"auto"` or `"manual"`.
    #[serde(default = "default_check_mode")]
    pub mode: String,
    #[serde(default)]
    pub origin: CapabilityOrigin,
    #[serde(default)]
    pub status: CapabilityStatus,
    /// Latest failure reason or verification note from Daihon.
    #[serde(default)]
    pub latest_note: Option<String>,
    /// RFC 3339 timestamp when this item entered (or re-entered) `VerifyPending`.
    #[serde(default)]
    pub verify_pending_since: Option<String>,
    /// RFC 3339 timestamp when Kantoku dispatched an immediate Daihon verification request.
    #[serde(default)]
    pub verify_requested_at: Option<String>,
    /// RFC 3339 timestamp of the latest linked part merge.
    #[serde(default)]
    pub last_linked_merge_at: Option<String>,
    /// RFC 3339 timestamp of the Daihon verification that last marked this item `Passed`.
    #[serde(default)]
    pub last_verified_at: Option<String>,
    /// True once a linked part merges after a previous pass (or before Daihon verifies).
    /// Blocks stale cached `Passed` states until Daihon checks after `last_linked_merge_at`.
    #[serde(default)]
    pub needs_reverify: bool,
    /// Step-by-step human verification instructions for `mode == "manual"` checks
    /// (what to prepare, what action to take, what to observe to judge OK/NG).
    #[serde(default)]
    pub manual_steps: Vec<String>,
    /// Copy-pasteable commands the human should run when manually verifying this item.
    #[serde(default)]
    pub manual_commands: Vec<String>,
}

impl CapabilityItem {
    pub fn new(
        daihon_check_id: impl Into<String>,
        daihon_scenario_id: Option<String>,
        title: impl Into<String>,
        mode: impl Into<String>,
        origin: CapabilityOrigin,
    ) -> Self {
        let mode_str = mode.into();
        let normalized_mode = if mode_str.eq_ignore_ascii_case("manual") {
            "manual".into()
        } else {
            "auto".into()
        };
        Self {
            daihon_check_id: daihon_check_id.into(),
            daihon_scenario_id,
            title: title.into(),
            mode: normalized_mode,
            origin,
            status: CapabilityStatus::Unstarted,
            latest_note: None,
            verify_pending_since: None,
            verify_requested_at: None,
            last_linked_merge_at: None,
            last_verified_at: None,
            needs_reverify: false,
            manual_steps: Vec::new(),
            manual_commands: Vec::new(),
        }
    }

    pub fn is_manual(&self) -> bool {
        self.mode.eq_ignore_ascii_case("manual")
    }
}

/// Short per-task progress report emitted every time a part finishes and merges.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskProgressReport {
    pub id: String,
    pub part_key: String,
    pub part_title: String,
    pub worker: Option<String>,
    /// `daihon_check_id`s targeted by this task.
    #[serde(default)]
    pub capability_ids: Vec<String>,
    /// Worker's self-reported outcome (`KANTOKU_ACHIEVED:` or summary fallback).
    /// Always labelled as "自己申告" in UI until Daihon verifies the check.
    pub achieved_self_report: String,
    /// Design / implementation decisions the worker made autonomously.
    #[serde(default)]
    pub decisions: Vec<String>,
    /// Spec adjustments or constraints-driven deviations reported by the worker.
    #[serde(default)]
    pub spec_changes: Vec<String>,
    pub created_at: String,
}

/// Build authoritative [`CapabilityItem`]s directly from an existing Daihon
/// scenario's check items (Daihon → Kantoku).
pub fn capabilities_from_daihon_scenario(scenario: &ScenarioState) -> Vec<CapabilityItem> {
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    for step in &scenario.steps {
        for check in &step.checks {
            let cid = check.id.trim();
            if cid.is_empty() || !seen.insert(cid.to_string()) {
                continue;
            }
            let mode = match check.mode {
                CheckMode::Manual => "manual",
                _ => "auto",
            };
            let mut item = CapabilityItem::new(
                cid.to_string(),
                Some(scenario.id.clone()),
                check.description.trim().to_string(),
                mode,
                CapabilityOrigin::Daihon,
            );
            match check.state {
                CheckState::Passed => {
                    item.status = CapabilityStatus::Passed;
                    item.last_verified_at = scenario.last_checked_at.clone();
                    item.needs_reverify = false;
                }
                CheckState::Failed => {
                    item.status = CapabilityStatus::Unstarted;
                    item.latest_note = check.reason.clone();
                }
                CheckState::Pending | CheckState::Skipped => {
                    item.status = CapabilityStatus::Unstarted;
                }
            }
            items.push(item);
        }
    }
    items
}

/// Validate and normalize user-edited or proposed capability items so every item
/// has a non-empty unique `daihon_check_id` and non-empty `title`.
pub fn normalize_capabilities(raw: Vec<CapabilityItem>) -> Vec<CapabilityItem> {
    let mut out = Vec::new();
    let mut used = HashSet::new();
    for (idx, mut item) in raw.into_iter().enumerate() {
        item.title = item.title.trim().to_string();
        if item.title.is_empty() {
            continue;
        }
        let base_id = item.daihon_check_id.trim().to_string();
        let mut cid = if base_id.is_empty() {
            format!("s1-c{}", idx + 1)
        } else {
            base_id
        };
        let mut suffix = 2usize;
        while !used.insert(cid.clone()) {
            cid = format!("s1-c{}", idx + suffix);
            suffix += 1;
        }
        item.daihon_check_id = cid;
        item.mode = if item.mode.eq_ignore_ascii_case("manual") {
            "manual".into()
        } else {
            "auto".into()
        };
        out.push(item);
    }
    out
}

/// Return `daihon_check_id`s that are NOT linked to any part (coverage gap = "抜け").
pub fn unassigned_capability_ids(capabilities: &[CapabilityItem], parts: &[PartState]) -> Vec<String> {
    let covered: HashSet<&str> = parts
        .iter()
        .flat_map(|p| p.capability_ids.iter().map(String::as_str))
        .collect();
    capabilities
        .iter()
        .filter(|c| !covered.contains(c.daihon_check_id.as_str()))
        .map(|c| c.daihon_check_id.clone())
        .collect()
}

/// Record that a linked part was newly merged at `merged_at` (RFC 3339).
///
/// Any capability linked to this part — **even one that was already `Passed`** —
/// is invalidated (`needs_reverify = true`), loses its `Passed` status in favour
/// of `VerifyPending`, and clears `verify_requested_at` so a fresh immediate
/// Daihon verification request is triggered once all linked parts are merged.
pub fn mark_linked_capabilities_merged(
    capabilities: &mut [CapabilityItem],
    part_capability_ids: &[String],
    merged_at: &str,
) {
    let targets: HashSet<&str> = part_capability_ids.iter().map(String::as_str).collect();
    for cap in capabilities.iter_mut() {
        if !targets.contains(cap.daihon_check_id.as_str()) {
            continue;
        }
        cap.last_linked_merge_at = Some(merged_at.to_string());
        cap.needs_reverify = true;
        cap.verify_requested_at = None;
        if cap.status == CapabilityStatus::Passed {
            cap.status = CapabilityStatus::VerifyPending;
            cap.verify_pending_since = Some(merged_at.to_string());
        } else if cap.status == CapabilityStatus::VerifyPending {
            // Restart the verification wait timer for this new merge.
            cap.verify_pending_since = Some(merged_at.to_string());
        }
    }
}

fn parse_ts(raw: Option<&str>) -> Option<DateTime<Utc>> {
    raw.and_then(|s| DateTime::parse_from_rfc3339(s.trim()).ok())
        .map(|dt| dt.with_timezone(&Utc))
}

/// True when Daihon's check timestamp is strictly newer than the latest linked
/// merge (or when a fresh watch started at `fresh_watch_started_at` >= merge
/// timestamp confirmed the check).
fn is_daihon_fresh_after_merge(
    scenario_last_checked: Option<&str>,
    last_linked_merge_at: Option<&str>,
    fresh_watch_started_at: Option<&str>,
) -> bool {
    let Some(merge_ts) = parse_ts(last_linked_merge_at) else {
        return true;
    };
    if let Some(checked_ts) = parse_ts(scenario_last_checked) {
        if checked_ts > merge_ts {
            return true;
        }
        // Daihon CLI often writes whole-second timestamps (e.g. `...05Z`), while
        // `last_linked_merge_at` may include subseconds inside the same second
        // when a fresh watch ran immediately after the merge.
        if let Some(watch_ts) = parse_ts(fresh_watch_started_at) {
            if watch_ts >= merge_ts && checked_ts.timestamp() >= watch_ts.timestamp() {
                return true;
            }
        }
        return false;
    }
    // If a fresh watch ran after the merge and the scenario file recorded Passed
    // even without `last_checked_at`, trust that explicit fresh watch run.
    if let Some(watch_ts) = parse_ts(fresh_watch_started_at) {
        return watch_ts >= merge_ts;
    }
    false
}

fn find_daihon_check<'a>(
    snapshot: &'a DaihonSnapshot,
    cap: &CapabilityItem,
    target_scenario_id: Option<&str>,
) -> Option<(&'a ScenarioState, &'a crate::daihon::CheckItem)> {
    let preferred_id = cap.daihon_scenario_id.as_deref().or(target_scenario_id);
    if let Some(sid) = preferred_id {
        if let Some(sc) = snapshot.scenarios.iter().find(|s| s.id == sid) {
            if let Some(ch) = sc
                .steps
                .iter()
                .flat_map(|st| st.checks.iter())
                .find(|c| c.id == cap.daihon_check_id)
            {
                return Some((sc, ch));
            }
        }
    }
    for sc in &snapshot.scenarios {
        if let Some(ch) = sc
            .steps
            .iter()
            .flat_map(|st| st.checks.iter())
            .find(|c| c.id == cap.daihon_check_id)
        {
            return Some((sc, ch));
        }
    }
    None
}

/// Recompute every capability's status from linked parts + authoritative Daihon
/// watcher results.
///
/// * Merging all linked parts NEVER marks a capability `Passed` — it stops at
///   `VerifyPending`.
/// * Only Daihon's watcher marking the matching `daihon_check_id` as `Passed`
///   (and fresher than `last_linked_merge_at` when `needs_reverify` is true)
///   promotes it to `Passed`.
///
/// Returns the `daihon_check_id`s currently in `VerifyPending` that have not
/// yet had an immediate verification request dispatched (`verify_requested_at.is_none()`).
pub fn recompute_capability_statuses(
    capabilities: &mut [CapabilityItem],
    parts: &[PartState],
    daihon: Option<&DaihonSnapshot>,
    target_scenario_id: Option<&str>,
    now_rfc3339: &str,
    fresh_watch_started_at: Option<&str>,
) -> Vec<String> {
    let mut needs_verify_request = Vec::new();

    for cap in capabilities.iter_mut() {
        let linked: Vec<&PartState> = parts
            .iter()
            .filter(|p| p.capability_ids.iter().any(|id| id == &cap.daihon_check_id))
            .collect();

        let daihon_match = daihon.and_then(|snap| find_daihon_check(snap, cap, target_scenario_id));

        // 1. Check whether Daihon's watcher has verified this item as Passed
        //    after any linked merge.
        if let Some((sc, ch)) = daihon_match {
            if ch.state == CheckState::Passed {
                let fresh = !cap.needs_reverify
                    || is_daihon_fresh_after_merge(
                        sc.last_checked_at.as_deref(),
                        cap.last_linked_merge_at.as_deref(),
                        fresh_watch_started_at,
                    );
                if fresh {
                    cap.status = CapabilityStatus::Passed;
                    cap.needs_reverify = false;
                    cap.verify_pending_since = None;
                    cap.last_verified_at = sc.last_checked_at.clone().or_else(|| Some(now_rfc3339.to_string()));
                    cap.latest_note = None;
                    continue;
                }
            }
        }

        // 2. Otherwise derive progress from linked parts (NEVER `Passed`).
        let any_failed = linked
            .iter()
            .any(|p| matches!(p.status, PartStatus::Failed | PartStatus::NeedsInput));
        let any_active = linked.iter().any(|p| {
            matches!(
                p.status,
                PartStatus::Running
                    | PartStatus::Verifying
                    | PartStatus::ReviewPending
                    | PartStatus::Approved
                    | PartStatus::Revising
                    | PartStatus::Merging
            )
        });
        let merged_count = linked.iter().filter(|p| p.status == PartStatus::Merged).count();

        if any_failed {
            cap.status = CapabilityStatus::Stuck;
            cap.verify_pending_since = None;
            if let Some(err) = linked.iter().find_map(|p| p.error.as_deref()) {
                cap.latest_note = Some(err.to_string());
            }
        } else if any_active || (merged_count > 0 && merged_count < linked.len()) {
            cap.status = CapabilityStatus::InProgress;
            cap.verify_pending_since = None;
        } else if !linked.is_empty() && merged_count == linked.len() {
            // Check if Daihon (or the user for a manual check) actively failed
            // this check AFTER the latest merge.
            let post_merge_daihon_fail = daihon_match.and_then(|(sc, ch)| {
                if ch.state == CheckState::Failed
                    && is_daihon_fresh_after_merge(
                        sc.last_checked_at.as_deref(),
                        cap.last_linked_merge_at.as_deref(),
                        fresh_watch_started_at,
                    )
                {
                    Some(ch.reason.clone().unwrap_or_else(|| {
                        if cap.is_manual() {
                            "手動確認で NG が記録されました".into()
                        } else {
                            "Daihon の見張りチェックが失敗しました".into()
                        }
                    }))
                } else {
                    None
                }
            });
            if let Some(reason) = post_merge_daihon_fail {
                cap.status = CapabilityStatus::Stuck;
                cap.latest_note = Some(reason);
                cap.verify_pending_since = None;
            } else {
                cap.status = CapabilityStatus::VerifyPending;
                if cap.verify_pending_since.is_none() {
                    cap.verify_pending_since = Some(now_rfc3339.to_string());
                }
                // Manual checks are verified by the human, NOT by `daihon watch`
                // (which skips `[manual]` checks). Never trigger a redundant auto-watch
                // solely for a manual item.
                if !cap.is_manual() && cap.verify_requested_at.is_none() {
                    needs_verify_request.push(cap.daihon_check_id.clone());
                }
            }
        } else {
            // No linked parts have started yet; keep prior Passed only if Daihon
            // had already passed it and nothing invalidated it.
            if cap.status == CapabilityStatus::Passed && !cap.needs_reverify {
                // Retain existing Daihon pass when no new merge happened.
            } else if cap.is_manual()
                && daihon_match.is_some_and(|(_, ch)| ch.state == CheckState::Failed)
                && fresh_watch_started_at.is_some()
            {
                cap.status = CapabilityStatus::Stuck;
                cap.verify_pending_since = None;
                cap.latest_note = daihon_match
                    .and_then(|(_, ch)| ch.reason.clone())
                    .or_else(|| Some("手動確認で NG が記録されました".into()));
            } else {
                cap.status = CapabilityStatus::Unstarted;
                cap.verify_pending_since = None;
            }
        }
    }

    needs_verify_request
}

/// Format one micro progress report for the chat timeline, clearly marking the
/// worker's `KANTOKU_ACHIEVED` statement as self-reported ("自己申告").
pub fn render_progress_report_chat(
    report: &TaskProgressReport,
    capabilities: &[CapabilityItem],
    merged_count: usize,
    total_parts: usize,
) -> String {
    let mut lines = Vec::new();
    let worker_tag = report
        .worker
        .as_deref()
        .map(|w| format!("（{w}）"))
        .unwrap_or_default();
    lines.push(format!(
        "🧩✔️ タスク完了「{}」{worker_tag}（統合 {merged_count}/{total_parts}）",
        report.part_title
    ));
    if !report.capability_ids.is_empty() {
        let cap_labels: Vec<String> = report
            .capability_ids
            .iter()
            .map(|id| {
                capabilities
                    .iter()
                    .find(|c| c.daihon_check_id == *id)
                    .map(|c| {
                        let status_label = if c.is_manual() && c.status == CapabilityStatus::VerifyPending {
                            "手動確認待ち（あなた）"
                        } else {
                            c.status.label_ja()
                        };
                        format!("`{}` {}〔{}〕", c.daihon_check_id, c.title, status_label)
                    })
                    .unwrap_or_else(|| format!("`{id}`"))
            })
            .collect();
        lines.push(format!("- **対象項目**: {}", cap_labels.join(" / ")));
    }
    lines.push(format!(
        "- **できるようになったこと（実装エージェントの自己申告・Daihon 未検証）**: {}",
        report.achieved_self_report
    ));
    if !report.decisions.is_empty() {
        lines.push(format!(
            "- **エージェントが自分で決めたこと**: {}",
            report.decisions.join(" ／ ")
        ));
    }
    if !report.spec_changes.is_empty() {
        lines.push(format!(
            "- **仕様からの変更・調整**: {}",
            report.spec_changes.join(" ／ ")
        ));
    }
    lines.join("\n")
}

fn short_plan_id(plan_id: &str) -> String {
    let clean: String = plan_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .take(8)
        .collect();
    if clean.is_empty() {
        "plan".into()
    } else {
        clean
    }
}

/// Append a micro progress report to `<root>/.kantoku/reports/<plan>.md` and
/// `.jsonl` so external tools (e.g. Kakehashi journals) can consume the same
/// structured progress stream.
pub fn append_progress_report_files(
    root: &Path,
    plan: &Plan,
    report: &TaskProgressReport,
    capabilities: &[CapabilityItem],
) -> std::io::Result<(PathBuf, PathBuf)> {
    let dir = root.join(".kantoku").join("reports");
    std::fs::create_dir_all(&dir)?;
    let sid = short_plan_id(&plan.id);
    let md_path = dir.join(format!("{sid}.md"));
    let jsonl_path = dir.join(format!("{sid}.jsonl"));

    let write_header = !md_path.exists();
    let mut md = OpenOptions::new().create(true).append(true).open(&md_path)?;
    if write_header {
        writeln!(md, "# Kantoku 進捗ログ: {}", plan.goal)?;
        writeln!(md, "plan_id: `{}`\n", plan.id)?;
    }
    writeln!(
        md,
        "## {} — {} (`{}` / {})\n",
        report.created_at,
        report.part_title,
        report.part_key,
        report.worker.as_deref().unwrap_or("-")
    )?;
    if !report.capability_ids.is_empty() {
        let labels: Vec<String> = report
            .capability_ids
            .iter()
            .map(|id| {
                capabilities
                    .iter()
                    .find(|c| c.daihon_check_id == *id)
                    .map(|c| format!("`{}` {} ({})", c.daihon_check_id, c.title, c.status.label_ja()))
                    .unwrap_or_else(|| format!("`{id}`"))
            })
            .collect();
        writeln!(md, "- 対象項目: {}", labels.join(", "))?;
    }
    writeln!(
        md,
        "- できるようになったこと（自己申告）: {}",
        report.achieved_self_report
    )?;
    for d in &report.decisions {
        writeln!(md, "- 自律判断: {d}")?;
    }
    for s in &report.spec_changes {
        writeln!(md, "- 仕様変更・調整: {s}")?;
    }
    writeln!(md)?;

    let mut jl = OpenOptions::new().create(true).append(true).open(&jsonl_path)?;
    if let Ok(line) = serde_json::to_string(report) {
        writeln!(jl, "{line}")?;
    }
    Ok((md_path, jsonl_path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daihon::{CheckItem, ScenarioKind, ScenarioStep, SnapshotSource};

    fn make_part(key: &str, cap_ids: &[&str], status: PartStatus) -> PartState {
        PartState {
            step_id: format!("st-{key}"),
            part_key: key.into(),
            title: key.into(),
            capability_ids: cap_ids.iter().map(|s| s.to_string()).collect(),
            status,
            ..Default::default()
        }
    }

    fn make_snapshot(scenario_id: &str, check_id: &str, state: CheckState, checked_at: Option<&str>) -> DaihonSnapshot {
        DaihonSnapshot {
            project_root: "/tmp/demo".into(),
            source: SnapshotSource::Files,
            scenarios: vec![ScenarioState {
                id: scenario_id.into(),
                title: "demo".into(),
                kind: ScenarioKind::Scenario,
                parent: None,
                blocked_by_parent: None,
                priority: "P0".into(),
                status: if state == CheckState::Passed { "passed" } else { "pending" }.into(),
                summary: None,
                tags: vec![],
                path: None,
                passed_steps: if state == CheckState::Passed { 1 } else { 0 },
                total_steps: 1,
                stopped_step: None,
                failed_check: None,
                drift: None,
                last_checked_at: checked_at.map(ToString::to_string),
                last_checked_by: checked_at.map(|_| "codex".into()),
                steps: vec![ScenarioStep {
                    number: 1,
                    title: "Step 1".into(),
                    status: if state == CheckState::Passed { "passed" } else { "pending" }.into(),
                    failed_check: None,
                    checks: vec![CheckItem {
                        id: check_id.into(),
                        mode: CheckMode::Auto,
                        state,
                        description: "キーボード入力を受け付ける".into(),
                        reason: if state == CheckState::Failed {
                            Some("キーイベントが届かない".into())
                        } else {
                            None
                        },
                        evidence: None,
                        stale: false,
                    }],
                }],
                personas: vec![],
                blocked_by: vec![],
                group: None,
                passed_checks: 0,
                total_checks: 1,
            }],
            next_task: None,
            latest_runs: vec![],
            drift_warnings: vec![],
            stale_scenarios: vec![],
            cli_error: None,
            captured_at: "2026-11-30T10:00:00Z".into(),
            script_version: None,
            declined: vec![],
            personas: vec![],
        }
    }

    #[test]
    fn parts_all_merged_without_daihon_pass_stays_verify_pending_not_passed() {
        let mut caps = vec![CapabilityItem::new(
            "s1-c1",
            Some("seguito-main".into()),
            "キーボード入力を受け付ける",
            "auto",
            CapabilityOrigin::Daihon,
        )];
        let parts = vec![
            make_part("kbd-capture", &["s1-c1"], PartStatus::Merged),
            make_part("kbd-forward", &["s1-c1"], PartStatus::Merged),
        ];

        // Even when ALL linked parts are Merged, without Daihon passing s1-c1 it MUST be VerifyPending (NEVER Passed).
        let pending_snap = make_snapshot("seguito-main", "s1-c1", CheckState::Pending, None);
        let to_verify = recompute_capability_statuses(
            &mut caps,
            &parts,
            Some(&pending_snap),
            Some("seguito-main"),
            "2026-11-30T10:00:00Z",
            None,
        );
        assert_eq!(caps[0].status, CapabilityStatus::VerifyPending);
        assert_eq!(caps[0].verify_pending_since.as_deref(), Some("2026-11-30T10:00:00Z"));
        assert_eq!(to_verify, vec!["s1-c1".to_string()]);

        // Only when Daihon marks s1-c1 Passed does it become Passed.
        let passed_snap = make_snapshot(
            "seguito-main",
            "s1-c1",
            CheckState::Passed,
            Some("2026-11-30T10:01:00Z"),
        );
        let to_verify_after = recompute_capability_statuses(
            &mut caps,
            &parts,
            Some(&passed_snap),
            Some("seguito-main"),
            "2026-11-30T10:01:05Z",
            None,
        );
        assert_eq!(caps[0].status, CapabilityStatus::Passed);
        assert!(caps[0].verify_pending_since.is_none());
        assert!(to_verify_after.is_empty());
    }

    #[test]
    fn passed_capability_reverts_to_verify_pending_after_new_linked_merge() {
        let mut caps = vec![CapabilityItem::new(
            "s1-c1",
            Some("seguito-main".into()),
            "キーボード入力を受け付ける",
            "auto",
            CapabilityOrigin::Daihon,
        )];
        let mut parts = vec![
            make_part("kbd-core", &["s1-c1"], PartStatus::Merged),
            make_part("kbd-ime", &["s1-c1"], PartStatus::Pending),
        ];

        // Step 1: Daihon verifies s1-c1 as Passed at 10:01:00Z.
        let snap_t1 = make_snapshot(
            "seguito-main",
            "s1-c1",
            CheckState::Passed,
            Some("2026-11-30T10:01:00Z"),
        );
        recompute_capability_statuses(
            &mut caps,
            &parts,
            Some(&snap_t1),
            Some("seguito-main"),
            "2026-11-30T10:01:01Z",
            None,
        );
        assert_eq!(caps[0].status, CapabilityStatus::Passed);

        // Step 2: Another linked part (`kbd-ime`) merges at 10:05:00Z.
        parts[1].status = PartStatus::Merged;
        mark_linked_capabilities_merged(&mut caps, &parts[1].capability_ids, "2026-11-30T10:05:00Z");
        assert_eq!(caps[0].status, CapabilityStatus::VerifyPending);
        assert!(caps[0].needs_reverify);
        assert_eq!(caps[0].verify_pending_since.as_deref(), Some("2026-11-30T10:05:00Z"));

        // Step 3: Recomputing with the OLD Daihon snapshot (10:01:00Z <= 10:05:00Z)
        // MUST NOT restore Passed — it MUST stay VerifyPending and request re-verification.
        let to_verify = recompute_capability_statuses(
            &mut caps,
            &parts,
            Some(&snap_t1),
            Some("seguito-main"),
            "2026-11-30T10:05:05Z",
            None,
        );
        assert_eq!(caps[0].status, CapabilityStatus::VerifyPending);
        assert_eq!(to_verify, vec!["s1-c1".to_string()]);

        // Step 4: Daihon re-verifies AFTER the new merge (10:06:00Z > 10:05:00Z) and passes.
        let snap_t2 = make_snapshot(
            "seguito-main",
            "s1-c1",
            CheckState::Passed,
            Some("2026-11-30T10:06:00Z"),
        );
        recompute_capability_statuses(
            &mut caps,
            &parts,
            Some(&snap_t2),
            Some("seguito-main"),
            "2026-11-30T10:06:01Z",
            None,
        );
        assert_eq!(caps[0].status, CapabilityStatus::Passed);
        assert!(!caps[0].needs_reverify);
        assert!(caps[0].verify_pending_since.is_none());
    }

    #[test]
    fn unassigned_capabilities_detected_as_coverage_gap() {
        let caps = vec![
            CapabilityItem::new("s1-c1", None, "アプリ一覧を出せる", "auto", CapabilityOrigin::Daihon),
            CapabilityItem::new("s1-c2", None, "キーボード入力を受け付ける", "auto", CapabilityOrigin::Daihon),
            CapabilityItem::new("s1-c3", None, "Command+N でウィンドウが増える", "auto", CapabilityOrigin::Daihon),
        ];
        let parts = vec![make_part("app-list", &["s1-c1"], PartStatus::Pending)];
        let gaps = unassigned_capability_ids(&caps, &parts);
        assert_eq!(gaps, vec!["s1-c2".to_string(), "s1-c3".to_string()]);
    }

    #[test]
    fn manual_verify_pending_skips_auto_daihon_watch_request() {
        let mut caps = vec![
            CapabilityItem::new("s1-c1", Some("demo".into()), "自動テスト項目", "auto", CapabilityOrigin::Daihon),
            CapabilityItem::new("s1-c2", Some("demo".into()), "実機手動確認項目", "manual", CapabilityOrigin::Daihon),
        ];
        let parts = vec![
            make_part("p-auto", &["s1-c1"], PartStatus::Merged),
            make_part("p-manual", &["s1-c2"], PartStatus::Merged),
        ];
        let to_verify = recompute_capability_statuses(
            &mut caps,
            &parts,
            None,
            Some("demo"),
            "2026-12-01T12:00:00Z",
            None,
        );
        assert_eq!(caps[0].status, CapabilityStatus::VerifyPending);
        assert_eq!(caps[1].status, CapabilityStatus::VerifyPending);
        assert_eq!(
            to_verify,
            vec!["s1-c1".to_string()],
            "only auto checks should request automatic daihon watch; manual checks wait for the user"
        );
    }
}

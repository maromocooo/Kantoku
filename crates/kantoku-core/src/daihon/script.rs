//! Kantoku's view of a Daihon script, read through Daihon's shared crate
//! [`daihon_core`] — the only place that interprets the script format (v1 and
//! v2). Kantoku keeps no parser of its own; this module only maps
//! daihon-core's model onto the snapshot types the app and the orchestrator
//! already use ([`ScenarioState`], [`ScenarioStep`], [`CheckItem`]).
//!
//! * v1 (`scenarios/*.md` with check markers): the statuses written in the
//!   files are shown as they are (as before), check markers such as `[-]` are
//!   kept.
//! * v2 (`daihon/` with `spec.md` and `state/`): statuses are derived by
//!   daihon-core (scenario-format 19 章). Declined scenarios are left out.

use std::path::{Path, PathBuf};

use daihon_core::derive::{CheckView, ScenarioView};
use daihon_core::{CheckStatus, CoreError, Mode, Project, ScenarioEntry, Status, Version};

use super::{
    CheckEvidence, CheckItem, CheckMode, CheckState, DaihonError, DeclinedScenario, PersonaInfo, Result, ScenarioKind,
    ScenarioState, ScenarioStep,
};

/// Open the script of `root` (`Ok(None)` when the repository has none).
pub fn open_project(root: &Path) -> Result<Option<Project>> {
    match Project::open(root) {
        Ok(p) => Ok(Some(p)),
        Err(CoreError::NotFound(_)) => Ok(None),
        Err(e) => Err(core_err(e)),
    }
}

pub(crate) fn core_err(e: CoreError) -> DaihonError {
    match e {
        CoreError::Io(msg) => DaihonError::Io {
            path: PathBuf::from(msg.clone()),
            source: std::io::Error::other(msg),
        },
        other => DaihonError::Parse(other.to_string()),
    }
}

/// The v1 scenario directory and the v1 state directory (`.daihon`) from
/// `.daihon.toml` (daihon-core's reading of it; defaults otherwise).
pub fn configured_dirs(root: &Path) -> (PathBuf, PathBuf) {
    let cfg = daihon_core::CoreConfig::load(&daihon_core::FsSource::new(root));
    (root.join(&cfg.scenarios_dir), root.join(&cfg.state_dir))
}

/// True when `root` holds a v2 script (`<script_dir>/spec.md`).
pub fn is_v2(root: &Path) -> bool {
    let src = daihon_core::FsSource::new(root);
    let cfg = daihon_core::CoreConfig::load(&src);
    matches!(daihon_core::detect(&src, &cfg), daihon_core::Detected::V2 { .. })
}

/// Every scenario of the script at `root` as Kantoku snapshot entries (empty
/// when there is no script).
pub fn read_scenarios(root: &Path) -> Result<Vec<ScenarioState>> {
    let Some(project) = open_project(root)? else {
        return Ok(Vec::new());
    };
    Ok(scenarios_of(&project))
}

/// Map a loaded project onto snapshot entries.
pub fn scenarios_of(project: &Project) -> Vec<ScenarioState> {
    let report = daihon_core::status_report(&project.script);
    project
        .script
        .scenarios
        .iter()
        .filter(|e| !e.declined)
        .map(|e| scenario_state(project, e, report.scenario(&e.id)))
        .collect()
}

/// What a snapshot shows about the script as a whole.
pub struct ScriptOverview {
    /// `v1` / `v2`.
    pub version: String,
    pub declined: Vec<DeclinedScenario>,
    pub personas: Vec<PersonaInfo>,
}

/// The script's version, declined scenarios (with their reasons) and personas.
pub fn overview_of(project: &Project) -> ScriptOverview {
    ScriptOverview {
        version: match project.script.version {
            Version::V2 => "v2".into(),
            _ => "v1".into(),
        },
        declined: project
            .script
            .scenarios
            .iter()
            .filter(|e| e.declined)
            .map(|e| DeclinedScenario {
                id: e.id.clone(),
                summary: e.summary.clone(),
                priority: e.priority.map(|p| p.to_string()),
                personas: e.personas.clone(),
                reason: e.reason.clone(),
            })
            .collect(),
        personas: project
            .script
            .personas
            .iter()
            .map(|p| PersonaInfo {
                id: p.id.clone(),
                name: p.name.clone(),
            })
            .collect(),
    }
}

/// Longest log excerpt shown with a check's evidence.
const EVIDENCE_LOG_LIMIT: usize = 400;

fn evidence_of(r: &daihon_core::state::Record) -> CheckEvidence {
    let ev = &r.evidence;
    CheckEvidence {
        state: serde_json::to_value(r.state)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default(),
        by: r.by.to_string(),
        actor: r.actor.clone(),
        at: r.at.clone(),
        summary: ev.summary.clone(),
        script: ev.script.clone(),
        exit_code: ev.exit_code,
        log: ev.log.as_ref().map(|l| {
            let clipped: String = l.chars().take(EVIDENCE_LOG_LIMIT).collect();
            if clipped.len() < l.len() {
                format!("{clipped}…")
            } else {
                clipped
            }
        }),
        probability: ev.probability.map(|p| format!("{p}")),
        rehearsal: ev.rehearsal.clone(),
        env: ev.env.clone(),
        device: ev.device.clone(),
    }
}

/// Read one v1 scenario file from text (`None` when it has no `id`).
/// `path` is what ends up in [`ScenarioState::path`].
pub fn scenario_from_v1_text(text: &str, path: Option<&str>) -> Option<ScenarioState> {
    let mut issues = Vec::new();
    let rel = path.unwrap_or("scenario.md");
    let parsed = daihon_core::legacy::parse_v1_file(text, rel, &mut issues)?;
    let mut st = v1_state(&parsed.entry, &parsed.state);
    st.path = path.map(str::to_string);
    Some(st)
}

/// All front matter keys of a v1 scenario file (`kantoku_plan_id` included),
/// as daihon-core reads them. `None` when the file has no `id`.
pub fn v1_front_matter(text: &str) -> Option<serde_json::Map<String, serde_json::Value>> {
    let mut issues = Vec::new();
    let parsed = daihon_core::legacy::parse_v1_file(text, "scenario.md", &mut issues)?;
    parsed.entry.legacy.map(|l| l.front_matter)
}

/// A front matter value as a string (numbers too), `None` for null / lists.
pub fn fm_string(map: &serde_json::Map<String, serde_json::Value>, key: &str) -> Option<String> {
    match map.get(key)? {
        serde_json::Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn mode_of(m: Mode) -> CheckMode {
    match m {
        Mode::Auto => CheckMode::Auto,
        Mode::Manual => CheckMode::Manual,
        Mode::Other => CheckMode::Other,
    }
}

fn marker_state(marker: Option<&str>) -> CheckState {
    match marker.map(str::trim) {
        Some("x" | "X") => CheckState::Passed,
        Some("!") => CheckState::Failed,
        Some("-" | "~") => CheckState::Skipped,
        _ => CheckState::Pending,
    }
}

fn scenario_state(project: &Project, e: &ScenarioEntry, view: Option<&ScenarioView>) -> ScenarioState {
    let mut st = match (project.script.version, view) {
        (Version::V2, Some(v)) => v2_state(e, v),
        _ => {
            let empty = daihon_core::state::ScenarioState::new(&e.id);
            let state = project.script.state.scenarios.get(&e.id).unwrap_or(&empty);
            v1_state(e, state)
        }
    };
    st.path = e
        .detail
        .as_ref()
        .map(|d| project.abs(&d.path).to_string_lossy().into_owned());
    st
}

/// v1: what the files say (front matter / step `status`, check markers).
fn v1_state(e: &ScenarioEntry, state: &daihon_core::state::ScenarioState) -> ScenarioState {
    let legacy = e.legacy.as_ref();
    let fm = legacy.map(|l| &l.front_matter);
    let mut steps = Vec::new();
    if let Some(d) = &e.detail {
        for (i, s) in d.steps.iter().enumerate() {
            let checks: Vec<CheckItem> = s
                .checks
                .iter()
                .map(|c| CheckItem {
                    id: c.id.clone(),
                    mode: mode_of(c.mode),
                    state: marker_state(legacy.and_then(|l| l.markers.get(&c.id)).map(String::as_str)),
                    description: c.text.clone(),
                    reason: state
                        .checks
                        .get(&c.id)
                        .and_then(|ce| ce.result.as_ref())
                        .and_then(|r| r.evidence.summary.clone()),
                    evidence: None,
                    stale: false,
                })
                .collect();
            let status = legacy
                .and_then(|l| l.step_statuses.get(i).cloned().flatten())
                .unwrap_or_else(|| "pending".into());
            let failed_check = checks.iter().find(|c| c.state == CheckState::Failed).map(|c| c.id.clone());
            steps.push(ScenarioStep {
                number: s.number as u32,
                title: s.title.clone(),
                status,
                failed_check,
                checks,
            });
        }
    }
    let priority = e
        .priority
        .map(|p| p.to_string())
        .or_else(|| fm.and_then(|m| fm_string(m, "priority")))
        .unwrap_or_else(|| "P9".into());
    finish(ScenarioState {
        id: e.id.clone(),
        title: fm.and_then(|m| fm_string(m, "title")).unwrap_or_else(|| e.id.clone()),
        kind: if legacy.is_some_and(|l| l.togaki) {
            ScenarioKind::Togaki
        } else {
            ScenarioKind::Scenario
        },
        parent: legacy.and_then(|l| l.parent.clone()),
        blocked_by_parent: None,
        priority,
        status: legacy.and_then(|l| l.status.clone()).unwrap_or_else(|| "pending".into()),
        summary: overview(e),
        tags: e.tags.clone(),
        path: None,
        passed_steps: 0,
        total_steps: 0,
        stopped_step: None,
        failed_check: None,
        drift: None,
        last_checked_at: legacy.and_then(|l| l.last_checked_at.clone()),
        last_checked_by: legacy.and_then(|l| l.last_checked_by.clone()),
        steps,
        personas: e.personas.clone(),
        blocked_by: Vec::new(),
        group: e.group.clone(),
        passed_checks: 0,
        total_checks: 0,
    })
}

fn v2_check_state(c: &CheckView) -> CheckState {
    match c.status {
        CheckStatus::Passed => CheckState::Passed,
        CheckStatus::Failed => CheckState::Failed,
        CheckStatus::Pending | CheckStatus::Stale => CheckState::Pending,
    }
}

/// v2: statuses derived by daihon-core from the definitions and `state/`.
fn v2_state(e: &ScenarioEntry, v: &ScenarioView) -> ScenarioState {
    let steps: Vec<ScenarioStep> = v
        .steps
        .iter()
        .map(|s| ScenarioStep {
            number: s.number as u32,
            title: s.title.clone(),
            status: s.status.to_string(),
            failed_check: s.failed_check.clone(),
            checks: s
                .checks
                .iter()
                .map(|c| CheckItem {
                    id: c.id.clone(),
                    mode: mode_of(c.mode),
                    state: v2_check_state(c),
                    description: c.text.clone(),
                    reason: c
                        .record
                        .as_ref()
                        .filter(|_| c.status == CheckStatus::Failed)
                        .and_then(|r| r.evidence.summary.clone()),
                    evidence: c.record.as_ref().map(evidence_of),
                    stale: c.status == CheckStatus::Stale,
                })
                .collect(),
        })
        .collect();
    let latest = v
        .steps
        .iter()
        .flat_map(|s| s.checks.iter())
        .filter_map(|c| c.record.as_ref())
        .filter(|r| r.at.is_some())
        .max_by(|a, b| a.at.cmp(&b.at));
    finish(ScenarioState {
        id: e.id.clone(),
        title: e.summary.clone(),
        kind: ScenarioKind::Scenario,
        parent: None,
        blocked_by_parent: v.blocked_by.first().map(|d| d.to_string()),
        priority: e.priority.map(|p| p.to_string()).unwrap_or_else(|| "P9".into()),
        status: if v.status == Status::Undetailed {
            "undetailed".into()
        } else {
            v.status.as_str().to_string()
        },
        summary: overview(e).or_else(|| (!e.summary.is_empty()).then(|| e.summary.clone())),
        tags: e.tags.clone(),
        path: None,
        passed_steps: 0,
        total_steps: 0,
        stopped_step: None,
        failed_check: None,
        drift: None,
        last_checked_at: latest.and_then(|r| r.at.clone()),
        last_checked_by: latest.map(|r| r.actor.clone().unwrap_or_else(|| r.by.to_string())),
        steps,
        personas: v.personas.clone(),
        blocked_by: v.blocked_by.iter().map(|d| d.to_string()).collect(),
        group: v.group.clone(),
        passed_checks: v.counts.passed as u32,
        total_checks: v.counts.total as u32,
    })
}

fn overview(e: &ScenarioEntry) -> Option<String> {
    e.detail
        .as_ref()
        .map(|d| d.overview.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Step counters and the stopped step / failed check from the steps.
fn finish(mut s: ScenarioState) -> ScenarioState {
    if s.total_checks == 0 {
        let checks = s.steps.iter().flat_map(|st| st.checks.iter());
        s.total_checks = checks.clone().count() as u32;
        s.passed_checks = checks.filter(|c| c.state == CheckState::Passed).count() as u32;
    }
    s.total_steps = s.steps.len() as u32;
    s.passed_steps = s.steps.iter().filter(|st| st.status == "passed").count() as u32;
    let stopped = s.steps.iter().find(|st| st.status == "failed");
    s.stopped_step = stopped.map(|st| st.number);
    s.failed_check = stopped.and_then(|st| st.failed_check.clone());
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCENARIO: &str = r#"---
id: demo
title: デモ
kind: togaki
parent: root-scenario
priority: P1
status: failed
last_checked_at: null
tags:
  - a
  - b
---

## 概要
概要の本文。

## ステップ

### Step 1: 最初
- status: passed

- [x] [auto] s1-c1: 一つ目
- [ ] [manual] s1-c2: 手動

### Step 2: 二つ目
- status: failed
- failed_check: s2-c1

- [!] [auto] s2-c1: 失敗する
  - reason: 動かなかった
- [-] [auto] s2-c2: 飛ばした
"#;

    #[test]
    fn v1_files_are_read_through_daihon_core() {
        let s = scenario_from_v1_text(SCENARIO, Some("x.md")).unwrap();
        assert_eq!(s.id, "demo");
        assert_eq!(s.title, "デモ");
        assert_eq!(s.kind, ScenarioKind::Togaki);
        assert_eq!(s.parent.as_deref(), Some("root-scenario"));
        assert_eq!(s.priority, "P1");
        assert_eq!(s.status, "failed");
        assert_eq!(s.tags, vec!["a", "b"]);
        assert_eq!(s.last_checked_at, None);
        assert_eq!(s.summary.as_deref(), Some("概要の本文。"));
        assert_eq!(s.total_steps, 2);
        assert_eq!(s.passed_steps, 1);
        assert_eq!(s.stopped_step, Some(2));
        assert_eq!(s.failed_check.as_deref(), Some("s2-c1"));
        let c = &s.steps[1].checks[0];
        assert_eq!(c.state, CheckState::Failed);
        assert_eq!(c.mode, CheckMode::Auto);
        assert_eq!(c.reason.as_deref(), Some("動かなかった"));
        assert_eq!(s.steps[1].checks[1].state, CheckState::Skipped);
        assert_eq!(s.steps[0].checks[1].mode, CheckMode::Manual);
        assert_eq!(s.path.as_deref(), Some("x.md"));
    }

    #[test]
    fn files_without_id_are_skipped() {
        assert!(scenario_from_v1_text("---\ntitle: x\n---\n", None).is_none());
        assert!(scenario_from_v1_text("no frontmatter", None).is_none());
        let fm = v1_front_matter("---\nid: a\nkantoku_plan_id: \"p-1\"\npriority: P0\n---\n").unwrap();
        assert_eq!(fm_string(&fm, "kantoku_plan_id").as_deref(), Some("p-1"));
        assert_eq!(fm_string(&fm, "missing"), None);
    }

    #[test]
    fn v2_scripts_are_derived_and_declined_scenarios_left_out() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let d = root.join("daihon");
        std::fs::create_dir_all(d.join("scenarios")).unwrap();
        std::fs::create_dir_all(d.join("personas")).unwrap();
        std::fs::write(
            d.join("spec.md"),
            "---\ndaihon: 2\nproject: demo\n---\n\n# デモ\n\n## 目的\n試す。\n",
        )
        .unwrap();
        std::fs::write(
            d.join("personas/dev.md"),
            "---\nid: dev\nname: 開発者\n---\n\n## 人物像\n一人。\n\n## 目的\n作る。\n\n## 前提知識\nCLI。\n",
        )
        .unwrap();
        std::fs::write(
            d.join("scenarios.md"),
            "# シナリオ一覧\n\n## シナリオ\n- `hello` [P0] @dev: あいさつする\n- `later` [P1] @dev: あとで\n  - after: hello\n\n## 見送り\n- `nope`: やらない\n  - reason: 要らない\n",
        )
        .unwrap();
        std::fs::write(
            d.join("scenarios/hello.md"),
            "---\nid: hello\n---\n\n## 概要\nあいさつする。\n\n## 要件\n- r1: 出る\n\n## ステップ\n\n### Step 1: 出す\n- [auto] s1-c1: `echo hi` を実行する → `hi` と出る\n  - covers: r1\n",
        )
        .unwrap();
        let all = read_scenarios(root).unwrap();
        let ids: Vec<&str> = all.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["hello", "later"]);
        assert!(is_v2(root));
        let hello = &all[0];
        assert_eq!(hello.status, "pending");
        assert_eq!(hello.title, "あいさつする");
        assert_eq!(hello.total_steps, 1);
        assert_eq!(hello.steps[0].checks[0].state, CheckState::Pending);
        assert!(hello.path.as_deref().unwrap().ends_with("daihon/scenarios/hello.md"));
        assert_eq!(all[1].status, "undetailed");
        assert_eq!(all[1].blocked_by_parent.as_deref(), Some("hello"));
    }
}

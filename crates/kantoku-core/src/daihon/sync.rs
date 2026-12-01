//! Approved plan → Daihon scenario, without the `daihon` command.
//!
//! When the user approves a Kantoku plan, [`DaihonClient::sync_approved_plan`]
//! makes sure the project has a (v1) Daihon setup and writes the plan as a
//! scenario file in Daihon's v1 storage format (rendered and checked with
//! daihon-core's scaffold and validator):
//!
//! * the first plan of a project becomes the root scenario (`P0`);
//! * later plans become togaki (`kind: togaki`, `P1`) under the top root
//!   scenario;
//! * a plan that continues / fixes an existing unpassed scenario reuses it;
//! * re-syncing the same plan returns the file already tagged with its
//!   `kantoku_plan_id` (idempotent).
//!
//! Existing files are never modified: new files are opened with
//! `create_new(true)`, and an existing `.daihon.toml` is never rewritten.
//!
//! A v2 script (`daihon/`) is never written to: its contents belong to Sakka.
//! A plan is linked to an existing v2 scenario when one matches, and is
//! otherwise left unregistered (write the scenario with `sakka`).

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use daihon_core::scaffold::{append_v1_steps, render_v1_scenario, NewV1Scenario};
use daihon_core::Mode;

use super::script::{core_err, fm_string, v1_front_matter};
use super::{configured_dirs, io_err, order_scenarios, read_scenarios, DaihonClient, DaihonError, Result, ScenarioState};
use crate::memory::Plan;
use crate::orchestrator::PlanDetails;

/// Front matter key linking a scenario file to the Kantoku plan it came from.
pub const PLAN_ID_KEY: &str = "kantoku_plan_id";
/// Tag put on every scenario Kantoku registers by itself.
pub const AUTO_TAG: &str = "kantoku-auto";

/// Scenario statuses that count as "not passed yet" for reuse decisions.
const OPEN_STATUSES: [&str; 3] = ["failed", "pending", "in_progress"];

/// Request phrases meaning "fix / continue the existing scenario".
const CONTINUE_KEYWORDS: [&str; 16] = [
    "直して",
    "修正して",
    "修正する",
    "続きを",
    "続行",
    "再開",
    "止まって",
    "停止して",
    "停止箇所",
    "停止ステップ",
    "失敗して",
    "通るように",
    "通して",
    "通らない",
    "fix the",
    "continue the",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncOutcome {
    /// A new scenario / togaki file was written.
    Created,
    /// A file with this plan's `kantoku_plan_id` already existed.
    AlreadySynced,
    /// The plan continues an existing unpassed scenario; nothing was written.
    ReusedExisting,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaihonSyncResult {
    pub scenario_id: String,
    /// Absolute path of the scenario file.
    pub scenario_path: String,
    /// Path relative to the project root (for chat / UI display).
    pub relative_path: String,
    pub is_togaki: bool,
    pub parent_id: Option<String>,
    pub priority: String,
    /// `ensure_initialized` set the project up during this sync.
    pub initialized: bool,
    pub outcome: SyncOutcome,
    /// `Some(true)` when daihon-core's format check passed on the new file,
    /// `None` when no file was written.
    pub validated: Option<bool>,
}

impl DaihonSyncResult {
    pub fn created(&self) -> bool {
        self.outcome == SyncOutcome::Created
    }
}

impl DaihonClient {
    fn config_path(&self) -> PathBuf {
        self.project_root.join(".daihon.toml")
    }

    /// Make sure the project has `.daihon.toml` and the scenarios directory.
    ///
    /// Existing configuration is never touched. Returns `Ok(true)` when
    /// something was created, `Ok(false)` when the project was already set up.
    pub fn ensure_initialized(&self) -> Result<bool> {
        self.check_root()?;
        let config = self.config_path();
        let (scenarios_dir, _) = configured_dirs(&self.project_root);
        if config.is_file() && scenarios_dir.is_dir() {
            return Ok(false);
        }
        if config.is_file() {
            // Configured but the scenarios directory is missing: create only it.
            std::fs::create_dir_all(&scenarios_dir).map_err(io_err(&scenarios_dir))?;
            return Ok(true);
        }

        // Every step is a no-op when its target already exists.
        if !config.exists() {
            write_new_file(&config, DEFAULT_CONFIG)?;
        }
        let (scenarios_dir, _) = configured_dirs(&self.project_root);
        std::fs::create_dir_all(&scenarios_dir).map_err(io_err(&scenarios_dir))?;
        ensure_gitignore_entry(&self.project_root)?;
        Ok(true)
    }

    /// Register an approved plan as a Daihon scenario (or togaki).
    pub fn sync_approved_plan(&self, plan: &Plan, details: &PlanDetails) -> Result<DaihonSyncResult> {
        if super::script::is_v2(&self.project_root) {
            return self.link_v2_scenario(plan, details);
        }
        let initialized = self.ensure_initialized()?;
        let (dir, _) = configured_dirs(&self.project_root);
        let files = scan_scenario_files(&dir)?;

        // 1. Idempotency: this plan was synced before.
        if let Some(f) = files.iter().find(|f| f.plan_id.as_deref() == Some(plan.id.as_str())) {
            return Ok(self.result_for_existing(f, initialized, SyncOutcome::AlreadySynced));
        }

        let scenarios = order_scenarios(read_scenarios(&self.project_root)?);

        // 2. The plan continues / fixes an existing scenario (Daihon is source of truth;
        //    existing scenario files with check items are NEVER overwritten).
        let capability_scenario = details
            .capabilities
            .iter()
            .find(|c| c.origin == crate::orchestrator::capabilities::CapabilityOrigin::Daihon)
            .and_then(|c| c.daihon_scenario_id.clone());
        let target = capability_scenario
            .filter(|id| scenarios.iter().any(|s| &s.id == id))
            .or_else(|| {
                details
                    .target_scenario_id
                    .clone()
                    .filter(|id| scenarios.iter().any(|s| &s.id == id))
            })
            .or_else(|| infer_target_scenario_for_plan(plan, &scenarios));
        if let Some(id) = target {
            if let Some(f) = files.iter().find(|f| f.id == id) {
                // Only if the existing scenario has ZERO check items and the user
                // approved proposed capabilities, append those approved checks without
                // modifying existing frontmatter or body.
                let existing_has_checks = scenarios
                    .iter()
                    .find(|s| s.id == id)
                    .is_some_and(|s| s.steps.iter().any(|st| !st.checks.is_empty()));
                if !existing_has_checks && !details.capabilities.is_empty() {
                    let _ = append_approved_capabilities_to_empty_scenario(&f.path, &details.capabilities);
                }
                return Ok(self.result_for_existing(f, initialized, SyncOutcome::ReusedExisting));
            }
        }

        // 3. New scenario: root when there is none yet, togaki otherwise.
        let parent = scenarios.iter().find(|s| !s.is_togaki()).map(|s| s.id.clone());
        let is_togaki = parent.is_some();
        let priority = if is_togaki { "P1" } else { "P0" };
        let existing_ids: Vec<&str> = files
            .iter()
            .map(|f| f.id.as_str())
            .chain(scenarios.iter().map(|s| s.id.as_str()))
            .collect();
        let id = unique_scenario_id(plan, &existing_ids);
        let markdown = render_scenario_markdown(plan, details, &id, parent.as_deref(), priority);

        std::fs::create_dir_all(&dir).map_err(io_err(&dir))?;
        let path = create_numbered_file(&dir, &id, &markdown)?;
        let validated = match self.validate_new_file(&path) {
            Ok(v) => v,
            Err(e) => {
                // Our own freshly written file is invalid: do not leave it behind.
                let _ = std::fs::remove_file(&path);
                return Err(e);
            }
        };
        Ok(DaihonSyncResult {
            scenario_id: id,
            relative_path: self.relative(&path),
            scenario_path: path.to_string_lossy().into_owned(),
            is_togaki,
            parent_id: parent,
            priority: priority.into(),
            initialized,
            outcome: SyncOutcome::Created,
            validated,
        })
    }

    /// A v2 script is Sakka's: link the plan to the scenario it targets when
    /// there is one, never write a file.
    fn link_v2_scenario(&self, plan: &Plan, details: &PlanDetails) -> Result<DaihonSyncResult> {
        let scenarios = order_scenarios(read_scenarios(&self.project_root)?);
        let exists = |id: &String| scenarios.iter().any(|s| &s.id == id);
        let target = details
            .capabilities
            .iter()
            .find(|c| c.origin == crate::orchestrator::capabilities::CapabilityOrigin::Daihon)
            .and_then(|c| c.daihon_scenario_id.clone())
            .filter(exists)
            .or_else(|| details.target_scenario_id.clone().filter(exists))
            .or_else(|| {
                // A scenario named in the plan, whatever its status.
                [plan.request.as_deref(), Some(plan.goal.as_str()), plan.summary.as_deref()]
                    .into_iter()
                    .flatten()
                    .find_map(|text| scenarios.iter().find(|s| text.contains(s.id.as_str())))
                    .map(|s| s.id.clone())
            })
            .or_else(|| infer_target_scenario_for_plan(plan, &scenarios));
        let Some(s) = target.and_then(|id| scenarios.iter().find(|s| s.id == id)) else {
            return Err(DaihonError::Parse(
                "v2 の台本（daihon/）には Kantoku からシナリオを足しません。sakka でシナリオを書いてください".into(),
            ));
        };
        let path = s.path.clone().unwrap_or_default();
        Ok(DaihonSyncResult {
            scenario_id: s.id.clone(),
            relative_path: self.relative(Path::new(&path)),
            scenario_path: path,
            is_togaki: false,
            parent_id: None,
            priority: s.priority.clone(),
            initialized: false,
            outcome: SyncOutcome::ReusedExisting,
            validated: None,
        })
    }

    /// daihon-core's (v1) format check of a file Kantoku just wrote.
    fn validate_new_file(&self, path: &Path) -> Result<Option<bool>> {
        match daihon_core::model::validate_file(path) {
            Ok(_) => Ok(Some(true)),
            Err(issues) => Err(DaihonError::Invalid(
                issues.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(" / "),
            )),
        }
    }

    fn relative(&self, path: &Path) -> String {
        path.strip_prefix(&self.project_root)
            .unwrap_or(path)
            .to_string_lossy()
            .into_owned()
    }

    fn result_for_existing(&self, f: &ScenarioFile, initialized: bool, outcome: SyncOutcome) -> DaihonSyncResult {
        DaihonSyncResult {
            scenario_id: f.id.clone(),
            scenario_path: f.path.to_string_lossy().into_owned(),
            relative_path: self.relative(&f.path),
            is_togaki: f.is_togaki,
            parent_id: f.parent.clone(),
            priority: f.priority.clone(),
            initialized,
            outcome,
            validated: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Target inference
// ---------------------------------------------------------------------------

/// Same as [`infer_target_scenario`], also checking whether `plan.goal` or
/// `plan.summary` explicitly names an existing unpassed scenario id (e.g.
/// when the overseer tailored the plan to pass an existing P0 scenario).
pub fn infer_target_scenario_for_plan(plan: &Plan, scenarios: &[ScenarioState]) -> Option<String> {
    let open: Vec<&ScenarioState> = scenarios
        .iter()
        .filter(|s| OPEN_STATUSES.contains(&s.status.as_str()))
        .collect();
    if open.is_empty() {
        return None;
    }
    for text in [plan.request.as_deref(), Some(plan.goal.as_str()), plan.summary.as_deref()]
        .into_iter()
        .flatten()
    {
        if let Some(s) = open.iter().find(|s| text.contains(s.id.as_str())) {
            return Some(s.id.clone());
        }
    }
    infer_target_scenario(plan.request.as_deref().unwrap_or(&plan.goal), scenarios)
}

/// The existing unpassed scenario a request is meant to fix / continue:
/// one whose id is named in the request, or — when the request says "fix /
/// continue" — the top-priority unpassed scenario.
pub fn infer_target_scenario(request: &str, scenarios: &[ScenarioState]) -> Option<String> {
    let open: Vec<&ScenarioState> = scenarios
        .iter()
        .filter(|s| OPEN_STATUSES.contains(&s.status.as_str()))
        .collect();
    if open.is_empty() {
        return None;
    }
    if let Some(s) = open.iter().find(|s| request.contains(s.id.as_str())) {
        return Some(s.id.clone());
    }
    let lower = request.to_lowercase();
    if CONTINUE_KEYWORDS.iter().any(|k| lower.contains(k)) {
        return open.first().map(|s| s.id.clone());
    }
    None
}

// ---------------------------------------------------------------------------
// Scanning / writing
// ---------------------------------------------------------------------------

struct ScenarioFile {
    path: PathBuf,
    id: String,
    is_togaki: bool,
    parent: Option<String>,
    priority: String,
    plan_id: Option<String>,
}

fn scan_scenario_files(dir: &Path) -> Result<Vec<ScenarioFile>> {
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(io_err(dir))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "md"))
        .collect();
    paths.sort();
    let mut out = Vec::new();
    for path in paths {
        let text = std::fs::read_to_string(&path).map_err(io_err(&path))?;
        let Some(fm) = v1_front_matter(&text) else { continue };
        let get = |k: &str| fm_string(&fm, k);
        let Some(id) = get("id") else { continue };
        out.push(ScenarioFile {
            is_togaki: get("kind").as_deref() == Some("togaki"),
            parent: get("parent"),
            priority: get("priority").unwrap_or_else(|| "P9".into()),
            plan_id: get(PLAN_ID_KEY),
            id,
            path,
        });
    }
    Ok(out)
}

fn write_new_file(path: &Path, content: &str) -> Result<()> {
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(io_err(path))?;
    f.write_all(content.as_bytes()).map_err(io_err(path))
}

/// Next `NN-` prefix after the highest existing one.
fn next_file_number(dir: &Path) -> Result<u32> {
    let max = std::fs::read_dir(dir)
        .map_err(io_err(dir))?
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let digits: String = name.chars().take_while(|c| c.is_ascii_digit()).collect();
            digits.parse::<u32>().ok()
        })
        .max()
        .unwrap_or(0);
    Ok(max + 1)
}

/// Write `<dir>/<NN>-<id>.md` without ever replacing an existing file.
fn create_numbered_file(dir: &Path, id: &str, content: &str) -> Result<PathBuf> {
    let mut n = next_file_number(dir)?;
    for _ in 0..100 {
        let path = dir.join(format!("{n:02}-{id}.md"));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut f) => {
                f.write_all(content.as_bytes()).map_err(io_err(&path))?;
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
            Err(e) => return Err(io_err(&path)(e)),
        }
    }
    Err(DaihonError::Parse(format!("no free scenario file name for {id} in {}", dir.display())))
}

/// Append `.daihon/` to `.gitignore` unless an equivalent entry exists.
pub fn ensure_gitignore_entry(root: &Path) -> Result<bool> {
    let path = root.join(".gitignore");
    let existing = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(io_err(&path)(e)),
    };
    if existing
        .lines()
        .map(str::trim)
        .any(|l| matches!(l, ".daihon" | ".daihon/" | "/.daihon" | "/.daihon/"))
    {
        return Ok(false);
    }
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(io_err(&path))?;
    let prefix = if existing.is_empty() || existing.ends_with('\n') { "" } else { "\n" };
    f.write_all(format!("{prefix}.daihon/\n").as_bytes()).map_err(io_err(&path))?;
    Ok(true)
}

// ---------------------------------------------------------------------------
// Rendering (Daihon v1 storage format)
// ---------------------------------------------------------------------------

/// Is `id` a valid Daihon scenario id (`^[a-z0-9]+(-[a-z0-9]+)*$`)?
pub fn is_valid_scenario_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .split('-')
            .all(|seg| !seg.is_empty() && seg.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()))
}

/// ASCII words of `text`, lowercased (non-ASCII text yields nothing).
fn ascii_words(text: &str, max_words: usize) -> Vec<String> {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_ascii_lowercase())
        .filter(|w| w.len() <= 20)
        .take(max_words)
        .collect()
}

fn short_plan_id(plan_id: &str) -> String {
    let hex: String = plan_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .take(8)
        .collect();
    if hex.is_empty() {
        "0".into()
    } else {
        hex
    }
}

/// `kantoku-<ascii slug>-<short plan id>` or `kantoku-plan-<short plan id>`,
/// made unique against `existing` with a numeric suffix.
pub fn unique_scenario_id(plan: &Plan, existing: &[&str]) -> String {
    let short = short_plan_id(&plan.id);
    let words = ascii_words(&plan.goal, 4);
    let words = if words.is_empty() {
        ascii_words(plan.request.as_deref().unwrap_or(""), 4)
    } else {
        words
    };
    let base = if words.is_empty() {
        format!("kantoku-plan-{short}")
    } else {
        format!("kantoku-{}-{}", words.join("-"), &short[..short.len().min(6)])
    };
    debug_assert!(is_valid_scenario_id(&base));
    let mut id = base.clone();
    let mut n = 2;
    while existing.contains(&id.as_str()) {
        id = format!("{base}-{n}");
        n += 1;
    }
    id
}

/// One line, control characters removed, at most `max` characters.
fn one_line(text: &str, max: usize) -> String {
    let collapsed = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>();
    if collapsed.chars().count() <= max {
        collapsed
    } else {
        let mut s: String = collapsed.chars().take(max.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

/// Free text as a markdown blockquote, so no line can be mistaken for a
/// heading, step or check item by Daihon's parser.
fn blockquote(text: &str) -> String {
    let lines: Vec<String> = text
        .trim()
        .lines()
        .map(|l| {
            let l: String = l.chars().filter(|c| *c == '\t' || !c.is_control()).collect();
            if l.trim().is_empty() {
                ">".to_string()
            } else {
                format!("> {}", l.trim_end())
            }
        })
        .collect();
    lines.join("\n")
}

fn scenario_title(plan: &Plan) -> String {
    [Some(plan.goal.as_str()), plan.summary.as_deref(), plan.request.as_deref()]
        .into_iter()
        .flatten()
        .map(|t| one_line(t, 80))
        .find(|t| !t.is_empty())
        .unwrap_or_else(|| format!("Kantoku プラン {}", short_plan_id(&plan.id)))
}

/// v1 steps for daihon-core's scaffold: (step title, (mode, check id, text)).
type V1Steps = Vec<(String, Vec<(Mode, String, String)>)>;

/// Approved capability items as one v1 step of check lines.
fn capability_steps(capabilities: &[crate::orchestrator::capabilities::CapabilityItem]) -> V1Steps {
    let mut checks = Vec::new();
    let mut next_idx = 1usize;
    for cap in capabilities {
        let cid = cap.daihon_check_id.trim();
        let cid = if cid.is_empty() {
            format!("s1-c{next_idx}")
        } else {
            cid.to_string()
        };
        let mode = if cap.mode.eq_ignore_ascii_case("manual") {
            Mode::Manual
        } else {
            Mode::Auto
        };
        let desc = one_line(&cap.title, 200);
        if !desc.is_empty() {
            checks.push((mode, cid, desc));
            next_idx += 1;
        }
    }
    vec![("できることチェックリスト".to_string(), checks)]
}

/// The scenario markdown for `plan` (v1 format, rendered by daihon-core).
pub fn render_scenario_markdown(
    plan: &Plan,
    details: &PlanDetails,
    id: &str,
    parent: Option<&str>,
    priority: &str,
) -> String {
    let mut overview = String::new();
    let request = plan.request.as_deref().unwrap_or(&plan.goal);
    overview.push_str("**ユーザーの要望**\n\n");
    overview.push_str(&blockquote(request));
    overview.push_str("\n\n");
    if let Some(approach) = plan.approach.as_deref().filter(|a| !a.trim().is_empty()) {
        overview.push_str("**実装方針**\n\n");
        overview.push_str(&blockquote(approach));
        overview.push_str("\n\n");
    }
    if let Some(d) = details.deliverable.as_deref().filter(|d| !d.trim().is_empty()) {
        overview.push_str(&format!("**成果物**: {}\n\n", one_line(d, 200)));
    }
    overview.push_str(&format!(
        "（Kantoku のプラン `{}` の承認時に自動登録されました）",
        plan.id
    ));

    // When the user reviewed & approved capability items ("できること"), write
    // ONLY those approved items as the authoritative Daihon check items so
    // Daihon TUI & watcher judge against user-observable capabilities.
    let steps = if !details.capabilities.is_empty() {
        capability_steps(&details.capabilities)
    } else {
        let mut steps: Vec<(String, String)> = plan
            .steps
            .iter()
            .map(|s| {
                let title = one_line(&s.title, 100);
                let instr = s
                    .instructions
                    .as_deref()
                    .map(|i| one_line(i, 160))
                    .filter(|i| !i.is_empty() && *i != title);
                let check = match instr {
                    Some(i) => format!("『{title}』が完了し、自動テストまたはコマンド検証で確認できる（{i}）"),
                    None => format!("『{title}』が完了し、自動テストまたはコマンド検証で確認できる"),
                };
                (title, check)
            })
            .filter(|(title, _)| !title.is_empty())
            .collect();
        if steps.is_empty() {
            let goal = one_line(&plan.goal, 120);
            steps.push((
                "プランの成果物を完成させる".into(),
                format!("「{goal}」が実装され、自動テストまたはコマンド検証で確認できる"),
            ));
        }
        let verify: Vec<String> = details
            .verification_commands
            .iter()
            .map(|c| one_line(c, 160).replace('`', "'"))
            .filter(|c| !c.is_empty())
            .collect();
        let last = steps.len();
        steps
            .into_iter()
            .enumerate()
            .map(|(i, (title, check))| {
                let n = i + 1;
                let mut checks = vec![(Mode::Auto, format!("s{n}-c1"), check)];
                if n == last {
                    for (k, cmd) in verify.iter().enumerate() {
                        checks.push((
                            Mode::Auto,
                            format!("s{n}-c{}", k + 2),
                            format!("検証コマンド `{cmd}` が exit 0 で通る"),
                        ));
                    }
                }
                (title, checks)
            })
            .collect()
    };

    render_v1_scenario(&NewV1Scenario {
        id: id.to_string(),
        title: scenario_title(plan),
        parent: parent.map(str::to_string),
        priority: priority.parse().ok(),
        extra: vec![(PLAN_ID_KEY.to_string(), plan.id.clone())],
        tags: vec![AUTO_TAG.to_string()],
        overview,
        steps,
    })
}

/// Append user-approved capability checks ONLY to an existing scenario file
/// that has zero check items (never alters existing frontmatter or body;
/// daihon-core refuses files that already have checks).
fn append_approved_capabilities_to_empty_scenario(
    path: &Path,
    capabilities: &[crate::orchestrator::capabilities::CapabilityItem],
) -> Result<()> {
    let existing = std::fs::read_to_string(path).map_err(io_err(path))?;
    let updated = append_v1_steps(&existing, &capability_steps(capabilities)).map_err(core_err)?;
    std::fs::write(path, updated).map_err(io_err(path))
}

/// `.daihon.toml` Kantoku writes for a project without a script (the v1
/// layout its scenario files use; the `[agents]` / `[watcher]` tables are only
/// read by older `daihon` versions).
const DEFAULT_CONFIG: &str = r#"# シナリオ駆動の開発ハーネス設定ファイル（Kantoku が自動作成）
scenarios_dir = "scenarios"
state_dir = ".daihon"

[agents]
# 登録・開発・見張りそれぞれに使うエージェント（agy | codex | claude）
register = "agy"
developer = "claude"
watcher = "codex"
allow_same_agent = false

[agents.extra_args]

[watcher]
timeout_secs = 300
sandbox = "workspace-write"
hook_cooldown_secs = 60

[drift]
stagnant_runs_threshold = 3
code_changes_threshold = 2

[environment]
notes = ""
hosts = []
setup_commands = []

[environment.vars]

[loop_policy]
auto_start_dev = false
max_retries = 2
developer_timeout_secs = 900

[notify]
provider = "ntfy"
ntfy_url = "https://ntfy.sh"
topic_env = "DAIHON_NTFY_TOPIC"
dry_run = false
notify_on_ready_for_manual = true
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::PlanStep;

    fn plan(id: &str, goal: &str, request: &str, steps: &[&str]) -> Plan {
        Plan {
            id: id.into(),
            project_id: "p".into(),
            session_id: None,
            goal: goal.into(),
            status: "approved".into(),
            created_at: String::new(),
            updated_at: String::new(),
            request: Some(request.into()),
            summary: None,
            approach: Some("方針\n## 見出しっぽい行\n- [ ] チェックっぽい行".into()),
            details_json: None,
            steps: steps
                .iter()
                .enumerate()
                .map(|(i, t)| PlanStep {
                    id: format!("s{i}"),
                    plan_id: id.into(),
                    position: i as i64 + 1,
                    title: (*t).into(),
                    status: "pending".into(),
                    assigned_agent: None,
                    updated_at: String::new(),
                    kind: None,
                    instructions: Some(format!("{t} を実装する")),
                    expected_paths: vec![],
                    routing_reason: None,
                    result_summary: None,
                    attempts: 0,
                })
                .collect(),
        }
    }

    #[test]
    fn ids_are_valid_ascii_kebab_case() {
        let p = plan("0a1b2c3d-4e5f", "家計簿 CLI ツールを作る", "作って", &["a"]);
        let id = unique_scenario_id(&p, &[]);
        assert_eq!(id, "kantoku-cli-0a1b2c");
        assert!(is_valid_scenario_id(&id));
        let jp = plan("ABCDEF12-9", "日本語だけのタイトル", "日本語だけの要望", &["a"]);
        let id = unique_scenario_id(&jp, &[]);
        assert_eq!(id, "kantoku-plan-abcdef12");
        assert_eq!(unique_scenario_id(&jp, &["kantoku-plan-abcdef12"]), "kantoku-plan-abcdef12-2");
        assert!(!is_valid_scenario_id("Bad_ID"));
        assert!(!is_valid_scenario_id("a--b"));
    }

    #[test]
    fn markdown_round_trips_through_daihon_core() {
        let p = plan("pid-1", "タイトル \"引用\" と \\ を含む: 例", "要望\n### Step 9: 偽", &["作る", "試す"]);
        let details = PlanDetails {
            verification_commands: vec!["cargo test".into()],
            ..Default::default()
        };
        let md = render_scenario_markdown(&p, &details, "kantoku-x", Some("root-a"), "P1");
        let s = super::super::script::scenario_from_v1_text(&md, None).unwrap();
        assert_eq!(s.id, "kantoku-x");
        assert_eq!(s.title, "タイトル \"引用\" と \\ を含む: 例");
        assert!(s.is_togaki());
        assert_eq!(s.parent.as_deref(), Some("root-a"));
        assert_eq!(s.priority, "P1");
        assert_eq!(s.steps.len(), 2, "quoted request lines are not steps");
        assert_eq!(s.steps[1].checks.len(), 2);
        assert_eq!(s.steps[1].checks[1].id, "s2-c2");
        assert!(s.tags.contains(&AUTO_TAG.to_string()));
        let fm = v1_front_matter(&md).unwrap();
        assert_eq!(fm_string(&fm, PLAN_ID_KEY).as_deref(), Some("pid-1"));
    }

    #[test]
    fn gitignore_entry_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".gitignore"), "target").unwrap();
        assert!(ensure_gitignore_entry(dir.path()).unwrap());
        assert!(!ensure_gitignore_entry(dir.path()).unwrap());
        assert_eq!(std::fs::read_to_string(dir.path().join(".gitignore")).unwrap(), "target\n.daihon/\n");
    }

    #[test]
    fn files_only_init_and_sync_without_cli() {
        let dir = tempfile::tempdir().unwrap();
        let client = DaihonClient::new(dir.path());
        assert!(client.ensure_initialized().unwrap());
        assert!(!client.ensure_initialized().unwrap());
        let config_before = std::fs::read(dir.path().join(".daihon.toml")).unwrap();

        let p1 = plan("plan-one", "Build todo app", "todo アプリを作って", &["作る"]);
        let r1 = client.sync_approved_plan(&p1, &PlanDetails::default()).unwrap();
        assert_eq!(r1.outcome, SyncOutcome::Created);
        assert_eq!(r1.validated, Some(true), "daihon-core checked the new file");
        assert!(!r1.is_togaki);
        assert!(r1.relative_path.starts_with("scenarios/01-"));
        let again = client.sync_approved_plan(&p1, &PlanDetails::default()).unwrap();
        assert_eq!(again.outcome, SyncOutcome::AlreadySynced);
        assert_eq!(again.scenario_id, r1.scenario_id);

        let p2 = plan("plan-two", "Add CSV export", "CSV 出力も追加して", &["出力"]);
        let r2 = client.sync_approved_plan(&p2, &PlanDetails::default()).unwrap();
        assert!(r2.is_togaki);
        assert_eq!(r2.parent_id.as_deref(), Some(r1.scenario_id.as_str()));
        assert!(r2.relative_path.starts_with("scenarios/02-"));

        // A "fix it" request reuses the unpassed scenario instead of adding one.
        let p3 = plan("plan-three", "fix", "止まっているところを直して", &["直す"]);
        let r3 = client.sync_approved_plan(&p3, &PlanDetails::default()).unwrap();
        assert_eq!(r3.outcome, SyncOutcome::ReusedExisting);
        assert_eq!(r3.scenario_id, r1.scenario_id);

        // Explicit target wins.
        let p4 = plan("plan-four", "more", "追加の改善", &["x"]);
        let d4 = PlanDetails {
            target_scenario_id: Some(r2.scenario_id.clone()),
            ..Default::default()
        };
        let r4 = client.sync_approved_plan(&p4, &d4).unwrap();
        assert_eq!(r4.outcome, SyncOutcome::ReusedExisting);
        assert_eq!(r4.scenario_id, r2.scenario_id);

        assert_eq!(std::fs::read_dir(dir.path().join("scenarios")).unwrap().count(), 2);
        assert_eq!(std::fs::read(dir.path().join(".daihon.toml")).unwrap(), config_before);

        // When the overseer explicitly names an existing unpassed scenario in
        // `plan.goal` or `plan.summary` (even if `plan.request` was plain prose),
        // reuse that scenario rather than creating a duplicate file.
        let p5 = plan(
            "plan-five",
            &format!("最初の版を作り、Daihon の `{}` を通す", r1.scenario_id),
            "動画や配信で使えるアプリを作りたいです",
            &["作る"],
        );
        let r5 = client.sync_approved_plan(&p5, &PlanDetails::default()).unwrap();
        assert_eq!(r5.outcome, SyncOutcome::ReusedExisting);
        assert_eq!(r5.scenario_id, r1.scenario_id);
        assert_eq!(std::fs::read_dir(dir.path().join("scenarios")).unwrap().count(), 2);
    }

    #[test]
    fn normalize_dir_path_recovers_missing_leading_slash() {
        let dir = tempfile::tempdir().unwrap();
        let abs = dir.path().to_string_lossy().into_owned();
        assert_eq!(crate::normalize_dir_path(&abs), Some(dir.path().to_path_buf()));
        if let Some(without_slash) = abs.strip_prefix('/') {
            let recovered = crate::normalize_dir_path(without_slash).expect("recovers missing leading slash");
            assert!(recovered.is_absolute(), "{recovered:?}");
            assert!(recovered.is_dir(), "{recovered:?}");
            let client = DaihonClient::new(without_slash);
            assert!(client.project_root().is_absolute());
        }
    }

    #[test]
    fn a_v2_script_is_linked_but_never_written() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().join("daihon");
        std::fs::create_dir_all(d.join("personas")).unwrap();
        std::fs::write(d.join("spec.md"), "---\ndaihon: 2\nproject: demo\n---\n\n# デモ\n\n## 目的\n試す。\n").unwrap();
        std::fs::write(
            d.join("personas/dev.md"),
            "---\nid: dev\nname: 開発者\n---\n\n## 人物像\n一人。\n\n## 目的\n作る。\n\n## 前提知識\nCLI。\n",
        )
        .unwrap();
        std::fs::write(d.join("scenarios.md"), "# シナリオ一覧\n\n## シナリオ\n- `hello` [P0] @dev: あいさつする\n").unwrap();
        let before = std::fs::read_dir(dir.path()).unwrap().count();
        let client = DaihonClient::new(dir.path());

        let named = plan("p-1", "`hello` を通す", "hello を直して", &["直す"]);
        let r = client.sync_approved_plan(&named, &PlanDetails::default()).unwrap();
        assert_eq!(r.outcome, SyncOutcome::ReusedExisting);
        assert_eq!(r.scenario_id, "hello");

        let fresh = plan("p-2", "別の機能", "新しい機能が欲しい", &["作る"]);
        let err = client.sync_approved_plan(&fresh, &PlanDetails::default()).unwrap_err();
        assert!(err.to_string().contains("sakka"), "{err}");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), before, "nothing was created");
        assert!(!dir.path().join(".daihon.toml").exists());
        assert!(!dir.path().join("scenarios").exists());
    }

    #[test]
    fn existing_config_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".daihon.toml"), "scenarios_dir = \"specs\"\n").unwrap();
        let client = DaihonClient::new(dir.path());
        assert!(client.ensure_initialized().unwrap(), "creates the missing scenarios dir");
        assert!(dir.path().join("specs").is_dir());
        assert_eq!(
            std::fs::read_to_string(dir.path().join(".daihon.toml")).unwrap(),
            "scenarios_dir = \"specs\"\n"
        );
        assert!(!dir.path().join(".gitignore").exists());
        assert!(!client.ensure_initialized().unwrap());
    }
}

//! 修正ループの最後の、台本全体の見張り直しと merge の判定（Gekidan の
//! `recheck-before-merge`）。
//!
//! 1. 修正ループを始める前に、落ちているチェック（auto も manual も）と理由を
//!    控える（[`Baseline::capture`]）。
//! 2. 担当のシナリオが通ったら、台本全体をモデルなしで見張り直し、見張り役の
//!    記録として残す（依存が満たされていないシナリオも確かめる）。
//! 3. 落ちたチェックを「修正ループのあいだに落ちるようになったもの」と「前から
//!    落ちていたもの」に分ける。前者が 1 つでもあれば「merge しない」。モデルが
//!    要るチェック（再実行用スクリプトがない・古い）は落ちたに数えず、別に出す。
//!    修正ループのあいだに人が付けた記録（`by: human`）で落ちたチェックは、判定のときの
//!    記録を読み直して「修正ループのあいだに人が記録したもの」として別に出し、merge を止めない。
//! 4. 担当のシナリオが通らずに終わったときは、見張り直さずに「merge しない」。
//! 5. 前から落ちていた自動のチェックは、merge してよいかに関わらず、そのシナリオを
//!    修正ループの順番待ち（daihon-core の `state/fix-queue.json`）に入れる。順番待ちは
//!    `kantoku fix --queue` で見られ、シナリオを指定しない修正ループが一番古いものから選ぶ。
//!    落ちていたチェックがどれも落ちていなくなると、見張りが順番待ちから外す。
//!
//! merge そのものはしない（人かとりまとめ役が差分を読んでから行う）。

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

pub use daihon_core::{QueuedCheck, QueuedScenario};
use daihon_core::{status_report, CheckStatus, Enqueued, FixReason, Mode, Project, Status};
use serde::Serialize;

use super::fix::{FixOutcome, FAILED_REASON_MAX};
use super::one_line;
use crate::watch::{CheckOutcome, CheckResult, TickOutcome, WatchRunner, WatchTarget, Watcher};

/// 修正ループの中の見張りで確かめられずに終わったチェック 1 つ（締めの「確かめられなかったチェック」の一覧）。
/// `kantoku fix --json` の `unverified` に並ぶ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UnverifiedCheck {
    /// `<シナリオ>/<チェック>`。
    pub check: String,
    /// 確かめられなかった理由（分からなければ `None`）。
    pub reason: Option<String>,
    /// 見張りが確かめようとして誤りで終わったか（対象のシナリオの外のものは、これだけを一覧に出す。
    /// モデル待ち・スクリプトが古いだけのものは件数の 1 行と `needs_model` に任せる）。
    #[serde(skip)]
    pub errored: bool,
    /// 強いモデルが書いた再実行用スクリプトが、置く前の検査（絶対パス・書き直しの上限）に当たって
    /// 置かれなかったので確かめられなかったか（落ちたのでも、検証待ちのまま強いモデルを使わなかったのでもない）。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unplaced: bool,
    /// 置かれなかった下書きを残した場所（リポジトリのルートからの相対パス。`.kantoku/verify/…`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft: Option<String>,
    /// 絶対パスで置かれなかったときの、当たった行（伏せ字。`<n> 行目: <行>`）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hit_lines: Vec<String>,
}

impl UnverifiedCheck {
    /// 確かめられなかった理由だけのもの（置かれなかったのではない）。
    pub fn new(check: impl Into<String>, reason: Option<String>, errored: bool) -> Self {
        Self { check: check.into(), reason, errored, unplaced: false, draft: None, hit_lines: Vec::new() }
    }
}

/// 見張りの結果 1 つが、再実行用スクリプトが置かれなかったので確かめられなかったものか。
fn is_unplaced(c: &CheckOutcome) -> bool {
    is_unverified_result(c.result) && (c.kept_draft.is_some() || c.rewrites_exhausted.is_some())
}

/// 確かめられずに終わった見張りの結果か（モデルが要る・スクリプトが古い・この環境で実行できない・誤り）。
fn is_unverified_result(r: CheckResult) -> bool {
    matches!(r, CheckResult::NeedsModel | CheckResult::StaleScript | CheckResult::Skipped | CheckResult::Error)
}

/// 置かれなかったので確かめられなかったチェックに添える言葉。
pub const UNVERIFIED_JA: &str = "確かめられなかった";
/// 再実行用スクリプトが置かれなかったことを言う言葉。
pub const UNPLACED_JA: &str = "再実行用スクリプトが置かれなかった";

/// 見張りの結果 1 つの、確かめられなかった理由（1 行）。
fn unverified_reason(c: &CheckOutcome) -> String {
    let fallback = match c.result {
        CheckResult::NeedsModel => "再実行用スクリプトが無く、強いモデルを使わなかった",
        CheckResult::StaleScript => "再実行用スクリプトが今の定義より古く、作り直す強いモデルを使わなかった",
        CheckResult::Skipped => "この環境では実行できない",
        _ => "見張りで誤りが出た",
    };
    if is_unplaced(c) {
        // 「落ちた」とも「検証待ち」とも言わない。下書きの場所は切り詰めで消えないよう前に置く。
        let kept = c.kept_draft.as_deref().map(|p| format!("。残した下書き: {p} ")).unwrap_or_default();
        let head = format!("{UNVERIFIED_JA}（{UNPLACED_JA}{kept}）");
        return match c.summary.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(s) => one_line(&format!("{head}: {s}"), FAILED_REASON_MAX),
            None => head,
        };
    }
    match c.summary.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => one_line(&format!("{}: {s}", c.result.label_ja()), FAILED_REASON_MAX),
        None => fallback.to_string(),
    }
}

/// 見張りの結果から、確かめられずに終わったチェック（モデルが要る・スクリプトが古い・この環境で
/// 実行できない・誤り）を拾う。自動のチェックかどうかは締めで台本と突き合わせて絞る。
pub fn unverified_of(checks: &[CheckOutcome]) -> Vec<UnverifiedCheck> {
    checks
        .iter()
        .filter(|c| is_unverified_result(c.result))
        .map(|c| UnverifiedCheck {
            check: format!("{}/{}", c.scenario, c.check),
            reason: Some(unverified_reason(c)),
            errored: c.result == CheckResult::Error,
            unplaced: is_unplaced(c),
            draft: if is_unplaced(c) { c.kept_draft.clone() } else { None },
            hit_lines: if is_unplaced(c) { c.hit_lines.clone() } else { Vec::new() },
        })
        .collect()
}

/// 修正ループの中の見張りで確かめられなかったチェックを、出た順に 1 つにまとめる（同じチェックは
/// 先に出た理由を残し、理由が無ければあとの理由で埋める）。そのあと、いまの台本の状態と突き合わせ、
/// 自動のチェックで、いまも通ったとも落ちたとも記録されていない（検証待ち）か、最後の見張り直しで
/// 誤りになったものだけを残す（見送りのシナリオは除く）。対象のシナリオ（`target`）の外のものは、
/// 見張りが確かめようとして誤りで終わったものだけを残す（モデル待ち・スクリプトが古いだけのものは
/// 今までどおり件数の 1 行と `needs_model` に任せる）。
fn finalize_unverified(
    project: &Project,
    target: &str,
    items: Vec<UnverifiedCheck>,
    errored_last: &[String],
) -> Vec<UnverifiedCheck> {
    let mut merged: Vec<UnverifiedCheck> = Vec::new();
    for it in items {
        match merged.iter_mut().find(|m| m.check == it.check) {
            Some(m) => {
                m.errored |= it.errored;
                if it.unplaced && !m.unplaced {
                    // 置かれなかったと分かった理由のほうを残す（「落ちた」「検証待ち」と言わないため）。
                    m.unplaced = true;
                    m.reason = it.reason;
                } else if m.reason.is_none() {
                    m.reason = it.reason;
                }
                if m.unplaced && m.draft.is_none() {
                    m.draft = it.draft;
                }
                if m.unplaced && m.hit_lines.is_empty() {
                    m.hit_lines = it.hit_lines;
                }
            }
            None => merged.push(it),
        }
    }
    let report = status_report(&project.script);
    merged
        .into_iter()
        .filter(|u| {
            let Some((sid, cid)) = u.check.split_once('/') else { return false };
            if sid != target && !(u.errored || errored_last.contains(&u.check)) {
                return false;
            }
            let Some(v) = report.scenario(sid).filter(|v| v.status != Status::Declined) else { return false };
            let Some(c) = v.steps.iter().flat_map(|s| &s.checks).find(|c| c.id == cid) else { return false };
            c.mode == Mode::Auto
                && (matches!(c.status, CheckStatus::Pending | CheckStatus::Stale) || errored_last.contains(&u.check))
        })
        .collect()
}

/// 修正ループの対象のシナリオ（決まっていなければ空）。
fn outcome_scenario(outcome: &FixOutcome) -> String {
    match outcome {
        FixOutcome::NothingFailing { scenario, .. } => scenario.clone().unwrap_or_default(),
        FixOutcome::PendingLeft { scenario, .. }
        | FixOutcome::Resolved { scenario, .. }
        | FixOutcome::ScriptTouched { scenario, .. }
        | FixOutcome::ScriptReported { scenario, .. }
        | FixOutcome::GaveUp { scenario, .. } => scenario.clone(),
        FixOutcome::Planned { .. } | FixOutcome::Declined { .. } => String::new(),
    }
}

/// 修正ループの結果の試行の見張りで確かめられなかったチェック（試行の順）。
fn attempts_unverified(outcome: &FixOutcome) -> Vec<UnverifiedCheck> {
    let attempts: &[super::fix::FixAttempt] = match outcome {
        FixOutcome::Resolved { attempts, .. }
        | FixOutcome::GaveUp { attempts, .. }
        | FixOutcome::ScriptTouched { attempts, .. }
        | FixOutcome::ScriptReported { attempts, .. } => attempts,
        _ => &[],
    };
    attempts.iter().flat_map(|a| a.unverified.iter().cloned()).collect()
}

/// 対象のシナリオの自動のチェックのうち、通っていないもの（`<シナリオ>/<チェック>` と、
/// `落ちている`・`検証待ち`・`確かめられなかった` のどれか）。見張り直しで誤りになったものは
/// 記録によらず `確かめられなかった` に数える。人の確認（manual）は数えない。
fn target_not_passed(project: &Project, scenario: &str, errored: &[String]) -> Vec<(String, &'static str)> {
    let report = status_report(&project.script);
    let Some(v) = report.scenario(scenario) else { return Vec::new() };
    v.steps
        .iter()
        .flat_map(|s| &s.checks)
        .filter(|c| c.mode == Mode::Auto)
        .filter_map(|c| {
            let id = format!("{scenario}/{}", c.id);
            if errored.contains(&id) {
                return Some((id, "確かめられなかった"));
            }
            match c.status {
                CheckStatus::Passed => None,
                CheckStatus::Failed => Some((id, "落ちている")),
                CheckStatus::Pending | CheckStatus::Stale => Some((id, "検証待ち")),
            }
        })
        .collect()
}

/// 修正ループを始める前に落ちていたチェック（`<シナリオ>/<チェック>` → 理由の 1 行）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Baseline {
    pub failed: BTreeMap<String, String>,
    /// 落ちていたチェックの記録の日時（`<シナリオ>/<チェック>` → `at`）。修正ループのあいだに
    /// 付け直された記録を見分けるのに使う。
    pub recorded_at: BTreeMap<String, Option<String>>,
    /// merge していない変更が残っているときの、最後に merge した時点（merge していない変更が
    /// 無かった最後の修正ループを始めた時点）の控え。あれば、この時点でも落ちていたチェックだけを
    /// 「前から落ちていた」に数える。
    pub merged: Option<MergedBaseline>,
}

/// 最後に merge した時点（merge していない変更が無かった最後の修正ループを始めた時点）に
/// 落ちていたチェック。`.kantoku/merged-baseline.json` に置く。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct MergedBaseline {
    /// 控えた日時（RFC 3339）。
    pub at: String,
    /// 落ちていたチェック（`<シナリオ>/<チェック>` → 理由の 1 行）。
    pub failed: BTreeMap<String, String>,
}

/// 最後に merge した時点の控えの場所（リポジトリのルートからの相対パス）。
pub const MERGED_BASELINE_FILE: &str = ".kantoku/merged-baseline.json";

impl Baseline {
    /// いまの状態から、落ちているチェック（見送りのシナリオは除く）を控える。
    pub fn capture(project: &Project) -> Self {
        let now = failing_now(project);
        Self {
            recorded_at: now.iter().map(|(id, f)| (id.clone(), f.at.clone())).collect(),
            failed: now.into_iter().map(|(id, f)| (id, f.reason)).collect(),
            merged: None,
        }
    }

    /// 修正ループを始めるときの控え。merge していない変更（[`unmerged_changes`]）が無ければ、
    /// いまの控えを「最後に merge した時点」として残す。残っていれば、残してある最後に merge した
    /// 時点の控えも基準に使う（前の回が壊したものを「前から落ちていた」に数えない）。
    pub fn capture_for_fix(root: &Path, project: &Project) -> Self {
        let mut b = Self::capture(project);
        let path = root.join(MERGED_BASELINE_FILE);
        match unmerged_changes(root) {
            // git の管理下にない: 何が merge 済みか分からないので、今までどおり。
            None => {}
            Some(changes) if changes.is_empty() => {
                let _ = write_merged_baseline_file(root, &b.failed);
            }
            Some(_) => {
                b.merged = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str::<MergedBaseline>(&t).ok());
            }
        }
        b
    }

    /// `id` を「前から落ちていた」に数えるか（この修正ループを始めた時点で落ちていて、
    /// 最後に merge した時点の控えを使うときは、そのときも落ちていた）。
    fn failed_before(&self, id: &str) -> bool {
        self.failed.contains_key(id) && self.merged.as_ref().is_none_or(|m| m.failed.contains_key(id))
    }

    /// `id` の落ちた記録が、修正ループの前に控えたものと同じか（前から落ちていて、付け直されていない）。
    fn same_record(&self, id: &str, at: &Option<String>) -> bool {
        self.failed.contains_key(id) && self.recorded_at.get(id).is_none_or(|a| a == at)
    }
}

/// 最後に merge した時点の控え（[`MERGED_BASELINE_FILE`]）を、いまの日時と `failed` で書く。
fn write_merged_baseline_file(root: &Path, failed: &BTreeMap<String, String>) -> Result<(), String> {
    let path = root.join(MERGED_BASELINE_FILE);
    let m = MergedBaseline { at: chrono::Local::now().to_rfc3339(), failed: failed.clone() };
    let text = serde_json::to_string_pretty(&m).map_err(|e| e.to_string())?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(&path, text + "\n").map_err(|e| e.to_string())
}

/// 修正ループの直しのブランチを dev に入れたあとに呼び、最後に merge した時点の控えを、
/// 入れた時点（いまの日時と、いま落ちているチェック）に新しくする。次の修正ループの締めの一覧が、
/// 入れた時点までに通ったチェックを「今回足した・変えたもの」に数えないようにする。
pub fn refresh_merged_baseline(root: &Path) -> Result<(), String> {
    let project = Project::open(root).map_err(|e| format!("台本を開けません: {e}"))?;
    write_merged_baseline_file(root, &Baseline::capture(&project).failed)
}

/// merge していない変更（git の作業中のフォルダの、commit していない変更と追跡していない
/// ファイル。ルートからの相対パス）。台本の状態（`state/`）と、Kantoku・Daihon の実行時
/// ディレクトリ（`.kantoku/`・`.daihon/` など。[`crate::watch::fingerprint::is_ignored`]）は数えない。
/// git の管理下になければ `None`。
pub fn unmerged_changes(root: &Path) -> Option<Vec<String>> {
    use crate::watch::fingerprint;
    let git = |args: &[&str]| -> Option<String> {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).to_string())
    };
    let prefix = git(&["rev-parse", "--show-prefix"])?.trim().to_string();
    let porcelain = git(&["status", "--porcelain", "-z", "--untracked-files=all", "--", "."])?;
    let ignored = fingerprint::script_ignored_dirs(root);
    let mut out = Vec::new();
    let mut entries = porcelain.split('\0').filter(|s| !s.is_empty());
    while let Some(e) = entries.next() {
        if e.len() < 4 {
            continue;
        }
        let (xy, p) = e.split_at(3);
        // 名前を変えたもの・写したものは、元の名前が次に続く。
        if xy.starts_with('R') || xy.starts_with('C') {
            entries.next();
        }
        let top_rel = Path::new(p);
        let rel = top_rel.strip_prefix(&prefix).unwrap_or(top_rel);
        if fingerprint::is_ignored(rel, None) || ignored.iter().any(|d| rel.starts_with(d)) {
            continue;
        }
        out.push(rel.to_string_lossy().into_owned());
    }
    Some(out)
}

/// いま落ちているチェック 1 つの記録。
#[derive(Debug, Clone)]
struct Failing {
    reason: String,
    /// 人の記録（`by: human`）で落ちているか。
    by_human: bool,
    at: Option<String>,
}

/// いま落ちているチェック（auto も manual も。見送りのシナリオは除く）。
fn failing_now(project: &Project) -> BTreeMap<String, Failing> {
    let report = status_report(&project.script);
    let mut out = BTreeMap::new();
    for v in report.scenarios.iter().filter(|v| v.status != Status::Declined) {
        for c in v.steps.iter().flat_map(|s| &s.checks) {
            if c.status == CheckStatus::Failed {
                out.insert(
                    format!("{}/{}", v.id, c.id),
                    Failing {
                        reason: one_line(&super::fix::record_reason(c.record.as_ref()), FAILED_REASON_MAX),
                        by_human: c.record.as_ref().is_some_and(|r| r.by == daihon_core::By::Human),
                        at: c.record.as_ref().and_then(|r| r.at.clone()),
                    },
                );
            }
        }
    }
    out
}

/// 修正ループの順番待ちの 1 件（daihon-core の順番待ちと、Sakka の仕分けで戻ったもの）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct QueueItem {
    pub scenario: String,
    /// シナリオの 1 行の説明。
    pub summary: String,
    /// 入った日時（RFC 3339）。Sakka の仕分けで戻ったものは、開発役の報告で止めた日時。
    pub at: String,
    /// 入った理由（`build`: 作る、`failing`: 前から落ちていた）。Sakka の仕分けで戻ったものは `failing`。
    pub reason: FixReason,
    /// まだ落ちているチェック（「作る」の項目では空のこともある）。
    pub checks: Vec<QueuedCheck>,
    /// Sakka の仕分けで戻った理由（開発役が「台本」と報告して止まったものを、Sakka が仕分けた）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub returned: Option<super::script_stop::Returned>,
}

/// いま有効な修正ループの順番待ち（入った順）。
///
/// * daihon-core の順番待ち（`state/fix-queue.json`）から、Sakka の仕分け待ち・オーナーの判断待ちのシナリオを除く。
/// * 開発役が「台本」と報告して止まり、Sakka が `[declined]` か `[applied]` と仕分けたシナリオ（まだ落ちているもの）を足す。
pub fn fix_queue(project: &Project) -> Vec<QueueItem> {
    use super::script_stop;
    let mut items: Vec<QueueItem> = daihon_core::fix_queue(&project.script)
        .into_iter()
        .filter(|q| script_stop::hold(project, &q.scenario).is_none())
        .map(|q| QueueItem {
            returned: script_stop::returned(project, &q.scenario),
            scenario: q.scenario,
            summary: q.summary,
            at: q.at,
            reason: q.reason,
            checks: q.checks,
        })
        .collect();
    let report = status_report(&project.script);
    for v in report.scenarios.iter().filter(|v| v.status != Status::Declined) {
        if items.iter().any(|q| q.scenario == v.id) {
            continue;
        }
        let Some(r) = script_stop::returned(project, &v.id) else { continue };
        let checks: Vec<QueuedCheck> = daihon_core::fix_queue::failing_auto_checks(&project.script, &v.id)
            .into_iter()
            .map(|(id, reason)| QueuedCheck { id, reason })
            .collect();
        if checks.is_empty() {
            continue;
        }
        items.push(QueueItem {
            scenario: v.id.clone(),
            summary: v.summary.clone(),
            at: r.at.clone(),
            reason: FixReason::Failing,
            checks,
            returned: Some(r),
        });
    }
    let key = |at: &str| chrono::DateTime::parse_from_rfc3339(at).ok();
    items.sort_by_key(|q| key(&q.at));
    items
}

/// 日時（RFC 3339）を `YYYY-MM-DD HH:MM` にする（読めなければそのまま）。
pub fn short_at(at: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(at).map(|t| t.format("%Y-%m-%d %H:%M").to_string()).unwrap_or_else(|_| at.to_string())
}

/// `kantoku fix --queue` の文。
pub fn render_queue(queue: &[QueueItem]) -> String {
    if queue.is_empty() {
        return "修正ループの順番待ちは空です。\n".into();
    }
    let mut o = format!("修正ループの順番待ち（{} 件。入った順。シナリオを指定しない kantoku fix が上から選ぶ）:\n", queue.len());
    for (i, q) in queue.iter().enumerate() {
        o.push_str(&format!("  {}. {} — {}（入った理由: {}）\n", i + 1, q.scenario, q.summary, q.reason.label()));
        o.push_str(&format!("     入った日時: {}\n", short_at(&q.at)));
        if let Some(r) = &q.returned {
            o.push_str(&format!("     戻った理由: {}\n", r.reason_ja()));
        }
        for c in &q.checks {
            o.push_str(&format!("     - {}: {}\n", c.id, c.reason));
        }
    }
    o
}

/// 順番待ちに入れた（入っていた）シナリオ 1 つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct QueuedNote {
    pub scenario: String,
    pub checks: Vec<String>,
    /// 入った日時（RFC 3339）。
    pub at: String,
    /// この修正ループで新しく入れたか（もう入っていたなら false）。
    pub added: bool,
}

/// 前から落ちていたチェックのうち、いま落ちている自動のものを、シナリオごとに順番待ちに入れる。
fn enqueue_already(project: &mut Project, already: &[String], errors: &mut Vec<String>) -> Vec<QueuedNote> {
    let mut by_scenario: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for id in already {
        if let Some((sid, cid)) = id.split_once('/') {
            by_scenario.entry(sid.to_string()).or_default().push(cid.to_string());
        }
    }
    let mut notes = Vec::new();
    for (sid, checks) in by_scenario {
        let auto: Vec<String> = daihon_core::fix_queue::failing_auto_checks(&project.script, &sid)
            .into_iter()
            .map(|(id, _)| id)
            .filter(|id| checks.contains(id))
            .collect();
        if auto.is_empty() {
            continue;
        }
        match project.enqueue_fix(&sid, &auto, None) {
            Ok(Enqueued::Added { scenario, checks, at }) => notes.push(QueuedNote { scenario, checks, at, added: true }),
            Ok(Enqueued::Already { scenario, checks, at, .. }) => notes.push(QueuedNote { scenario, checks, at, added: false }),
            Err(e) => errors.push(format!("{sid} を修正ループの順番待ちに入れられませんでした: {e}")),
        }
    }
    notes
}

/// 「merge してよい」で commit していない変更があるときに、判定の直前に出す 1 行。
pub const UNCOMMITTED_NOTE: &str = "変更はまだ commit されていません（修正ループは commit も push もしない）。次の一手: git status で変わったものを見て commit する。作業ブランチで回したなら、そのあと merge する";

/// `root` の作業中のフォルダに commit していない変更（追跡していないファイルを含む）があるか。
/// git のリポジトリでない・git が無いときは `false`。
pub fn has_uncommitted_changes(root: &Path) -> bool {
    std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["status", "--porcelain"])
        .output()
        .map(|o| o.status.success() && !o.stdout.iter().all(|b| b.is_ascii_whitespace()))
        .unwrap_or(false)
}

/// merge してよいか。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Merge {
    /// merge してよい。
    Ok,
    /// merge しない。
    Blocked,
}

/// 落ちたチェック 1 つ（`<シナリオ>/<チェック>` と理由の 1 行）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecheckFailure {
    pub check: String,
    pub reason: String,
}

/// 判定の前に、道具（kantoku・daihon・sakka・gekidan）の実行ファイルをいまのソースと比べた結果 1 つ。
/// `kantoku fix --json` の `tools` に並ぶ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ToolCheck {
    /// 道具の名前（`kantoku`・`daihon`・`sakka`・`gekidan`）。
    pub name: String,
    /// 実行ファイルを作ったときの commit（分からない・答えないときは `None`）。
    pub commit: Option<String>,
    /// 道具のソースの場所（答えないときは `None`）。
    pub source: Option<String>,
    /// `same`・`different`・`unknown`。
    pub source_check: String,
}

impl ToolCheck {
    pub fn is_different(&self) -> bool {
        self.source_check == "different"
    }

    fn label(&self) -> String {
        match self.commit.as_deref() {
            Some(c) => format!("{}（{}）", self.name, c.chars().take(7).collect::<String>()),
            None => format!("{}（commit 不明）", self.name),
        }
    }
}

/// 道具を比べた結果の行（違う・同じ・比べられないの順に、それぞれ 1 行）。
pub fn render_tool_lines(tools: &[ToolCheck]) -> String {
    let mut o = String::new();
    let different: Vec<String> = tools.iter().filter(|t| t.is_different()).map(|t| t.label()).collect();
    let same: Vec<String> = tools.iter().filter(|t| t.source_check == "same").map(|t| t.label()).collect();
    let unknown: Vec<String> = tools
        .iter()
        .filter(|t| t.source_check != "same" && !t.is_different())
        .map(|t| {
            if t.source.is_none() {
                format!("{}（build-info --json に答えない）", t.name)
            } else {
                format!("{}（いまのソースを読めない）", t.name)
            }
        })
        .collect();
    if !different.is_empty() {
        o.push_str(&format!(
            "道具の実行ファイルがいまのソースと違う: {}（作り直してから出し直す）\n",
            different.join("、")
        ));
    }
    if !same.is_empty() {
        o.push_str(&format!("道具の実行ファイルはいまのソースと同じ: {}\n", same.join("、")));
    }
    if !unknown.is_empty() {
        o.push_str(&format!("道具の実行ファイルをいまのソースと比べられない: {}\n", unknown.join("、")));
    }
    o
}

/// 台本全体の見張り直しの結果と merge の判定。`kantoku fix --json` の出力の上の段に並ぶ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MergeReport {
    pub merge: Merge,
    /// 判定の理由（1 行）。
    pub merge_reason: String,
    /// 台本全体を見張り直したか（担当のシナリオが通らなかったときは見張り直さない）。
    pub rechecked: bool,
    /// 見張り直しの要約（1 行）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recheck_summary: Option<String>,
    /// 修正ループのあいだに落ちるようになったチェック（`<シナリオ>/<チェック>`）。
    pub newly_failed: Vec<String>,
    /// 修正ループの前から落ちていたチェック（`<シナリオ>/<チェック>`）。
    pub already_failed: Vec<String>,
    /// モデルが要るチェック（再実行用スクリプトがない・古い。落ちたに数えない）。
    pub needs_model: Vec<String>,
    /// 修正ループのあいだに人が付けた記録（`by: human`）で落ちたチェック（`<シナリオ>/<チェック>`）。
    /// 人の確認なので merge を止めない。
    pub human_recorded: Vec<String>,
    /// 落ちたチェックの理由（`newly_failed`・`already_failed`・`human_recorded` の順）。
    pub failures: Vec<RecheckFailure>,
    /// 前から落ちていた自動のチェックで、修正ループの順番待ちに入れた（入っていた）シナリオ。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queued: Vec<QueuedNote>,
    /// 順番待ちに入れられなかったときの誤り。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queue_errors: Vec<String>,
    /// merge していない変更が残っていたので基準にも使った、最後に merge した時点（RFC 3339）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_base_at: Option<String>,
    /// 判定が「merge してよい」のとき、作業中のフォルダに commit していない変更が残っていたか
    /// （修正ループは commit も push もしないので、次の一手を判定の直前に 1 行で知らせる）。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub uncommitted_changes: bool,
    /// 読む人への手がかり（着手前から通っていたチェック・初めて通ったチェック・変えた既存の
    /// 文書とテスト）。判定には使わない。`--json` では `passed_before`・`unchecked_before`・
    /// `changed_existing` として上の段に並ぶ。
    #[serde(flatten)]
    pub review: Option<super::review_hints::ReviewHints>,
    /// 足しただけでテストを弱められる直しの見張り（足した行の印と、前からあるテストの関数の中に
    /// 足した行）。判定には使わない。`--json` では `skip_marks_added`・`lines_added_in_tests` として
    /// 上の段に並ぶ。
    #[serde(flatten)]
    pub test_guard: Option<super::review_hints::TestGuard>,
    /// 判定の前に、道具の実行ファイルをいまのソースと比べた結果（ソースが修正ループのリポジトリの
    /// ルートの中にある道具と、`build-info --json` に答えない道具だけ。当たる道具が無ければ空）。
    pub tools: Vec<ToolCheck>,
    /// 判定の直前に出す次の一手（道具がいまのソースと違って止めたときなど）。
    #[serde(skip)]
    pub next_step: Option<String>,
    /// 修正ループの中の見張り（開発役の前とあとの確かめ、台本全体の見張り直し）で確かめられずに
    /// 終わった自動のチェック（対象のシナリオの外のものも含む。無ければ空の配列）。
    pub unverified: Vec<UnverifiedCheck>,
    /// 台本全体の見張り直しで誤りになったチェック（`<シナリオ>/<チェック>`。締めの一覧を絞り直すのに使う）。
    #[serde(skip)]
    pub errored: Vec<String>,
    /// 修正ループの対象のシナリオ（締めの一覧を絞り直すのに使う。決まっていなければ空）。
    #[serde(skip)]
    pub target: String,
    /// 台本全体の見張り直しで、仕分けていない見張りの「止まっている」の発見があるので
    /// 詰まりの知らせを抑えたシナリオと、その発見（`kantoku watch` の `stuck_held` と同じ形）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stuck_held: Vec<crate::watch::StuckHeld>,
}

impl MergeReport {
    /// 担当のシナリオが通らずに終わった（見張り直さない）。
    pub fn not_resolved(reason: String) -> Self {
        Self {
            merge: Merge::Blocked,
            merge_reason: reason,
            rechecked: false,
            recheck_summary: None,
            newly_failed: Vec::new(),
            already_failed: Vec::new(),
            needs_model: Vec::new(),
            human_recorded: Vec::new(),
            failures: Vec::new(),
            queued: Vec::new(),
            queue_errors: Vec::new(),
            merged_base_at: None,
            uncommitted_changes: false,
            review: None,
            test_guard: None,
            tools: Vec::new(),
            next_step: None,
            unverified: Vec::new(),
            errored: Vec::new(),
            target: String::new(),
            stuck_held: Vec::new(),
        }
    }

    /// 開発役を呼ぶ前に確かめた見張りで確かめられなかったチェックを、締めの一覧の前に足す
    /// （同じチェックは先の理由を残す）。いまの台本の状態と突き合わせて絞り直す。
    pub fn add_earlier_unverified(&mut self, root: &Path, earlier: &[UnverifiedCheck]) {
        if earlier.is_empty() {
            return;
        }
        let Ok(project) = crate::notice::open_project(root) else { return };
        let mut items = earlier.to_vec();
        items.append(&mut self.unverified);
        self.unverified = finalize_unverified(&project, &self.target, items, &self.errored);
    }

    pub fn ok(&self) -> bool {
        self.merge == Merge::Ok
    }

    fn reason_of(&self, id: &str) -> &str {
        self.failures.iter().find(|f| f.check == id).map(|f| f.reason.as_str()).unwrap_or("理由の記録なし")
    }

    /// 端末に出す文（最後の行が判定）。
    pub fn render_text(&self) -> String {
        let mut o = String::new();
        // 道具をいまのソースと比べた結果は、見張り直しより前に比べたので先に出す。
        o.push_str(&render_tool_lines(&self.tools));
        if self.rechecked {
            o.push_str(&format!(
                "台本全体をモデルなしで見張り直しました{}\n",
                self.recheck_summary.as_deref().map(|s| format!("（{s}）")).unwrap_or_default()
            ));
            if self.newly_failed.is_empty() {
                o.push_str("  修正ループのあいだに落ちるようになったチェック: 無し\n");
            } else {
                o.push_str(&format!("  修正ループのあいだに落ちるようになったチェック（{} 件）:\n", self.newly_failed.len()));
                for id in &self.newly_failed {
                    o.push_str(&format!("    - {id}: {}\n", self.reason_of(id)));
                }
            }
            if self.already_failed.is_empty() {
                o.push_str("  前から落ちていたチェック: 無し\n");
            } else {
                o.push_str(&format!(
                    "  前から落ちていたチェック（{} 件: {}。この直しのせいではないので merge を止めない）:\n",
                    self.already_failed.len(),
                    self.already_failed.join(", ")
                ));
                for id in &self.already_failed {
                    o.push_str(&format!("    - {id}: {}\n", self.reason_of(id)));
                }
            }
            if self.human_recorded.is_empty() {
                o.push_str("  修正ループのあいだに人が記録したもの: 無し\n");
            } else {
                o.push_str(&format!(
                    "  修正ループのあいだに人が記録したもの（{} 件。人の確認の記録なので merge を止めない）:\n",
                    self.human_recorded.len()
                ));
                for id in &self.human_recorded {
                    o.push_str(&format!("    - {id}: {}\n", self.reason_of(id)));
                }
            }
            if self.needs_model.is_empty() {
                o.push_str("  確かめるのにモデルが要るチェック: 無し\n");
            } else {
                // 件数にかかわらず、端末には件数だけを 1 行で出す（id の一覧は --json の needs_model だけ）。
                o.push_str(&format!(
                    "  確かめるのにモデルが要るチェック: {} 件（再実行用スクリプトがない・古いので落ちたに数えない。id の一覧は --json の needs_model）\n",
                    self.needs_model.len()
                ));
            }
            for q in &self.queued {
                if q.added {
                    o.push_str(&format!(
                        "  修正ループの順番待ちに {}（{}）を入れました。シナリオを指定しない次の kantoku fix で先に直します（kantoku fix --queue で見る）\n",
                        q.scenario,
                        q.checks.join(", ")
                    ));
                } else {
                    o.push_str(&format!(
                        "  修正ループの順番待ちに {}（{}）はもう入っています（入った日時: {}）\n",
                        q.scenario,
                        q.checks.join(", "),
                        short_at(&q.at)
                    ));
                }
            }
            for e in &self.queue_errors {
                o.push_str(&format!("  ! {e}\n"));
            }
            if let Some(at) = &self.merged_base_at {
                o.push_str(&format!(
                    "  merge していない前の修正ループの変更が残っているので、最後に merge した時点（{}。merge していない変更が無かった最後の修正ループを始めた時点）も基準に使いました（両方の時点で落ちていたものだけを「前から落ちていた」に数えた）\n",
                    short_at(at)
                ));
            }
        }
        if !self.unverified.is_empty() {
            o.push_str(&format!(
                "確かめられなかったチェック（{} 件。修正ループの中の見張りで確かめられずに終わった。対象のシナリオの外のものは判定を変えない）:\n",
                self.unverified.len()
            ));
            for u in &self.unverified {
                match &u.reason {
                    Some(r) => o.push_str(&format!("  - {}: {r}\n", u.check)),
                    None => o.push_str(&format!("  - {}\n", u.check)),
                }
            }
        }
        // 判定には使わない手がかりは、判定の行と次の一手の行より前に置く。
        if let Some(h) = &self.review {
            o.push_str(&h.render_text());
        }
        if let Some(g) = &self.test_guard {
            o.push_str(&g.render_text());
        }
        if self.merge == Merge::Ok && self.uncommitted_changes {
            o.push_str(UNCOMMITTED_NOTE);
            o.push('\n');
        }
        if let Some(next) = &self.next_step {
            o.push_str(next);
            o.push('\n');
        }
        match self.merge {
            Merge::Ok => o.push_str(&format!("判定: merge してよい（{}）\n", self.merge_reason)),
            Merge::Blocked => o.push_str(&format!("判定: merge しない（{}）\n", self.merge_reason)),
        }
        o
    }
}

/// 修正ループの結果から merge の判定を出す。担当のシナリオが通ったとき（もともと落ちて
/// いなかったときも含む）だけ、台本全体を `recheck`（モデルなしの見張り）で見張り直す。
/// 起票だけ・断られたときは `None`（`--dry-run` で落ちたチェックがないときは、呼ぶ側が呼ばない）。
pub fn judge_merge(
    root: &Path,
    outcome: &FixOutcome,
    baseline: &Baseline,
    recheck: Arc<dyn WatchRunner>,
    progress: &(dyn Fn(&str) + Sync),
) -> Result<Option<MergeReport>, String> {
    judge_merge_with_tools(root, outcome, baseline, recheck, progress, &Vec::new)
}

/// [`judge_merge`] に、判定のための見張り直しの前に道具をいまのソースと比べる口を足したもの。
/// `tools` は見張り直しを走らせるときだけ呼ぶ。比べた道具が 1 つでも `different` か `unknown` なら、
/// 見張り直さずに「merge しない」にし、作り直してから出し直す次の一手を判定の直前に出す
/// （道具を自分で作り直さない）。
pub fn judge_merge_with_tools(
    root: &Path,
    outcome: &FixOutcome,
    baseline: &Baseline,
    recheck: Arc<dyn WatchRunner>,
    progress: &(dyn Fn(&str) + Sync),
    tools: &dyn Fn() -> Vec<ToolCheck>,
) -> Result<Option<MergeReport>, String> {
    judge_merge_full(root, outcome, &[], baseline, recheck, progress, tools)
}

/// [`judge_merge_with_tools`] に、開発役を呼ぶ前に確かめた見張りで確かめられなかったチェック
/// （`earlier`。[`super::fix::PendingReport::loop_unverified`]）を足したもの。締めの一覧の前に並べ、
/// 再実行用スクリプトが置かれなかったので確かめられなかったチェックは、判定の行と次の一手で
/// 「落ちた」「検証待ち」と分けて言う。
pub fn judge_merge_full(
    root: &Path,
    outcome: &FixOutcome,
    earlier: &[UnverifiedCheck],
    baseline: &Baseline,
    recheck: Arc<dyn WatchRunner>,
    progress: &(dyn Fn(&str) + Sync),
    tools: &dyn Fn() -> Vec<ToolCheck>,
) -> Result<Option<MergeReport>, String> {
    let report = judge_merge_inner(root, outcome, earlier, baseline, recheck, progress, tools)?;
    Ok(report.map(|mut m| {
        if m.target.is_empty() {
            m.target = outcome_scenario(outcome);
        }
        // 見張り直さなかったときも、試行の見張りで確かめられなかったチェックを締めに出す。
        if !m.rechecked {
            if let Ok(project) = crate::notice::open_project(root) {
                let mut items = earlier.to_vec();
                items.extend(attempts_unverified(outcome));
                m.unverified = finalize_unverified(&project, &m.target, items, &[]);
            }
        }
        m
    }))
}

/// 置かれなかったので確かめられなかったチェックの、次の一手（残した下書きの場所を入れる）。
fn unplaced_next_step(scenario: &str, items: &[&UnverifiedCheck]) -> String {
    let drafts: Vec<&str> = items.iter().filter_map(|u| u.draft.as_deref()).collect();
    let ids = items.iter().map(|u| u.check.as_str()).collect::<Vec<_>>().join(", ");
    let place = if drafts.is_empty() {
        "下書きは残せなかった".to_string()
    } else {
        format!("残した下書き: {} ", drafts.join(" / "))
    };
    format!(
        "次の一手: 再実行用スクリプトが置かれなかったチェック（{ids}。{place}）の下書きを見て、チェックの文（台本）と置く前の検査（道具）のどちらを直すかを決める（製品を直しても、打ち直しても同じところで止まる。直したら kantoku fix --scenario {scenario} --yes）"
    )
}

fn judge_merge_inner(
    root: &Path,
    outcome: &FixOutcome,
    earlier: &[UnverifiedCheck],
    baseline: &Baseline,
    recheck: Arc<dyn WatchRunner>,
    progress: &(dyn Fn(&str) + Sync),
    tools: &dyn Fn() -> Vec<ToolCheck>,
) -> Result<Option<MergeReport>, String> {
    let scenario = match outcome {
        // 起票だけ・断られたときは、判定を出さない。
        FixOutcome::Planned { .. } | FixOutcome::Declined { .. } => return Ok(None),
        // 名指ししたシナリオの検証待ちが確かめられないまま残った（`--no-model`・強いモデルが無い）ときも、
        // 今までどおり台本全体をモデルなしで見張り直す。判定は「merge しない」にし、その行で確かめていないことを言う。
        FixOutcome::PendingLeft { scenario, .. } => scenario.clone(),
        // 担当のシナリオに落ちが無い（前の修正ループで通ったなど）ときも、判定は必ず出す。
        FixOutcome::NothingFailing { scenario, .. } => scenario.clone().unwrap_or_default(),
        FixOutcome::ScriptTouched { scenario, files, .. } => {
            let guarded: Vec<&str> =
                files.iter().map(|f| f.as_str()).filter(|f| super::PROTECTED_FILES.contains(f)).collect();
            let what = if guarded.is_empty() {
                "開発役が原本の場所か台本の場所を変えた".to_string()
            } else {
                format!("開発役が守るファイル（{}）か原本の場所か台本の場所を変えた", guarded.join(", "))
            };
            return Ok(Some(MergeReport::not_resolved(format!(
                "担当の {scenario} が通っていない。{what}ので試行を失格にした。台本全体は見張り直していない"
            ))));
        }
        FixOutcome::ScriptReported { scenario, repeat_of, different_from, .. } => {
            let who = match (repeat_of, different_from) {
                (Some(_), _) => "Sakka が台本の側ではないと仕分けたのに、開発役がまた原因を台本の側と報告したので止めた（オーナーの判断待ち）".to_string(),
                (None, Some(prev)) => format!(
                    "開発役が原因を台本の側と報告したので止めた（前の発見 {prev} とは違う食い違いなので、Sakka の仕分け待ち）"
                ),
                (None, None) => "開発役が原因を台本の側と報告したので止めた（Sakka の仕分け待ち）".to_string(),
            };
            return Ok(Some(MergeReport::not_resolved(format!("担当の {scenario} が通っていない。{who}。台本全体は見張り直していない"))));
        }
        FixOutcome::GaveUp { scenario, attempts, .. } => {
            let why = attempts.last().and_then(|a| a.reason.clone()).map(|r| format!("（{}）", one_line(&r, 200))).unwrap_or_default();
            return Ok(Some(MergeReport::not_resolved(format!(
                "担当の {scenario} が通っていない{why}。台本全体は見張り直していない"
            ))));
        }
        FixOutcome::Resolved { scenario, .. } => scenario.clone(),
    };
    let tools = tools();
    // 違う道具と、比べられない道具（どちらも、いまのソースで作った道具だと言えない）。
    let different: Vec<&str> = tools.iter().filter(|t| t.is_different()).map(|t| t.name.as_str()).collect();
    let unknown: Vec<&str> =
        tools.iter().filter(|t| !t.is_different() && t.source_check != "same").map(|t| t.name.as_str()).collect();
    if !different.is_empty() || !unknown.is_empty() {
        let names = different.iter().chain(unknown.iter()).copied().collect::<Vec<_>>().join("、");
        let mut what: Vec<String> = Vec::new();
        if !different.is_empty() {
            what.push(format!("道具の実行ファイルがいまのソースと違う: {}", different.join("、")));
        }
        if !unknown.is_empty() {
            what.push(format!("道具の実行ファイルをいまのソースと比べられない: {}", unknown.join("、")));
        }
        let mut r = MergeReport::not_resolved(format!(
            "{}。古い道具で確かめた判定にしないため、台本全体は見張り直していない",
            what.join("。")
        ));
        let again = if scenario.is_empty() {
            "kantoku fix --yes".to_string()
        } else {
            format!("kantoku fix --scenario {scenario} --yes")
        };
        r.next_step = Some(format!(
            "次の一手: 道具（{names}）を作り直してから {again} を打つ（修正ループは道具を作り直さない）"
        ));
        r.tools = tools;
        return Ok(Some(r));
    }
    progress("台本全体をモデルなしで見張り直します（merge してよいかを決める）");
    let watcher = Watcher::new(WatchTarget::new(root, None), recheck).skip_unchanged(false).ignore_dependencies(true);
    let tick = watcher.tick(progress).map_err(|e| format!("台本全体の見張り直しを回せません: {e}"))?;
    let report = match tick {
        TickOutcome::Ran { report } => report,
        other => {
            let mut r = MergeReport::not_resolved(format!("台本全体の見張り直しが走らなかった: {}", other.summary_ja()));
            r.rechecked = false;
            return Ok(Some(r));
        }
    };
    let verify = report.verify.clone().unwrap_or_default();
    // 仕分けていない「止まっている」の発見があって知らせを抑えたシナリオは、`kantoku watch` と
    // 同じ 1 行を進み具合に出す（見張り直し 1 回につき、シナリオごとに 1 行）。
    for h in &verify.stuck_held {
        progress(&h.line());
    }
    // 判定のときの記録を読み直す（修正ループのあいだに人が付けた記録も入る）。
    let mut project = crate::notice::open_project(root)?;
    let now = failing_now(&project);

    let mut newly: Vec<String> = Vec::new();
    let mut already: Vec<String> = Vec::new();
    let mut human: Vec<String> = Vec::new();
    let mut failures: Vec<RecheckFailure> = Vec::new();
    // 名指ししたシナリオの検証待ちが残った（PendingLeft）ときは、開発役を呼んでおらず、修正ループは
    // 何も変えていない。前の記録が「通った」でも、いま落ちるものはこの修正ループのせいではないので、
    // 「前から落ちていた」に数える（merge していない変更が前からあるときは、最後に merge した時点の控えには従う）。
    let untouched = matches!(outcome, FixOutcome::PendingLeft { .. });
    let failed_before = |id: &str| {
        if untouched {
            baseline.merged.as_ref().is_none_or(|m| m.failed.contains_key(id))
        } else {
            baseline.failed_before(id)
        }
    };
    // 記録の上で落ちているもの。
    for (id, f) in &now {
        if f.by_human && !baseline.same_record(id, &f.at) {
            // 修正ループのあいだに人が記録した（前は落ちていなかった・付け直された）。
            human.push(id.clone());
        } else if failed_before(id) {
            already.push(id.clone());
        } else {
            newly.push(id.clone());
        }
        failures.push(RecheckFailure { check: id.clone(), reason: f.reason.clone() });
    }
    // 記録に残せなかった誤り（スクリプトを走らせられない・記録できない）も、前は落ちていなかったなら新しく落ちたに数える。
    for c in verify.checks.iter().filter(|c| c.result == CheckResult::Error) {
        let id = format!("{}/{}", c.scenario, c.check);
        if now.contains_key(&id) {
            continue;
        }
        let reason = one_line(c.summary.as_deref().unwrap_or("見張りで誤りが出た"), FAILED_REASON_MAX);
        if failed_before(&id) {
            already.push(id.clone());
        } else {
            newly.push(id.clone());
        }
        failures.push(RecheckFailure { check: id, reason });
    }
    let mut needs_model: Vec<String> = Vec::new();
    for c in verify.checks.iter().filter(|c| matches!(c.result, CheckResult::NeedsModel | CheckResult::StaleScript)) {
        let id = format!("{}/{}", c.scenario, c.check);
        if !now.contains_key(&id) && !needs_model.contains(&id) {
            needs_model.push(id);
        }
    }
    // 理由は「新しく落ちた」→「前から」→「人が記録した」の順に並べる。
    failures.sort_by_key(|f| {
        let rank = if newly.contains(&f.check) {
            0
        } else if human.contains(&f.check) {
            2
        } else {
            1
        };
        (rank, f.check.clone())
    });
    let passed = verify.checks.iter().filter(|c| c.result == CheckResult::Passed).count();
    let summary = format!(
        "通った {passed}・落ちた {}{}・モデルが要る {}{}",
        newly.len() + already.len(),
        if human.is_empty() { String::new() } else { format!("・人が記録した落ち {}", human.len()) },
        needs_model.len(),
        if verify.model_calls == 0 { "・モデル呼び出し 0 回".to_string() } else { format!("・モデル呼び出し {} 回", verify.model_calls) }
    );
    let head = match outcome {
        FixOutcome::NothingFailing { .. } if scenario.is_empty() => "落ちている auto のチェックはなく".to_string(),
        FixOutcome::NothingFailing { message, .. } if message.contains("検証待ち") => {
            format!("担当の {scenario} の検証待ちのチェックを確かめてどれも通り")
        }
        FixOutcome::NothingFailing { .. } | FixOutcome::PendingLeft { .. } => {
            format!("担当の {scenario} に落ちている auto のチェックはなく")
        }
        _ => format!("担当の {scenario} が通り"),
    };
    let (merge, merge_reason) = if newly.is_empty() {
        let mut why = if already.is_empty() && human.is_empty() {
            format!("{head}、ほかに落ちているチェックはない")
        } else {
            format!("{head}、新しく落ちたチェックはない")
        };
        if !already.is_empty() {
            why.push_str(&format!("。前から落ちていた {} 件は merge を止めない", already.len()));
        }
        if !human.is_empty() {
            why.push_str(&format!("。修正ループのあいだに人が記録した {} 件は merge を止めない", human.len()));
        }
        (Merge::Ok, why)
    } else {
        (Merge::Blocked, format!("修正ループのあいだに落ちるようになったチェックがある: {}", newly.join(", ")))
    };
    let (mut merge, mut merge_reason) = (merge, merge_reason);
    let mut next_step = None;
    let errored: Vec<String> = verify
        .checks
        .iter()
        .filter(|c| c.result == CheckResult::Error)
        .map(|c| format!("{}/{}", c.scenario, c.check))
        .collect();
    // 締めの「確かめられなかったチェック」の一覧（開発役を呼ぶ前の見張り → 試行の見張り → 見張り直しの順）。
    let mut loop_items = earlier.to_vec();
    loop_items.extend(attempts_unverified(outcome));
    loop_items.extend(unverified_of(&verify.checks));
    let unverified = finalize_unverified(&project, &scenario, loop_items, &errored);
    // 担当のシナリオで、再実行用スクリプトが置かれなかったので確かめられなかったチェック。
    // 判定の行と次の一手では、id を「落ちた」「検証待ち」と並べず、件数と下書きの場所で言う。
    let prefix = format!("{scenario}/");
    let unplaced: Vec<&UnverifiedCheck> =
        unverified.iter().filter(|u| u.unplaced && !scenario.is_empty() && u.check.starts_with(&prefix)).collect();
    let is_unplaced = |id: &str| unplaced.iter().any(|u| u.check == id);
    if let FixOutcome::PendingLeft { pending, .. } = outcome {
        let ids: Vec<String> =
            pending.iter().map(|c| format!("{scenario}/{c}")).filter(|id| !is_unplaced(id)).collect();
        // 名指ししたシナリオの検証待ちが確かめられないまま残ったら、merge しない（判定の頭は 2 つのまま）。
        // 台本全体の見張り直しと、前から落ちていたチェックを順番待ちに入れることは今までどおり行う。
        if !ids.is_empty() {
            let ids = ids.join(", ");
            if merge == Merge::Ok {
                merge = Merge::Blocked;
                merge_reason = format!("名指しした {scenario} の検証待ち（{ids}）が残っていて、確かめていない。{merge_reason}");
            } else {
                merge_reason.push_str(&format!("。名指しした {scenario} の検証待ち（{ids}）は確かめていない"));
            }
            next_step = Some(format!(
                "次の一手: 強いモデルを使える打ち方で kantoku fix --scenario {scenario} --yes を打ち直して、検証待ちを確かめる"
            ));
        }
    }
    // 対象のシナリオの自動のチェックが 1 つでも通っていなければ（落ちている・検証待ち・見張りで
    // 確かめられなかった）、開発役を呼んだか、強いモデルを使えたかによらず merge しない。
    // 人の確認（manual）は数えない。対象のシナリオの外のものは判定を変えない。
    if !scenario.is_empty() {
        let already_named: Vec<String> = match outcome {
            FixOutcome::PendingLeft { pending, .. } => pending.iter().map(|c| format!("{scenario}/{c}")).collect(),
            _ => Vec::new(),
        };
        let left: Vec<(String, &str)> = target_not_passed(&project, &scenario, &errored)
            .into_iter()
            .filter(|(id, _)| !already_named.contains(id) && !is_unplaced(id))
            .collect();
        if !left.is_empty() {
            let list = left.iter().map(|(id, why)| format!("{id}（{why}）")).collect::<Vec<_>>().join(", ");
            let what = format!("担当の {scenario} の自動のチェックに通っていないものがある: {list}");
            if merge == Merge::Ok {
                merge = Merge::Blocked;
                merge_reason = format!("{what}。{merge_reason}");
            } else {
                merge_reason.push_str(&format!("。{what}"));
            }
            if next_step.is_none() {
                let failing = left.iter().any(|(_, why)| *why == "落ちている");
                next_step = Some(if failing {
                    format!("次の一手: kantoku fix --scenario {scenario} --yes を打ち直して、落ちているチェックを直し、通っていないチェックを確かめる")
                } else {
                    format!(
                        "次の一手: 強いモデルを使える打ち方で kantoku fix --scenario {scenario} --yes を打ち直して、通っていないチェック（{}）を確かめる",
                        left.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>().join(", ")
                    )
                });
            }
        }
    }
    if !unplaced.is_empty() {
        // 置かれなかったので確かめられなかったチェックが担当のシナリオに残った: 今までどおり merge しない。
        // 製品を直しても通らないので、次の一手は下書きを見て台本か道具のどちらを直すかを決めること。
        let what = format!(
            "担当の {scenario} の自動のチェック {} 件（{}）は、{UNPLACED_JA}ため{UNVERIFIED_JA}（上の「確かめられなかったチェック」の一覧）",
            unplaced.len(),
            unplaced.iter().map(|u| u.check.as_str()).collect::<Vec<_>>().join(", ")
        );
        if merge == Merge::Ok {
            merge = Merge::Blocked;
            merge_reason = format!("{what}。{merge_reason}");
        } else {
            merge_reason.push_str(&format!("。{what}"));
        }
        let step = unplaced_next_step(&scenario, &unplaced);
        next_step = Some(match next_step {
            Some(other) => format!("{step}。あわせて、{}", other.trim_start_matches("次の一手: ")),
            None => step,
        });
    }
    // 前から落ちていた自動のチェックは、merge してよいかに関わらず順番待ちに入れる。
    let mut queue_errors = Vec::new();
    let queued = enqueue_already(&mut project, &already, &mut queue_errors);
    Ok(Some(MergeReport {
        merge,
        merge_reason,
        rechecked: true,
        recheck_summary: Some(summary),
        newly_failed: newly,
        already_failed: already,
        needs_model,
        human_recorded: human,
        failures,
        queued,
        queue_errors,
        merged_base_at: baseline.merged.as_ref().map(|m| m.at.clone()),
        uncommitted_changes: false,
        review: None,
        test_guard: None,
        tools,
        next_step,
        unverified,
        errored,
        target: scenario.clone(),
        stuck_held: verify.stuck_held.clone(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(needs_model: usize, human: &[&str]) -> MergeReport {
        let mut r = MergeReport::not_resolved(String::new());
        r.merge = Merge::Ok;
        r.merge_reason = "担当の x が通った".into();
        r.rechecked = true;
        r.needs_model = (1..=needs_model).map(|i| format!("a/s1-c{i}")).collect();
        r.human_recorded = human.iter().map(|s| s.to_string()).collect();
        r.failures = human.iter().map(|s| RecheckFailure { check: s.to_string(), reason: "文字が小さい".into() }).collect();
        r
    }

    #[test]
    fn uncommitted_note_comes_right_before_an_ok_verdict_only() {
        let mut r = report(0, &[]);
        r.uncommitted_changes = true;
        let t = r.render_text();
        let lines: Vec<&str> = t.trim_end().lines().collect();
        assert!(lines[lines.len() - 1].starts_with("判定: merge してよい"), "{t}");
        let prev = lines[lines.len() - 2];
        assert!(prev.contains("commit") && prev.contains("git status"), "{t}");
        r.merge = Merge::Blocked;
        let t = r.render_text();
        assert!(!t.contains("git status"), "{t}");
        assert!(t.trim_end().lines().last().unwrap().starts_with("判定: merge しない"), "{t}");
        let mut clean = report(0, &[]);
        clean.uncommitted_changes = false;
        assert!(!clean.render_text().contains("git status"));
    }

    #[test]
    fn checks_needing_a_model_show_only_the_count_and_the_verdict_is_last() {
        let few = report(3, &[]).render_text();
        assert!(few.contains("確かめるのにモデルが要るチェック: 3 件"), "{few}");
        assert!(!few.contains("a/s1-c"), "{few}");
        assert!(few.trim_end().lines().last().unwrap().starts_with("判定: merge してよい"), "{few}");
        let many = report(11, &[]).render_text();
        assert!(many.contains("確かめるのにモデルが要るチェック: 11 件"), "{many}");
        assert!(!many.contains("a/s1-c"), "{many}");
        assert!(many.trim_end().lines().last().unwrap().starts_with("判定: merge してよい"), "{many}");
    }

    #[test]
    fn with_a_merged_base_only_checks_failing_at_both_points_count_as_already_failing() {
        let mut b = Baseline::default();
        b.failed.insert("a/s1-c1".into(), "x".into());
        b.failed.insert("a/s1-c2".into(), "y".into());
        assert!(b.failed_before("a/s1-c1") && b.failed_before("a/s1-c2"));
        let mut m = MergedBaseline { at: "2026-12-05T03:30:00+09:00".into(), failed: BTreeMap::new() };
        m.failed.insert("a/s1-c1".into(), "x".into());
        m.failed.insert("a/s1-c3".into(), "z".into());
        b.merged = Some(m);
        assert!(b.failed_before("a/s1-c1"));
        // 前の回が壊した（最後に merge した時点では落ちていなかった）。
        assert!(!b.failed_before("a/s1-c2"));
        // 前の回で直したものをまた壊した（この修正ループを始めた時点では通っていた）。
        assert!(!b.failed_before("a/s1-c3"));
    }

    #[test]
    fn the_merged_base_line_has_its_date_and_time() {
        let mut r = report(0, &[]);
        r.merged_base_at = Some("2026-12-05T03:30:00+09:00".into());
        let t = r.render_text();
        assert!(t.contains("最後に merge した時点（2026-12-05 03:30。"), "{t}");
        assert!(t.trim_end().lines().last().unwrap().starts_with("判定:"), "{t}");
        assert!(!report(0, &[]).render_text().contains("最後に merge した時点"));
    }

    #[test]
    fn unmerged_changes_skip_script_state_and_runtime_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let git = |args: &[&str]| {
            let ok = std::process::Command::new("git").arg("-C").arg(root).args(args).output().unwrap();
            assert!(ok.status.success(), "{}", String::from_utf8_lossy(&ok.stderr));
        };
        assert_eq!(unmerged_changes(root), None);
        git(&["init", "-q"]);
        std::fs::create_dir_all(root.join("daihon/state")).unwrap();
        std::fs::create_dir_all(root.join("daihon/scenarios")).unwrap();
        std::fs::write(root.join("daihon/spec.md"), "# spec\n").unwrap();
        std::fs::write(root.join("daihon/scenarios/a.md"), "a").unwrap();
        std::fs::write(root.join("daihon/state/a.json"), "{}").unwrap();
        git(&["add", "-A"]);
        git(&["-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-qm", "base"]);
        assert_eq!(unmerged_changes(root), Some(vec![]));
        std::fs::write(root.join("daihon/state/a.json"), "{\"x\":1}").unwrap();
        std::fs::create_dir_all(root.join(".kantoku")).unwrap();
        std::fs::write(root.join(".kantoku/x.json"), "{}").unwrap();
        std::fs::create_dir_all(root.join(".daihon")).unwrap();
        std::fs::write(root.join(".daihon/y"), "").unwrap();
        assert_eq!(unmerged_changes(root), Some(vec![]));
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::write(root.join("bin/tool"), "").unwrap();
        assert_eq!(unmerged_changes(root), Some(vec!["bin/tool".to_string()]));
    }

    #[test]
    fn human_records_are_listed_separately_with_their_reason() {
        let t = report(0, &["b/s2-c2"]).render_text();
        assert!(t.contains("  修正ループのあいだに人が記録したもの（1 件"), "{t}");
        assert!(t.contains("    - b/s2-c2: 文字が小さい\n"), "{t}");
        let none = report(0, &[]).render_text();
        assert!(none.contains("  修正ループのあいだに人が記録したもの: 無し\n"), "{none}");
        let v = serde_json::to_value(report(0, &["b/s2-c2"])).unwrap();
        assert_eq!(v["human_recorded"], serde_json::json!(["b/s2-c2"]));
    }

    #[test]
    fn the_unverified_list_has_a_heading_one_line_per_check_and_comes_before_the_verdict() {
        let mut r = report(0, &[]);
        r.merge = Merge::Blocked;
        r.merge_reason = "担当の a の自動のチェックに通っていないものがある: a/s1-c1（検証待ち）".into();
        r.next_step = Some("次の一手: 強いモデルを使える打ち方で kantoku fix --scenario a --yes を打ち直して".into());
        r.unverified = vec![
            UnverifiedCheck::new("a/s1-c1", Some("強いモデルを使わなかった".into()), false),
            UnverifiedCheck::new("b/s2-c1", None, true),
        ];
        let t = r.render_text();
        let lines: Vec<&str> = t.trim_end().lines().collect();
        let h = lines.iter().position(|l| l.starts_with("確かめられなかったチェック（2 件")).expect(&t);
        assert_eq!(lines[h + 1], "  - a/s1-c1: 強いモデルを使わなかった", "{t}");
        assert_eq!(lines[h + 2], "  - b/s2-c1", "{t}");
        assert!(lines[lines.len() - 2].contains("kantoku fix --scenario a"), "{t}");
        assert!(lines[lines.len() - 1].starts_with("判定: merge しない") && lines[lines.len() - 1].contains("a/s1-c1"), "{t}");
        let v = serde_json::to_value(&r).unwrap();
        assert_eq!(
            v["unverified"],
            serde_json::json!([{"check": "a/s1-c1", "reason": "強いモデルを使わなかった"}, {"check": "b/s2-c1", "reason": null}])
        );
        // 1 つも無ければ一覧を出さず、JSON は空の配列。
        let none = report(0, &[]);
        assert!(!none.render_text().contains("確かめられなかったチェック"));
        assert_eq!(serde_json::to_value(&none).unwrap()["unverified"], serde_json::json!([]));
    }

    fn check_outcome(result: CheckResult, summary: &str, kept: Option<&str>) -> CheckOutcome {
        CheckOutcome {
            scenario: "a".into(),
            check: "s1-c3".into(),
            result,
            via: "model".into(),
            recorded_by: None,
            exit_code: None,
            summary: Some(summary.into()),
            script: None,
            diagnosis: None,
            repair: None,
            rewrites_exhausted: None,
            kept_draft: kept.map(str::to_string),
            hit_lines: Vec::new(),
        }
    }

    #[test]
    fn an_unplaced_script_is_told_apart_with_the_kept_draft_and_never_called_failed() {
        let draft = ".kantoku/verify/unplaced/a/s1-c3-20261209-000000.sh";
        let u = unverified_of(&[check_outcome(CheckResult::Error, "置かなかった（通ったにしない）", Some(draft))]);
        assert_eq!(u.len(), 1);
        assert!(u[0].unplaced);
        assert_eq!(u[0].draft.as_deref(), Some(draft));
        let reason = u[0].reason.clone().unwrap();
        assert!(reason.starts_with("確かめられなかった（再実行用スクリプトが置かれなかった。残した下書き: "), "{reason}");
        assert!(reason.contains(draft) && !reason.contains("落ち") && !reason.contains("検証待ち"), "{reason}");
        let v = serde_json::to_value(&u[0]).unwrap();
        assert_eq!(v["unplaced"], serde_json::json!(true));
        assert_eq!(v["draft"], serde_json::json!(draft));
        // ほかの理由で確かめられなかったものには unplaced も draft も無い。
        let other = unverified_of(&[check_outcome(CheckResult::NeedsModel, "モデルが要る", None)]);
        assert!(!other[0].unplaced);
        let v = serde_json::to_value(&other[0]).unwrap();
        assert!(v.get("unplaced").is_none() && v.get("draft").is_none(), "{v}");
        // 次の一手は下書きの場所を入れ、強いモデルで打ち直すことを言わない。
        let step = unplaced_next_step("a", &[&u[0]]);
        assert!(step.starts_with("次の一手: ") && step.contains(draft) && !step.contains("強いモデルを使える打ち方"), "{step}");
    }

    fn tool(name: &str, check: &str, commit: Option<&str>, source: Option<&str>) -> ToolCheck {
        ToolCheck {
            name: name.into(),
            commit: commit.map(str::to_string),
            source: source.map(str::to_string),
            source_check: check.into(),
        }
    }

    #[test]
    fn tool_lines_come_before_the_next_step_and_the_verdict() {
        let mut r = report(0, &[]);
        r.tools = vec![
            tool("daihon", "same", Some("abcdef0123456789abcdef0123456789abcdef01"), Some("/r/daihon")),
            tool("sakka", "unknown", None, None),
        ];
        let t = r.render_text();
        let lines: Vec<&str> = t.lines().collect();
        assert!(lines[0].contains("daihon") && lines[0].contains("同じ") && lines[0].contains("abcdef0"), "{t}");
        assert!(lines[1].contains("sakka") && lines[1].contains("比べられない"), "{t}");
        assert!(lines.last().unwrap().starts_with("判定: merge してよい"), "{t}");
        let v = serde_json::to_value(&r).unwrap();
        assert_eq!(v["tools"][1], serde_json::json!({"name": "sakka", "commit": null, "source": null, "source_check": "unknown"}));
        // 当たる道具が無ければ空の配列。
        assert_eq!(serde_json::to_value(report(0, &[])).unwrap()["tools"], serde_json::json!([]));
    }

    #[test]
    fn a_different_tool_is_named_and_the_next_step_is_right_before_the_verdict() {
        let mut r = MergeReport::not_resolved("道具の実行ファイルがいまのソースと違う: kantoku".into());
        r.tools = vec![tool("kantoku", "different", None, Some("/r/k"))];
        r.next_step = Some("次の一手: 道具（kantoku）を作り直してから kantoku fix --scenario a --yes を打つ".into());
        let t = r.render_text();
        let lines: Vec<&str> = t.trim_end().lines().collect();
        assert!(lines[0].contains("kantoku") && lines[0].contains("違う"), "{t}");
        assert!(lines[lines.len() - 2].contains("kantoku fix --scenario a --yes"), "{t}");
        assert!(lines[lines.len() - 1].starts_with("判定: merge しない") && lines[lines.len() - 1].contains("kantoku"), "{t}");
    }

    #[test]
    fn a_tool_that_cannot_be_compared_blocks_without_rechecking() {
        struct NeverRuns;
        impl WatchRunner for NeverRuns {
            fn name(&self) -> &str {
                "never"
            }
            fn run_once(&self, _: &crate::watch::WatchRequest<'_>) -> crate::watch::RunnerOutput {
                panic!("比べられない道具があるときは、台本全体を見張り直さない")
            }
        }
        let dir = std::env::temp_dir().join(format!("kantoku-unknown-tool-{}", std::process::id()));
        let outcome = FixOutcome::NothingFailing {
            message: String::new(),
            scenario: Some("a".into()),
            held: Vec::new(),
            pending_scenarios: Vec::new(),
        };
        let runner: Arc<dyn WatchRunner> = Arc::new(NeverRuns);
        let r = judge_merge_with_tools(&dir, &outcome, &Baseline::default(), runner, &|m| {
            assert!(!m.contains("見張り直します"), "{m}")
        }, &|| vec![tool("daihon", "unknown", None, Some("/r/d")), tool("kantoku", "same", None, Some("/r/k"))])
        .unwrap()
        .unwrap();
        assert_eq!(r.merge, Merge::Blocked);
        assert!(!r.rechecked);
        let t = r.render_text();
        let lines: Vec<&str> = t.trim_end().lines().collect();
        assert!(lines.iter().any(|l| l.contains("daihon") && l.contains("比べられない")), "{t}");
        assert!(lines[lines.len() - 2].contains("kantoku fix --scenario a --yes"), "{t}");
        assert!(lines[lines.len() - 1].starts_with("判定: merge しない") && lines[lines.len() - 1].contains("daihon"), "{t}");
    }
}

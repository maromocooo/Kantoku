//! 記録を変えずに、再実行用スクリプトだけを走らせる口（`kantoku watch --no-record`）。
//!
//! 修正ループの開発役が「終わった」と言う前に、担当シナリオのチェックを自分で
//! 確かめるためのもの。モデルは呼ばず、台本ディレクトリ（中身も `state/` も）にも
//! `.kantoku/` にも何も書かず、見張りのロックも取らない（修正ループの最中に
//! 開発役が走らせても止まらない）。チェックを付けるのは今までどおり見張り役だけ。
//!
//! チェックごとの結果は、通った・落ちた（理由 1 行）・走らせていない（理由）の 3 つ。
//! 走らせないのは、人の確認・スクリプトがない・定義が変わってスクリプトが古い・
//! スクリプトが 77（この環境では実行できない）で終わったもの、目印（`DAIHON_AGENT`）を
//! 外す書き方のスクリプト（走らせる前に調べる）。

use std::path::Path;
use std::time::Duration;

use daihon_core::Project;
use serde::Serialize;

use super::lint::{agent_mark_issues, mark_label, one_line};
use super::verify::{failure_reason_line, reason_line, run_script, EXIT_UNRUNNABLE};
use crate::agent_runs::fix::{rerun_availability, RerunAvailability};

/// 再実行用スクリプトの時間の上限の既定値（見張りと同じ）。リポジトリの設定は
/// [`super::limits::ScriptLimits::load_for_root`] で読む。
pub const DEFAULT_SCRIPT_TIMEOUT: Duration = Duration::from_secs(super::limits::DEFAULT_SCRIPT_TIMEOUT_SECS);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RerunResult {
    Passed,
    Failed,
    NotRun,
}

impl RerunResult {
    pub fn label_ja(self) -> &'static str {
        match self {
            RerunResult::Passed => "通った",
            RerunResult::Failed => "落ちた",
            RerunResult::NotRun => "走らせていない",
        }
    }
}

/// チェック 1 つの結果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RerunCheck {
    pub scenario: String,
    pub check: String,
    pub result: RerunResult,
    /// 落ちた理由・走らせていない理由（1 行）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// 走らせた再実行用スクリプト（ルートからの相対パス）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub script: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
}

/// `kantoku watch --no-record` の結果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RerunReport {
    pub checks: Vec<RerunCheck>,
    /// いつも `false`（記録は変えていない）。
    pub recorded: bool,
}

impl RerunReport {
    pub fn failed(&self) -> usize {
        self.checks.iter().filter(|c| c.result == RerunResult::Failed).count()
    }

    pub fn render_text(&self) -> String {
        let mut o = String::new();
        for c in &self.checks {
            o.push_str(&format!(
                "    {}/{}: {}{}\n",
                c.scenario,
                c.check,
                c.result.label_ja(),
                c.reason.as_deref().map(|r| format!(" — {r}")).unwrap_or_default()
            ));
        }
        let count = |r: RerunResult| self.checks.iter().filter(|c| c.result == r).count();
        o.push_str(&format!(
            "再実行の結果: 通った {}・落ちた {}・走らせていない {}\n",
            count(RerunResult::Passed),
            count(RerunResult::Failed),
            count(RerunResult::NotRun)
        ));
        o.push_str("記録は変えていません（--no-record。チェックを付けるのは見張り役だけです）\n");
        o
    }
}

/// `scenario`（なければ台本のすべてのシナリオ）の再実行用スクリプトを、記録を変えずに走らせる。
pub fn rerun_without_record(
    root: &Path,
    scenario: Option<&str>,
    timeout: Duration,
    progress: &dyn Fn(&str),
) -> Result<RerunReport, String> {
    let project = Project::open(root).map_err(|e| format!("台本を開けません（{}）: {e}", root.display()))?;
    let ids: Vec<String> = match scenario {
        Some(id) => {
            if project.script.scenario(id).is_none() {
                return Err(format!("シナリオ `{id}` は台本にありません"));
            }
            vec![id.to_string()]
        }
        None => project.script.scenarios.iter().map(|e| e.id.clone()).collect(),
    };
    let mut checks = Vec::new();
    for sid in &ids {
        for (cid, avail) in rerun_availability(&project, sid) {
            let mut c = RerunCheck {
                scenario: sid.clone(),
                check: cid.clone(),
                result: RerunResult::NotRun,
                reason: None,
                script: None,
                exit_code: None,
            };
            match avail {
                RerunAvailability::Human(r) => {
                    c.reason = Some(if r.is_empty() {
                        "人の確認なので走らせていない".into()
                    } else {
                        format!("人の確認（manual:{}）なので走らせていない", r.join(","))
                    });
                }
                RerunAvailability::Missing => {
                    c.reason = Some("再実行用スクリプトがまだないので走らせていない（手順を読んで確かめる）".into());
                }
                RerunAvailability::Stale(p) => {
                    c.reason = Some(format!("定義が変わってスクリプトが古いので走らせていない（`{p}`。手順を読んで確かめる）"));
                }
                RerunAvailability::Script(rel) => {
                    // 目印（DAIHON_AGENT・GEKIDAN_INSIDE_RUN）を外す書き方のスクリプトは走らせない（script-keep-mark r5・r7）。
                    let text = std::fs::read_to_string(project.abs(&rel)).unwrap_or_default();
                    let marks = agent_mark_issues(&text);
                    if !marks.is_empty() {
                        c.reason = Some(format!(
                            "{} を外す書き方なので走らせられない（`{rel}`。見張りが強いモデルに作り直させる）: {}",
                            mark_label(&marks),
                            one_line(&marks)
                        ));
                        progress(&format!("{sid}/{cid}: {}", c.reason.as_deref().unwrap_or_default()));
                        c.script = Some(rel);
                        checks.push(c);
                        continue;
                    }
                    progress(&format!("{sid}/{cid}: {rel} を走らせます"));
                    let run = run_script(&project.abs(&rel), root, timeout);
                    c.script = Some(rel);
                    c.exit_code = run.exit_code;
                    match (run.error, run.exit_code) {
                        (Some(e), _) => {
                            c.result = RerunResult::Failed;
                            c.reason = Some(e);
                        }
                        (None, _) if run.timed_out => {
                            c.result = RerunResult::Failed;
                            c.reason = Some(format!("時間切れ（上限 {} 秒）で止めた", timeout.as_secs()));
                        }
                        (None, Some(0)) => c.result = RerunResult::Passed,
                        (None, Some(EXIT_UNRUNNABLE)) => {
                            c.reason = Some(format!(
                                "この環境では実行できない（終了コード 77）{}",
                                reason_line(&run.log).map(|l| format!(": {l}")).unwrap_or_default()
                            ));
                        }
                        (None, code) => {
                            c.result = RerunResult::Failed;
                            c.reason = Some(format!(
                                "終了コード {}: {}",
                                code.map(|c| c.to_string()).unwrap_or_else(|| "なし（シグナル）".into()),
                                failure_reason_line(&run.log).unwrap_or_else(|| "（出力なし）".into())
                            ));
                        }
                    }
                }
            }
            checks.push(c);
        }
    }
    Ok(RerunReport { checks, recorded: false })
}

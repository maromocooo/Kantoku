//! 作ってほしいシナリオを修正ループの順番待ちに「作る」（`reason: build`）として入れる口と、
//! 順番待ちから外す口（`kantoku fix --enqueue` / `kantoku fix --dequeue`）。
//!
//! * 入れられるのは、一覧にあり、見送りでなく、詳細があり、依存を満たし、使うペルソナが
//!   どれも承認済みで、まだ作り終わっていない（通った・人の確認待ちでない）シナリオだけ。
//!   合わなければ理由を全部出して断り、順番待ちは変えない。
//! * もう入っているシナリオは 2 度入らない（入っていることを出す。断りではない）。
//! * 作っている途中のエージェントが自分で次の仕事を増やせないように、修正ループや Sakka の実行の中から
//!   呼ばれた印（[`crate::workers::INSIDE_RUN_ENV`]）のある環境からは、入れるのも外すのも断る。
//!   目印（[`daihon_core::human_log::AGENT_MARK_ENV`]）だけのとき（秘書など、外から呼ぶエージェント）は受け付ける。
//! * 順番待ちのファイルを書くのは daihon-core（[`daihon_core::Project::enqueue_build`]・
//!   [`daihon_core::Project::dequeue_fix`]）。ここでは条件を確かめるだけ。
//! * `kantoku fix --enqueue <シナリオ> --check` は、入れようとしたときと同じ規則で答えだけを出し、
//!   順番待ちは作りも変えもしない（入れられるなら `would_add`）。

use std::path::Path;

use daihon_core::{
    status_report, ApprovalStatus, Dependency, Enqueued, FixReason, Project, Status,
};
use serde::Serialize;

use crate::notice;
use crate::workers::INSIDE_RUN_ENV;

/// `kantoku fix --enqueue` の結果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum EnqueueResult {
    /// 「作る」として新しく入れた。
    Added {
        scenario: String,
        reason: FixReason,
        at: String,
    },
    /// もう入っていた（入った理由と日時はそのまま）。
    Already {
        scenario: String,
        reason: FixReason,
        at: String,
    },
    /// 入れられる（`kantoku fix --enqueue <シナリオ> --check` の答え。順番待ちは変えていない）。
    WouldAdd { scenario: String, reason: FixReason },
    /// 入れなかった（理由を全部）。
    Refused {
        scenario: String,
        reasons: Vec<String>,
    },
}

impl EnqueueResult {
    pub fn ok(&self) -> bool {
        !matches!(self, EnqueueResult::Refused { .. })
    }

    pub fn render_text(&self) -> String {
        use super::recheck::short_at;
        match self {
            EnqueueResult::Added { scenario, reason, at } => format!(
                "修正ループの順番待ちに {scenario} を入れました（入った理由: {}、入った日時: {}）。シナリオを指定しない kantoku fix が古い順に選びます（kantoku fix --queue で見る）\n",
                reason.label(),
                short_at(at)
            ),
            EnqueueResult::WouldAdd { scenario, reason } => format!(
                "{scenario} は修正ループの順番待ちに入れられます（入れるなら入った理由: {}）。確かめただけで、順番待ちは変えていません（入れるなら kantoku fix --enqueue {scenario}）\n",
                reason.label()
            ),
            EnqueueResult::Already { scenario, reason, at } => format!(
                "{scenario} はもう修正ループの順番待ちに入っています（入った理由: {}、入った日時: {}）。2 度は入れません\n",
                reason.label(),
                short_at(at)
            ),
            EnqueueResult::Refused { scenario, reasons } => {
                let mut o = format!("{scenario} を修正ループの順番待ちに入れませんでした（順番待ちは変えていません）:\n");
                for r in reasons {
                    o.push_str(&format!("  - {r}\n"));
                }
                o
            }
        }
    }
}

/// `kantoku fix --dequeue` の結果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum DequeueResult {
    /// 外した。
    Removed {
        scenario: String,
        reason: FixReason,
        at: String,
    },
    /// 入っていなかった。
    NotQueued { scenario: String },
    /// 目印のある環境なので外さなかった。
    Refused {
        scenario: String,
        reasons: Vec<String>,
    },
}

impl DequeueResult {
    pub fn ok(&self) -> bool {
        matches!(self, DequeueResult::Removed { .. })
    }

    pub fn render_text(&self) -> String {
        match self {
            DequeueResult::Removed { scenario, reason, at } => format!(
                "修正ループの順番待ちから {scenario} を外しました（入った理由: {}、入った日時: {}）\n",
                reason.label(),
                super::recheck::short_at(at)
            ),
            DequeueResult::NotQueued { scenario } => {
                format!("{scenario} は修正ループの順番待ちに入っていません（kantoku fix --queue で見る）\n")
            }
            DequeueResult::Refused { scenario, reasons } => {
                let mut o = format!("{scenario} を修正ループの順番待ちから外しませんでした（順番待ちは変えていません）:\n");
                for r in reasons {
                    o.push_str(&format!("  - {r}\n"));
                }
                o
            }
        }
    }
}

/// 中から呼ばれた印のある環境で、順番待ちを変えるのを断る理由。目印 `DAIHON_AGENT` だけなら断らない。
fn mark_refusal(what: &str) -> Option<String> {
    inside_refusal(what, std::env::var(INSIDE_RUN_ENV).ok().as_deref())
}

fn inside_refusal(what: &str, inside: Option<&str>) -> Option<String> {
    let mark = inside.map(str::trim).filter(|v| !v.is_empty())?;
    Some(format!(
        "{what}: 修正ループや Sakka の実行の中から呼ばれた所（環境変数 {INSIDE_RUN_ENV}={mark} が付いている）からは、修正ループの順番待ちを変えられません。\
         中から呼ばれたエージェントが自分で次の仕事を増やさないための決まりです。人か外から呼ぶエージェントが、{INSIDE_RUN_ENV} の無い端末で打ちます"
    ))
}

/// 「作る」として入れられない理由（入れられるなら空）。一覧に無いシナリオは呼ぶ前に除く。
pub fn build_refusals(project: &Project, scenario: &str) -> Vec<String> {
    let report = status_report(&project.script);
    let Some(v) = report.scenario(scenario) else {
        return vec![format!("シナリオ `{scenario}` は台本の一覧にありません")];
    };
    if v.status == Status::Declined {
        let why = v
            .reason
            .as_deref()
            .map(|r| format!("（理由: {r}）"))
            .unwrap_or_default();
        return vec![format!(
            "見送りのシナリオです{why}。作るなら、先に Sakka で見送りを外します"
        )];
    }
    let statuses: std::collections::BTreeMap<&str, Status> = report
        .scenarios
        .iter()
        .map(|s| (s.id.as_str(), s.status))
        .collect();
    let mut out = Vec::new();
    if v.status == Status::Undetailed {
        out.push("詳細（ステップとチェック）がありません。先に Sakka で詳細を書きます".to_string());
    }
    if !v.blocked_by.is_empty() {
        let deps: Vec<String> = v
            .blocked_by
            .iter()
            .map(|d| match d {
                Dependency::Scenario(id) => {
                    let st = statuses
                        .get(id.as_str())
                        .map(|s| s.label())
                        .unwrap_or("一覧に無い");
                    format!("{d}（まだ通っていない: {st}）")
                }
                Dependency::Spike(_) => format!("{d}（先行調査の結果が可・条件つき可でない）"),
            })
            .collect();
        out.push(format!("依存を満たしていません: {}", deps.join("、")));
    }
    for p in &v.personas {
        let a = daihon_core::approval_status(&project.script, p);
        if a != ApprovalStatus::Approved {
            out.push(format!(
                "使うペルソナ {p} が承認されていません（{}）。人が daihon approve persona {p} で承認してから入れます",
                a.label()
            ));
        }
    }
    if matches!(v.status, Status::Passed | Status::ReadyForManual) {
        out.push(format!("もう作り終わっています（{}）", v.status.label()));
    }
    out
}

/// 入れようとしたときの答え（入れる前）。`--enqueue` と `--enqueue --check` は同じこれで決める。
enum Decision {
    /// もう入っている・断る（答えはこれで決まり）。
    Settled(EnqueueResult),
    /// 入れられる（開いた台本つき）。
    Addable(Box<Project>),
}

fn decide(root: &Path, scenario: &str) -> Result<Decision, String> {
    if let Some(r) = mark_refusal("順番待ちに入れません") {
        return Ok(Decision::Settled(EnqueueResult::Refused {
            scenario: scenario.to_string(),
            reasons: vec![r],
        }));
    }
    let project = notice::open_project(root)?;
    // もう入っている（いま有効な）シナリオは、理由によらず 2 度入れない。
    if let Some(q) = daihon_core::fix_queue(&project.script)
        .into_iter()
        .find(|q| q.scenario == scenario)
    {
        return Ok(Decision::Settled(EnqueueResult::Already {
            scenario: scenario.to_string(),
            reason: q.reason,
            at: q.at,
        }));
    }
    let reasons = build_refusals(&project, scenario);
    if !reasons.is_empty() {
        return Ok(Decision::Settled(EnqueueResult::Refused {
            scenario: scenario.to_string(),
            reasons,
        }));
    }
    Ok(Decision::Addable(Box::new(project)))
}

/// `kantoku fix --enqueue <シナリオ> --check`。`--enqueue` と同じ規則で答え、順番待ちは作りも変えもしない。
pub fn check_enqueue(root: &Path, scenario: &str) -> Result<EnqueueResult, String> {
    Ok(match decide(root, scenario)? {
        Decision::Settled(r) => r,
        Decision::Addable(_) => EnqueueResult::WouldAdd {
            scenario: scenario.to_string(),
            reason: FixReason::Build,
        },
    })
}

/// `kantoku fix --enqueue <シナリオ>`。
pub fn enqueue(root: &Path, scenario: &str) -> Result<EnqueueResult, String> {
    let mut project = match decide(root, scenario)? {
        Decision::Settled(r) => return Ok(r),
        Decision::Addable(p) => p,
    };
    match project
        .enqueue_build(scenario, None)
        .map_err(|e| e.to_string())?
    {
        Enqueued::Added { scenario, at, .. } => Ok(EnqueueResult::Added {
            scenario,
            reason: FixReason::Build,
            at,
        }),
        Enqueued::Already { scenario, at, .. } => {
            let reason = daihon_core::fix_queue(&project.script)
                .into_iter()
                .find(|q| q.scenario == scenario)
                .map(|q| q.reason)
                .unwrap_or(FixReason::Build);
            Ok(EnqueueResult::Already {
                scenario,
                reason,
                at,
            })
        }
    }
}

/// `kantoku fix --dequeue <シナリオ>`。
pub fn dequeue(root: &Path, scenario: &str) -> Result<DequeueResult, String> {
    if let Some(r) = mark_refusal("順番待ちから外せません") {
        return Ok(DequeueResult::Refused {
            scenario: scenario.to_string(),
            reasons: vec![r],
        });
    }
    let mut project = notice::open_project(root)?;
    let Some(q) = daihon_core::fix_queue(&project.script)
        .into_iter()
        .find(|q| q.scenario == scenario)
    else {
        return Ok(DequeueResult::NotQueued {
            scenario: scenario.to_string(),
        });
    };
    project.dequeue_fix(scenario).map_err(|e| e.to_string())?;
    Ok(DequeueResult::Removed {
        scenario: scenario.to_string(),
        reason: q.reason,
        at: q.at,
    })
}

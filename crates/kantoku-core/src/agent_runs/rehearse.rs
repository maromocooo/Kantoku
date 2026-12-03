//! Yakusha の通し稽古（設計メモ 5.2、仕様 10.2・18.2・18.5・19.7）。
//!
//! Yakusha は Kantoku の見張り役のモード。ペルソナとして振る舞い、ユーザーの
//! 立場でシナリオの目的に辿り着けるかを試す。
//!
//! * **手順を見せない。** 渡すのは `daihon_core::yakusha_context`（ペルソナの
//!   ファイルと、シナリオの 1 行と `## 概要`）だけ。要件・ステップ・チェック・
//!   状態・`spec.md` は渡さない。プロンプトでも台本ディレクトリを読まない・書かない
//!   よう明記する。
//! * 条件: そのシナリオの auto のチェックが全部通っていること、ペルソナが承認済み
//!   であること（`force` で飛ばせる）。
//! * 結果は Kantoku が `add_rehearsal` で状態に書き、発見は `add_finding`
//!   （`from: yakusha`）で Sakka に渡す。Yakusha 自身は台本に書き込まない。
//!   Yakusha が台本ディレクトリを変えていたら、答えは使わない。
//!
//! 走らせる頃合いは `rehearsal_due`（auto が全部通り、通し稽古がない・古い）。
//! 見張りの後処理として自動で走らせる口（[`RehearseConfig`]）は既定で切ってある。

use std::path::Path;
use std::time::Duration;

use daihon_core::{
    approval_status, status_report, yakusha_context, ApprovalStatus, CheckStatus, Finding, FindingFrom, Outcome,
    Project, Rehearsal, Version,
};
use serde::{Deserialize, Serialize};

use super::{marker_value, marker_values, next_finding_id, one_line, run_failure, save_transcript, script_changes};
use crate::redact::RedactedWrites;
use crate::workers::{run_worker, WorkerRunner, WorkerTask};

pub const OUTCOME_MARKER: &str = "KANTOKU_REHEARSAL_OUTCOME:";
pub const SUMMARY_MARKER: &str = "KANTOKU_REHEARSAL_SUMMARY:";
pub const STUMBLE_MARKER: &str = "KANTOKU_REHEARSAL_STUMBLE:";
pub const FINDING_MARKER: &str = "KANTOKU_REHEARSAL_FINDING:";

/// Yakusha が置ける発見の種類（18.5 のうち Yakusha のもの）。
pub const YAKUSHA_KINDS: &[&str] = &["unreachable", "disconnected", "unneeded", "friction", "other"];

/// 見張りの後処理で通し稽古を走らせるかの設定（`<リポジトリ>/.kantoku/rehearse.json`）。
/// 【仮決め】既定は切る（`{"auto": false}`）。`kantoku watch --rehearse` でも入れられる。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RehearseConfig {
    pub auto: bool,
}

pub const CONFIG_FILE: &str = ".kantoku/rehearse.json";

impl RehearseConfig {
    pub fn load_for_root(root: &Path) -> Self {
        std::fs::read_to_string(root.join(CONFIG_FILE))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }
}

#[derive(Debug, Clone)]
pub struct RehearseOptions {
    pub scenario: String,
    /// 省くとシナリオの行の先頭のペルソナ（主なペルソナ）。
    pub persona: Option<String>,
    /// 条件（auto が全部通った・ペルソナが承認済み）を飛ばす。
    pub force: bool,
    pub timeout: Duration,
}

/// 条件を満たさないときの理由 1 つと、次に打つコマンド。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Unmet {
    pub reason: String,
    pub next: String,
}

/// 置いた発見。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FindingRef {
    pub id: String,
    pub kind: String,
    pub summary: String,
    /// リポジトリからの相対パス。
    pub path: String,
}

/// 記録した通し稽古。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RehearsalReport {
    pub scenario: String,
    pub persona: String,
    pub rehearsal: String,
    pub actor: String,
    pub outcome: Outcome,
    pub summary: String,
    pub stumbles: Vec<String>,
    pub findings: Vec<FindingRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transcript: Option<String>,
    /// 次に打つコマンド（発見ごとの `sakka consult --finding <id>` など）。
    pub next: Vec<String>,
    /// 補足（リポジトリのファイルを変えた、など）。
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum RehearseResult {
    /// 条件を満たさないので走らせなかった。
    Refused { scenario: String, unmet: Vec<Unmet> },
    Recorded(RehearsalReport),
}

/// Yakusha の答え。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub outcome: Outcome,
    pub summary: String,
    pub stumbles: Vec<String>,
    /// （kind、要約、直し方の案）。
    pub findings: Vec<(String, String, Option<String>)>,
}

/// 条件を確かめる。`Ok(ペルソナの id)` か、満たさない理由の並び。
pub fn preconditions(project: &Project, root: &Path, scenario: &str, persona: Option<&str>) -> Result<String, Vec<Unmet>> {
    let root_s = root.display();
    let mut unmet = Vec::new();
    let Some(entry) = project.script.scenario(scenario) else {
        return Err(vec![Unmet {
            reason: format!("シナリオ `{scenario}` は台本にありません"),
            next: "daihon status".into(),
        }]);
    };
    if entry.declined {
        return Err(vec![Unmet {
            reason: format!("`{scenario}` は見送りのシナリオです"),
            next: "sakka write".into(),
        }]);
    }
    let pid = match persona {
        Some(p) => p.to_string(),
        None => match entry.primary_persona() {
            Some(p) => p.to_string(),
            None => {
                return Err(vec![Unmet {
                    reason: format!("`{scenario}` の行にペルソナがありません"),
                    next: "sakka write".into(),
                }])
            }
        },
    };
    if !entry.personas.iter().any(|p| p == &pid) {
        return Err(vec![Unmet {
            reason: format!("ペルソナ `{pid}` は `{scenario}` の行にありません（{}）", entry.personas.join(", ")),
            next: format!("kantoku rehearse --root {root_s} {scenario}"),
        }]);
    }
    let report = status_report(&project.script);
    if let Some(view) = report.scenario(scenario) {
        let autos: Vec<_> =
            view.steps.iter().flat_map(|s| s.checks.iter()).filter(|c| c.mode.counts_as_auto()).collect();
        let passed = autos.iter().filter(|c| c.status == CheckStatus::Passed).count();
        if autos.is_empty() || passed < autos.len() {
            let failed: Vec<&str> =
                autos.iter().filter(|c| c.status == CheckStatus::Failed).map(|c| c.id.as_str()).collect();
            let reason = if autos.is_empty() {
                format!("`{scenario}` に auto のチェックがありません（詳細がまだないかもしれません）")
            } else if failed.is_empty() {
                format!("auto のチェックがまだ全部は通っていません（通った {passed} / {}）", autos.len())
            } else {
                format!(
                    "auto のチェックがまだ全部は通っていません（通った {passed} / {}。落ちている: {}）",
                    autos.len(),
                    failed.join(", ")
                )
            };
            let next = if failed.is_empty() {
                format!("kantoku watch --root {root_s} --once --scenario {scenario}")
            } else {
                format!("kantoku fix --root {root_s} --scenario {scenario}")
            };
            unmet.push(Unmet { reason, next });
        }
    }
    match approval_status(&project.script, &pid) {
        ApprovalStatus::Approved => {}
        st => unmet.push(Unmet {
            reason: format!("ペルソナ `{pid}` が{}です（承認されていないペルソナでは通し稽古をしない）", st.label()),
            next: format!("daihon approve persona {pid}"),
        }),
    }
    if unmet.is_empty() {
        Ok(pid)
    } else {
        Err(unmet)
    }
}

/// Yakusha に渡すプロンプト。中身は `yakusha_context` と決まった説明だけ
/// （要件・ステップ・チェック・状態・`spec.md` は入らない）。
pub fn build_prompt(project: &Project, root: &Path, scenario: &str, persona: &str) -> Result<String, String> {
    let ctx = yakusha_context(&project.script, scenario, Some(persona)).map_err(|e| e.to_string())?;
    let dir = project.script.dir.trim_end_matches('/');
    let kinds = YAKUSHA_KINDS.join("|");
    Ok(format!(
        "あなたは Kantoku の Yakusha（通し稽古の役者）です。下のペルソナになりきって、このリポジトリのプロダクトを\
         初めて使うユーザーとして「やりたいこと」に辿り着けるかを試してください。手順は渡しません。\n\n\
         {ctx}\n\
         # 試し方\n\
         - リポジトリ: {root}\n\
         - ユーザーが自然に見つけられる手がかりだけを使う（`--help`、README などの利用者向けの説明、コマンドの出力、エラーの案内）。\n\
         - 台本ディレクトリ `{dir}/` は読まない・書かない（中身は答えなので、見ると試しにならない）。`.kantoku/` も読まない。\n\
         - リポジトリのファイルを変えない。試すときは一時ディレクトリを使い、後片づけをする。\n\
         - ペルソナの「我慢できないこと」に当たったら、それも発見として書く。ペルソナに要らない機能だと感じたら、それも書く。\n\
         - 鍵・トークン・実在のホスト名・個人の情報を書かない。\n\
         {rules}\n\
         # 答え方（最後に、次の行で答える）\n\
         {OUTCOME_MARKER} reached|not_reached|aborted\n\
         {SUMMARY_MARKER} <何をして、どうなったかを 1〜2 行で>\n\
         {STUMBLE_MARKER} <つまずいた箇所を 1 行で>（あるだけ。なければ書かない）\n\
         {FINDING_MARKER} <{kinds}> | <1 行の要約> | <直し方の案（任意）>（あるだけ）\n\
         - unreachable = 手順を知らないと辿り着けない、disconnected = ほかのやりたいこととつながっていない、\
         unneeded = このペルソナには要らない、friction = 分かりにくい・遅い・不満。\n\
         - aborted は環境の問題などで試せなかったときだけ。\n",
        ctx = ctx.render_markdown(),
        root = root.display(),
        rules = super::REPORTING_RULES,
    ))
}

/// Yakusha の答えを読む。`OUTCOME` の行がなければ `None`。
pub fn parse_reply(stdout: &str) -> Option<Reply> {
    let outcome = match marker_value(stdout, OUTCOME_MARKER)?.to_ascii_lowercase().as_str() {
        "reached" => Outcome::Reached,
        "not_reached" | "not-reached" => Outcome::NotReached,
        "aborted" => Outcome::Aborted,
        _ => return None,
    };
    let findings = marker_values(stdout, FINDING_MARKER)
        .into_iter()
        .filter_map(|line| {
            let mut parts = line.splitn(3, '|').map(|p| p.trim().to_string());
            let kind_raw = parts.next().unwrap_or_default().to_ascii_lowercase();
            let summary = parts.next().unwrap_or_default();
            let suggestion = parts.next().filter(|s| !s.is_empty());
            let (kind, summary) = if summary.is_empty() {
                ("other".to_string(), kind_raw)
            } else if YAKUSHA_KINDS.contains(&kind_raw.as_str()) {
                (kind_raw, summary)
            } else {
                ("other".to_string(), summary)
            };
            (!summary.is_empty()).then_some((kind, summary, suggestion))
        })
        .collect();
    Some(Reply {
        outcome,
        summary: marker_value(stdout, SUMMARY_MARKER).unwrap_or_else(|| "（要約の行なし）".into()),
        stumbles: marker_values(stdout, STUMBLE_MARKER),
        findings,
    })
}

fn next_rehearsal_id(project: &Project, scenario: &str, today: &str) -> String {
    let used: Vec<String> = project
        .script
        .state
        .scenarios
        .get(scenario)
        .map(|s| s.rehearsals.iter().map(|r| r.id.clone()).collect())
        .unwrap_or_default();
    (1..)
        .map(|n| format!("rh-{today}-{n}"))
        .find(|id| !used.contains(id))
        .unwrap_or_else(|| format!("rh-{today}"))
}

/// 通し稽古を 1 回走らせ、結果を記録する。
///
/// Yakusha は、始めた時点の作業中のフォルダの写し（[`crate::watch::snapshot`]）で試す。
/// 最中に作業中のフォルダが変わってもよく、記録とやりとりは作業中のフォルダ（`root`）に書く。
pub fn rehearse(root: &Path, runner: &dyn WorkerRunner, opts: &RehearseOptions) -> Result<RehearseResult, String> {
    if Project::open(root).is_ok_and(|p| p.script.version == Version::V2) {
        let mut notes = Vec::new();
        let snapshot = crate::watch::snapshot::for_run(root, "rehearse", &mut |line| notes.push(line));
        let work = snapshot.as_ref().map(|s| s.path().to_path_buf()).unwrap_or_else(|| root.to_path_buf());
        let mut r = rehearse_in(root, &work, runner, opts)?;
        if let RehearseResult::Recorded(report) = &mut r {
            report.notes.extend(notes);
        }
        return Ok(r);
    }
    rehearse_in(root, root, runner, opts)
}

/// [`rehearse`] で、Yakusha が試す場所を `work`（作業中のフォルダ `root` の写し。
/// 写しを使わないときは `root`）に決めたもの。見張りは自分の写しを渡す。
/// 台本と記録は `root` から読み書きする。Yakusha が `work` で台本ディレクトリを変えたら、
/// 結果を使わない（その変更は `root` に持ち込まれない）。
pub fn rehearse_in(root: &Path, work: &Path, runner: &dyn WorkerRunner, opts: &RehearseOptions) -> Result<RehearseResult, String> {
    let mut project = Project::open(root).map_err(|e| format!("台本を開けません（{}）: {e}", root.display()))?;
    if project.script.version != Version::V2 {
        return Err("通し稽古は v2 の台本だけで使えます（daihon migrate）".into());
    }
    let persona = match preconditions(&project, root, &opts.scenario, opts.persona.as_deref()) {
        Ok(p) => p,
        Err(unmet) if !opts.force => return Ok(RehearseResult::Refused { scenario: opts.scenario.clone(), unmet }),
        Err(unmet) => {
            // --force: 条件は飛ばすが、シナリオとペルソナが成り立たないものは飛ばせない。
            match opts.persona.clone().or_else(|| {
                project.script.scenario(&opts.scenario).and_then(|e| e.primary_persona().map(str::to_string))
            }) {
                Some(p) if project.script.scenario(&opts.scenario).is_some_and(|e| !e.declined) => p,
                _ => return Ok(RehearseResult::Refused { scenario: opts.scenario.clone(), unmet }),
            }
        }
    };
    let prompt = build_prompt(&project, work, &opts.scenario, &persona)?;
    let result = run_worker(
        runner,
        &WorkerTask {
            worker: runner.kind(),
            prompt: prompt.clone(),
            workdir: work.to_path_buf(),
            timeout: opts.timeout,
            env: Vec::new(),
        },
    );
    if let Some(e) = run_failure("Yakusha", &result) {
        return Err(e);
    }
    let today = super::today_compact();
    let rid = next_rehearsal_id(&project, &opts.scenario, &today);
    let transcript = save_transcript(root, &format!("rehearsals/{}/{rid}.log", opts.scenario), &prompt, &result);
    let touched = script_changes(root, &result);
    if !touched.is_empty() {
        return Err(format!(
            "Yakusha が台本ディレクトリを変えたため、結果を使いません{}: {}",
            where_changed(root, work),
            touched.join(", ")
        ));
    }
    let reply = parse_reply(&result.stdout).ok_or_else(|| {
        format!(
            "Yakusha（{}）の答えに `{OUTCOME_MARKER}` の行がありません{}",
            runner.name(),
            transcript.as_deref().map(|t| format!("（やりとり: {t}）")).unwrap_or_default()
        )
    })?;
    let mut notes = Vec::new();
    let other_changes: Vec<String> = result.changed_files.iter().map(|f| f.path.clone()).collect();
    if !other_changes.is_empty() {
        notes.push(format!("Yakusha がリポジトリのファイルを変えました（戻していません）: {}", other_changes.join(", ")));
    }

    let actor = runner.name();
    let mut findings = Vec::new();
    for (kind, summary, suggestion) in &reply.findings {
        let id = next_finding_id(&project, &format!("f-{today}-{}", opts.scenario));
        let mut detail = format!("通し稽古 {rid}（{persona}）の発見。通し稽古の要約: {}", reply.summary);
        if !reply.stumbles.is_empty() {
            detail.push_str(&format!("\nつまずいた箇所: {}", reply.stumbles.join(" / ")));
        }
        let finding = Finding {
            daihon: 2,
            id: id.clone(),
            at: String::new(),
            from: FindingFrom::Yakusha,
            kind: kind.clone(),
            summary: one_line(summary, 200),
            detail: Some(detail),
            suggestion: suggestion.clone(),
            scenario: Some(opts.scenario.clone()),
            check: None,
            spike: None,
            persona: Some(persona.clone()),
            rehearsal: Some(rid.clone()),
            extra: Default::default(),
        };
        let path = project.add_finding_redacted(finding).map_err(|e| format!("発見を置けません: {e}"))?;
        findings.push(FindingRef { id, kind: kind.clone(), summary: summary.clone(), path });
    }
    let mut summary = one_line(&reply.summary, 300);
    if !reply.stumbles.is_empty() {
        summary.push_str(&format!("\nつまずいた箇所: {}", reply.stumbles.join(" / ")));
    }
    project
        .add_rehearsal_redacted(
            &opts.scenario,
            Rehearsal {
                id: rid.clone(),
                at: String::new(),
                persona: persona.clone(),
                actor: Some(actor.clone()),
                persona_hash: String::new(),
                purpose_hash: String::new(),
                outcome: reply.outcome,
                summary: summary.clone(),
                findings: findings.iter().map(|f| f.id.clone()).collect(),
                transcript: transcript.clone(),
                extra: Default::default(),
            },
        )
        .map_err(|e| format!("通し稽古を記録できません: {e}"))?;
    let next = findings.iter().map(|f| format!("sakka consult --finding {}", f.id)).collect();
    Ok(RehearseResult::Recorded(RehearsalReport {
        scenario: opts.scenario.clone(),
        persona,
        rehearsal: rid,
        actor,
        outcome: reply.outcome,
        summary: one_line(&reply.summary, 300),
        stumbles: reply.stumbles,
        findings,
        transcript,
        next,
        notes,
    }))
}

pub fn outcome_label(o: Outcome) -> &'static str {
    match o {
        Outcome::Reached => "辿り着けた",
        Outcome::NotReached => "辿り着けなかった",
        Outcome::Aborted => "中断（環境の問題など）",
    }
}

impl RehearsalReport {
    pub fn render_text(&self) -> String {
        let mut o = format!(
            "通し稽古 {}（{} / ペルソナ {} / {}）: {}\n  {}\n",
            self.rehearsal,
            self.scenario,
            self.persona,
            self.actor,
            outcome_label(self.outcome),
            self.summary
        );
        for s in &self.stumbles {
            o.push_str(&format!("  つまずき: {s}\n"));
        }
        for f in &self.findings {
            o.push_str(&format!("  発見 {}（{}）: {}\n", f.id, f.kind, f.summary));
        }
        for n in &self.notes {
            o.push_str(&format!("  注意: {n}\n"));
        }
        if let Some(t) = &self.transcript {
            o.push_str(&format!("  やりとり: {t}\n"));
        }
        for n in &self.next {
            o.push_str(&format!("  次: {n}\n"));
        }
        o
    }
}

/// 結果を使わなかった変更がどこにあるか（写しの中なら作業中のフォルダには持ち込んでいない）。
fn where_changed(root: &Path, work: &Path) -> &'static str {
    if root == work {
        "（作業中のフォルダの変更です。Kantoku は戻していません）"
    } else {
        "（写しの中の変更で、作業中のフォルダには持ち込んでいません）"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_reply_lines() {
        let r = parse_reply(
            "...\nKANTOKU_REHEARSAL_OUTCOME: not_reached\nKANTOKU_REHEARSAL_SUMMARY: 一覧が見つからない\n\
             KANTOKU_REHEARSAL_STUMBLE: --help に list がない\n\
             KANTOKU_REHEARSAL_FINDING: unreachable | list が --help にない | --help に載せる\n\
             KANTOKU_REHEARSAL_FINDING: weird | 何か\nKANTOKU_REHEARSAL_FINDING: ただの文\n",
        )
        .unwrap();
        assert_eq!(r.outcome, Outcome::NotReached);
        assert_eq!(r.stumbles, vec!["--help に list がない"]);
        assert_eq!(r.findings.len(), 3);
        assert_eq!(r.findings[0], ("unreachable".into(), "list が --help にない".into(), Some("--help に載せる".into())));
        assert_eq!(r.findings[1].0, "other");
        assert_eq!(r.findings[2], ("other".into(), "ただの文".into(), None));
        assert!(parse_reply("no markers").is_none());
    }
}

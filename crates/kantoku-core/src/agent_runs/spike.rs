//! 先行調査の実行（設計メモ 6.1、仕様 16・18.3）。
//!
//! 強いモデル（エージェント CLI）に、問い・合格条件・期限を渡して調べさせる。
//! できるだけ本物の条件で試し、試作は捨てずに小さく再現できる箱として
//! `prototypes/<spike-id>/`（仕様 16 章の推奨。台本ディレクトリには置かない）に残す。
//!
//! 結果は「可・条件つき可・不可」と根拠で `record_spike`（`by: model`）に記録する。
//! 不可・条件つき可なら発見（`kind: spike-result`、`from: spike`）を置き、試験用の
//! 出力先に知らせを 1 件出す（`sakka consult --spike <id>` の案内つき）。
//! 期限を過ぎて未決なら、走らせる前に「続ける・方式を変える・範囲を縮める」を
//! 決めるよう促して止まる（`force` で続行）。

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use daihon_core::state::CriterionResult;
use daihon_core::{status_report, By, Evidence, Finding, FindingFrom, Project, SpikeResultInput, SpikeStatus, SpikeVerdict, Version};
use serde::Serialize;

use super::{marker_value, marker_values, next_finding_id, one_line, run_failure, save_transcript, script_changes};
use crate::notice::{self, spikes, FileSink, Ledger, Notice, NoticeKind, SendOutcome};
use super::spike_commit::{self, SpikeCommit, SpikeWrites};
use crate::redact::RedactedWrites;
use crate::workers::{run_worker, WorkerRunner, WorkerTask};

pub const RESULT_MARKER: &str = "KANTOKU_SPIKE_RESULT:";
pub const CONDITIONS_MARKER: &str = "KANTOKU_SPIKE_CONDITIONS:";
pub const CRITERION_MARKER: &str = "KANTOKU_SPIKE_CRITERION:";
pub const EVIDENCE_MARKER: &str = "KANTOKU_SPIKE_EVIDENCE:";

/// 試作の箱の置き場所（リポジトリからの相対パス）。
pub fn box_dir(spike: &str) -> String {
    format!("prototypes/{spike}/")
}

#[derive(Debug, Clone)]
pub struct SpikeRunOptions {
    /// 省くと、先に片づけるべきもの（`notice::spikes::build` の `first`）の先頭。
    pub spike: Option<String>,
    /// 期限切れ・結果ありでも走らせる。
    pub force: bool,
    pub timeout: Duration,
}

/// 強いモデルの答え。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    /// `None` = 決められなかった（`undecided`）。
    pub result: Option<SpikeVerdict>,
    pub conditions: Option<String>,
    pub criteria: BTreeMap<String, CriterionResult>,
    pub evidence: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SpikeRunReport {
    pub spike: String,
    pub question: String,
    pub result: SpikeVerdict,
    pub result_label: String,
    pub actor: String,
    pub evidence: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conditions: Option<String>,
    pub criteria: BTreeMap<String, CriterionResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub r#box: Option<String>,
    /// `state/spikes/<id>.json`（リポジトリからの相対パス）。
    pub state_file: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finding: Option<String>,
    /// 知らせを出した先（不可・条件つき可のとき）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transcript: Option<String>,
    pub next: Vec<String>,
    pub notes: Vec<String>,
    /// 結果を記録したあとの commit（`.daihon.toml` の `[commit] spikes`。[`super::spike_commit`]）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<SpikeCommit>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum SpikeRunResult {
    /// 片づけるべき未決の先行調査がない。
    NothingToRun { message: String },
    /// 期限を過ぎて未決。続ける・方式を変える・範囲を縮めるを決めてから。
    Overdue { spike: String, deadline: Option<String>, prompt: String, choices: Vec<String> },
    /// もう結果がある（やり直すなら `force`）。
    AlreadyDecided { spike: String, result: String },
    /// 強いモデルが決められなかった（結果も発見も知らせも置いていない）。
    /// 試作の箱があれば作業中のフォルダに残し、人が箱を見て記録するコマンドを `next` に出す。
    Undecided(Box<SpikeUndecidedReport>),
    Recorded(Box<SpikeRunReport>),
}

/// 強いモデルが決められなかった回の報告（`--json` では `outcome: undecided` の中身）。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SpikeUndecidedReport {
    pub spike: String,
    pub evidence: String,
    pub transcript: Option<String>,
    /// 作業中のフォルダに残した試作の箱（`prototypes/<id>/`）。無ければ `null`。
    pub r#box: Option<String>,
    /// 人が箱を見て自分の端末で記録するコマンド（箱が無ければ空）。
    pub next: Vec<String>,
    pub notes: Vec<String>,
    /// 試作の箱だけの commit（`.daihon.toml` の `[commit] spikes`。箱を残したときだけ）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<SpikeCommit>,
}

impl SpikeUndecidedReport {
    pub fn render_text(&self) -> String {
        let mut o = format!(
            "先行調査 {}: 強いモデルは決められませんでした（結果は記録していません）\n  根拠: {}\n",
            self.spike, self.evidence
        );
        match &self.r#box {
            Some(b) => o.push_str(&format!("  試作の箱: {b}（作業中のフォルダに残しました。箱を見て、自分で結果を記録してください）\n")),
            None => o.push_str("  試作の箱はありません（強いモデルは箱を作りませんでした）\n"),
        }
        for n in &self.notes {
            o.push_str(&format!("  注意: {n}\n"));
        }
        if let Some(t) = &self.transcript {
            o.push_str(&format!("  やりとり: {t}\n"));
        }
        for n in &self.next {
            o.push_str(&format!("  次（箱を見た人が自分の端末で）: {n}\n"));
        }
        if let Some(c) = &self.commit {
            o.push_str(&c.render_text_box_only());
        }
        o
    }
}

/// 人が箱を見て自分の端末で先行調査の結果を記録するコマンド。
pub fn human_record_command(spike: &str, box_rel: &str) -> String {
    format!("daihon check spike {spike} --go|--conditional <条件>|--no-go --reason <根拠> --box {box_rel}")
}

/// 強いモデルに渡すプロンプト。
pub fn build_prompt(project: &Project, root: &Path, spike: &str) -> Result<String, String> {
    let def = project.script.spike(spike).ok_or_else(|| format!("先行調査 `{spike}` は台本にありません"))?;
    let criteria: String = def.criteria.iter().map(|(id, text, _)| format!("- {id}: {text}\n")).collect();
    let section = |name: &str| {
        def.sections
            .get(name)
            .map(|t| t.trim())
            .filter(|t| !t.is_empty())
            .map(|t| format!("\n## {name}\n{t}\n"))
            .unwrap_or_default()
    };
    let dir = project.script.dir.trim_end_matches('/');
    let ids: Vec<&str> = def.criteria.iter().map(|c| c.0.as_str()).collect();
    Ok(format!(
        "あなたは Kantoku の先行調査の担当です。リスクのある箇所が実装できるかを、着手の前に確かめます。\n\n\
         リポジトリ: {root}\n\
         先行調査: {spike}（期限 {deadline}）\n\n\
         ## 問い\n{question}\n\n\
         ## 合格条件\n{criteria}{bg}{how}{nogo}\n\
         # 進め方\n\
         - できるだけ本物の条件（実機・実アプリ・実際の権限）で試す。試せなかった合格条件は untested にする。\n\
         - 試作は捨てず、小さく再現できる箱として `{boxd}` に残す（再現の手順を README.md に書く）。\n\
         - 台本ディレクトリ `{dir}/` は読むだけにし、書かない。`{boxd}` の外のリポジトリのファイルを変えない。\n\
         - 自分で結果を記録しない（記録するのは Kantoku）。鍵・トークン・実在のホスト名・個人の情報を書かない。\n\
         - 期限を過ぎそうなら、分かったところまでで答える。\n\
         {rules}\n\
         # 答え方（最後に、次の行で答える）\n\
         {RESULT_MARKER} go|conditional|no_go|undecided\n\
         {CONDITIONS_MARKER} <conditional のとき、どんな条件なら可か>\n\
         {CRITERION_MARKER} <{ids}> met|unmet|untested（合格条件ごとに 1 行）\n\
         {EVIDENCE_MARKER} <根拠を 1〜2 行で（何で試し、何が起きたか）>\n",
        root = root.display(),
        deadline = def.deadline.as_deref().unwrap_or("なし"),
        question = def.question,
        bg = section("背景"),
        how = section("試し方"),
        nogo = section("不可のとき"),
        boxd = box_dir(spike),
        ids = ids.join("|"),
        rules = super::REPORTING_RULES,
    ))
}

pub fn parse_reply(stdout: &str) -> Option<Reply> {
    let result = match marker_value(stdout, RESULT_MARKER)?.to_ascii_lowercase().replace('-', "_").as_str() {
        "go" => Some(SpikeVerdict::Go),
        "conditional" => Some(SpikeVerdict::Conditional),
        "no_go" | "nogo" => Some(SpikeVerdict::NoGo),
        "undecided" => None,
        _ => return None,
    };
    let mut criteria = BTreeMap::new();
    for line in marker_values(stdout, CRITERION_MARKER) {
        let mut it = line.split_whitespace();
        let (Some(id), Some(v)) = (it.next(), it.next()) else { continue };
        let id = id.trim_end_matches(':').to_string();
        let v = match v.to_ascii_lowercase().as_str() {
            "met" => CriterionResult::Met,
            "unmet" => CriterionResult::Unmet,
            "untested" => CriterionResult::Untested,
            _ => continue,
        };
        criteria.insert(id, v);
    }
    Some(Reply {
        result,
        conditions: marker_value(stdout, CONDITIONS_MARKER),
        criteria,
        evidence: marker_value(stdout, EVIDENCE_MARKER),
    })
}

/// どれを走らせるか（`Err` は理由つきの「走らせない」）。
fn choose(project: &Project, opts: &SpikeRunOptions) -> Result<String, SpikeRunResult> {
    if let Some(id) = &opts.spike {
        return Ok(id.clone());
    }
    let list = spikes::build(project);
    match list.first.first() {
        Some(id) => Ok(id.clone()),
        None => Err(SpikeRunResult::NothingToRun {
            message: "先に片づけるべき未決の先行調査はありません（kantoku spike list で一覧）".into(),
        }),
    }
}

/// 走らせる前に確かめる条件（強いモデルを用意する前に呼ぶ）: どれを走らせるか、
/// もう結果があるか、期限を過ぎて未決か。`Ok(Ok(id))` なら走らせてよい。
/// `Ok(Err(r))` は理由つきの「走らせない」。`rehearse::preconditions` と同じく、
/// 強いモデルがあるかどうかより先に確かめる。
pub fn precheck(root: &Path, opts: &SpikeRunOptions) -> Result<Result<String, SpikeRunResult>, String> {
    let project = notice::open_project(root)?;
    precheck_project(&project, root, opts)
}

fn precheck_project(project: &Project, root: &Path, opts: &SpikeRunOptions) -> Result<Result<String, SpikeRunResult>, String> {
    if project.script.version != Version::V2 {
        return Err("先行調査は v2 の台本だけで使えます（daihon migrate）".into());
    }
    let spike = match choose(project, opts) {
        Ok(id) => id,
        Err(r) => return Ok(Err(r)),
    };
    if project.script.spike(&spike).is_none() {
        return Err(format!("先行調査 `{spike}` は台本にありません"));
    }
    let report = status_report(&project.script);
    if let Some(v) = report.spikes.iter().find(|s| s.id == spike) {
        if v.status != SpikeStatus::Open && !opts.force {
            return Ok(Err(SpikeRunResult::AlreadyDecided { spike, result: v.status.label().to_string() }));
        }
        if v.overdue && !opts.force {
            return Ok(Err(SpikeRunResult::Overdue {
                prompt: spikes::overdue_prompt(&spike, v.deadline.as_deref()),
                deadline: v.deadline.clone(),
                choices: vec![
                    format!("続ける: kantoku spike run --root {} {spike} --force", root.display()),
                    format!("方式を変える・範囲を縮める: sakka consult --spike {spike}（台本の先行調査を直してから走らせる）"),
                ],
                spike,
            }));
        }
    }
    Ok(Ok(spike))
}

/// 先行調査を 1 本走らせ、結果を記録する。
///
/// 強いモデルは、始めた時点の作業中のフォルダの写し（[`crate::watch::snapshot`]）で試す。
/// 最中に作業中のフォルダが変わってもよい。結果と試作の箱（`prototypes/<id>/`）は
/// 作業中のフォルダ（`root`）に書く。強いモデルが写しで台本ディレクトリを変えたら、
/// 結果を使わない（その変更も試作の箱も `root` に持ち込まれない）。
pub fn run_spike(root: &Path, runner: &dyn WorkerRunner, opts: &SpikeRunOptions) -> Result<SpikeRunResult, String> {
    let mut project = notice::open_project(root)?;
    let spike = match precheck_project(&project, root, opts)? {
        Ok(id) => id,
        Err(r) => return Ok(r),
    };
    let mut snapshot_notes = Vec::new();
    let snapshot = crate::watch::snapshot::for_run(root, "spike", &mut |line| snapshot_notes.push(line));
    let work: &Path = snapshot.as_ref().map(|s| s.path()).unwrap_or(root);
    let def = project.script.spike(&spike).cloned().ok_or_else(|| format!("先行調査 `{spike}` は台本にありません"))?;
    let report = status_report(&project.script);
    let view = report.spikes.iter().find(|s| s.id == spike).cloned();
    let prompt = build_prompt(&project, work, &spike)?;
    let result = run_worker(
        runner,
        &WorkerTask { worker: runner.kind(), prompt: prompt.clone(), workdir: work.to_path_buf(), timeout: opts.timeout, env: Vec::new() },
    );
    if let Some(e) = run_failure("先行調査の強いモデル", &result) {
        return Err(e);
    }
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
    let transcript = save_transcript(root, &format!("spikes/{spike}/{stamp}.log"), &prompt, &result);
    let touched = script_changes(root, &result);
    if !touched.is_empty() {
        return Err(format!(
            "強いモデルが台本ディレクトリを変えたため、結果を使いません{}: {}",
            where_changed(root, work),
            touched.join(", ")
        ));
    }
    let reply = parse_reply(&result.stdout).ok_or_else(|| {
        format!(
            "強いモデル（{}）の答えに `{RESULT_MARKER}` の行がありません{}",
            runner.name(),
            transcript.as_deref().map(|t| format!("（やりとり: {t}）")).unwrap_or_default()
        )
    })?;
    let evidence = reply.evidence.clone().unwrap_or_default();
    let box_rel = box_dir(&spike);
    // 試作の箱の外で変わったファイル（作業中のフォルダには持ち込まない）。
    let outside: Vec<String> = result
        .changed_files
        .iter()
        .map(|f| f.path.clone())
        .filter(|p| !p.starts_with(&box_rel))
        .collect();
    let outside_note =
        (!outside.is_empty()).then(|| format!("試作の箱の外のファイルが変わりました（戻していません）: {}", outside.join(", ")));
    let Some(verdict) = reply.result else {
        // 決められなかった回も、強いモデルが作った試作の箱は作業中のフォルダに残す（結果は記録しない）。
        let made_box = work.join(&box_rel).is_dir();
        if made_box && work != root {
            crate::watch::snapshot::copy_back(&work.join(&box_rel), &root.join(&box_rel))
                .map_err(|e| format!("試作の箱を作業中のフォルダに書き戻せません: {e}"))?;
        }
        let mut notes = snapshot_notes;
        notes.extend(outside_note);
        let (next, commit) = if made_box {
            let commit = spike_commit::commit_spike(
                root,
                &SpikeWrites::undecided_box(&spike, &box_rel),
            );
            (vec![human_record_command(&spike, &box_rel)], Some(commit))
        } else {
            (Vec::new(), None)
        };
        return Ok(SpikeRunResult::Undecided(Box::new(SpikeUndecidedReport {
            spike,
            evidence: if evidence.trim().is_empty() { "（根拠の行なし）".into() } else { evidence },
            transcript,
            r#box: made_box.then_some(box_rel),
            next,
            notes,
            commit,
        })));
    };
    if evidence.trim().is_empty() {
        return Err(format!("強いモデルの答えに根拠（`{EVIDENCE_MARKER}`）がないため、記録しません"));
    }
    let mut notes = snapshot_notes;
    if work != root && work.join(&box_rel).is_dir() {
        // 試作の箱は、写しから作業中のフォルダへ書き戻す。
        crate::watch::snapshot::copy_back(&work.join(&box_rel), &root.join(&box_rel))
            .map_err(|e| format!("試作の箱を作業中のフォルダに書き戻せません: {e}"))?;
    }
    let mut criteria = reply.criteria.clone();
    let unknown: Vec<String> = criteria.keys().filter(|k| !def.criteria.iter().any(|c| &c.0 == *k)).cloned().collect();
    for k in &unknown {
        criteria.remove(k);
    }
    if !unknown.is_empty() {
        notes.push(format!("定義にない合格条件の答えは捨てました: {}", unknown.join(", ")));
    }
    notes.extend(outside_note);
    let has_box = root.join(&box_rel).is_dir();
    let actor = runner.name();
    project
        .record_spike_redacted(
            &spike,
            SpikeResultInput {
                result: verdict,
                by: By::Model,
                actor: Some(actor.clone()),
                at: None,
                conditions: reply.conditions.clone().filter(|_| verdict == SpikeVerdict::Conditional),
                criteria: criteria.clone(),
                evidence: Evidence { summary: Some(evidence.clone()), ..Default::default() },
                r#box: has_box.then(|| box_rel.clone()),
            },
        )
        .map_err(|e| format!("先行調査の結果を記録できません: {e}"))?;
    let state_file = format!("{}/spikes/{spike}.json", project.script.state_dir());

    let mut finding = None;
    let mut notice_at = None;
    let mut next = Vec::new();
    if matches!(verdict, SpikeVerdict::NoGo | SpikeVerdict::Conditional) {
        let id = next_finding_id(&project, &format!("f-{}-{spike}", super::today_compact()));
        let unmet: Vec<String> = criteria
            .iter()
            .filter(|(_, v)| **v == CriterionResult::Unmet)
            .map(|(k, _)| k.clone())
            .collect();
        let mut detail = format!("問い: {}\n結果: {}\n根拠: {evidence}", def.question, verdict.label());
        if let Some(c) = reply.conditions.as_deref().filter(|_| verdict == SpikeVerdict::Conditional) {
            detail.push_str(&format!("\n条件: {c}"));
        }
        if !unmet.is_empty() {
            detail.push_str(&format!("\n満たさなかった合格条件: {}", unmet.join(", ")));
        }
        if has_box {
            detail.push_str(&format!("\n試作の箱: {box_rel}"));
        }
        let suggestion = def.sections.get("不可のとき").map(|t| t.trim().replace('\n', " / ")).filter(|t| !t.is_empty());
        project
            .add_finding_redacted(Finding {
                daihon: 2,
                id: id.clone(),
                at: String::new(),
                from: FindingFrom::Spike,
                kind: "spike-result".into(),
                summary: format!("先行調査 {spike} は{}: {}", verdict.label(), one_line(&evidence, 160)),
                detail: Some(detail.clone()),
                suggestion,
                scenario: None,
                check: None,
                spike: Some(spike.clone()),
                persona: None,
                rehearsal: None,
                extra: Default::default(),
            })
            .map_err(|e| format!("発見を置けません: {e}"))?;
        let waiting = view.as_ref().map(|v| v.scenarios.join("、")).unwrap_or_default();
        let body = format!(
            "■ 先行調査: {spike}\n  問い: {}\n  結果: {}（{actor}）\n\n■ 根拠\n  {}\n{}{}\n■ 待っているシナリオ\n  {}\n\n相談: sakka consult --spike {spike}（発見 {id}）\n",
            def.question,
            verdict.label(),
            one_line(&evidence, 300),
            reply
                .conditions
                .as_deref()
                .filter(|_| verdict == SpikeVerdict::Conditional)
                .map(|c| format!("\n■ 条件\n  {c}\n"))
                .unwrap_or_default(),
            if has_box { format!("\n■ 試作の箱\n  {box_rel}\n") } else { String::new() },
            if waiting.is_empty() { "（なし）".to_string() } else { waiting },
        );
        let n = Notice::new(
            NoticeKind::SpikeResult,
            format!("spike-result:{spike}"),
            format!("先行調査 {spike} は{}", verdict.label()),
            body,
        )
        .with_fingerprint(notice::fingerprint(&["spike-result", &spike, &def.def_hash, verdict.label()]))
        .with_data(serde_json::json!({ "spike": spike, "result": verdict, "finding": id }));
        let mut ledger = Ledger::load_for_root(root);
        match notice::send_once(&FileSink::for_root(root), &mut ledger, &n)? {
            SendOutcome::Sent(r) => notice_at = Some(r.location),
            SendOutcome::AlreadySent { at } => notes.push(format!("同じ結果は {at} に知らせ済みです")),
        }
        next.push(format!("sakka consult --spike {spike}"));
        finding = Some(id);
    } else {
        // 土台になる項目は、動いた時点で 1 回だけ実機で確かめる（設計メモ 5.3）。
        let after = status_report(&project.script);
        let foundation: Vec<String> = view
            .as_ref()
            .map(|v| v.scenarios.clone())
            .unwrap_or_default()
            .iter()
            .filter(|sid| after.scenario(sid).is_some_and(|s| !s.foundation_pending.is_empty()))
            .cloned()
            .collect();
        if !foundation.is_empty() {
            next.push(format!(
                "kantoku manual --root {}（土台の確認が要るシナリオ: {}）",
                root.display(),
                foundation.join("、")
            ));
        }
    }
    // 設定で有効なら、Kantoku が書いたもの（結果・発見・試作の箱）だけをその場で commit する。
    let result_value = serde_json::to_value(verdict).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
    let commit = spike_commit::commit_spike(
        root,
        &SpikeWrites {
            spike: spike.clone(),
            result: result_value,
            state_file: state_file.clone(),
            finding_file: finding.as_ref().map(|id| format!("{}/findings/{id}.json", project.script.state_dir())),
            box_dir: box_rel.clone(),
        },
    );
    Ok(SpikeRunResult::Recorded(Box::new(SpikeRunReport {
        spike,
        question: def.question.clone(),
        result: verdict,
        result_label: verdict.label().to_string(),
        actor,
        evidence,
        conditions: reply.conditions.filter(|_| verdict == SpikeVerdict::Conditional),
        criteria,
        r#box: has_box.then_some(box_rel),
        state_file,
        finding,
        notice: notice_at,
        transcript,
        next,
        notes,
        commit: Some(commit),
    })))
}

impl SpikeRunReport {
    pub fn render_text(&self) -> String {
        let mut o = format!(
            "先行調査 {}: {}（{}）\n  問い: {}\n  根拠: {}\n",
            self.spike, self.result_label, self.actor, self.question, self.evidence
        );
        if let Some(c) = &self.conditions {
            o.push_str(&format!("  条件: {c}\n"));
        }
        if !self.criteria.is_empty() {
            let parts: Vec<String> = self
                .criteria
                .iter()
                .map(|(k, v)| {
                    let l = match v {
                        CriterionResult::Met => "満たした",
                        CriterionResult::Unmet => "満たさない",
                        CriterionResult::Untested => "試していない",
                    };
                    format!("{k} {l}")
                })
                .collect();
            o.push_str(&format!("  合格条件: {}\n", parts.join("・")));
        }
        if let Some(b) = &self.r#box {
            o.push_str(&format!("  試作の箱: {b}\n"));
        }
        o.push_str(&format!("  記録: {}\n", self.state_file));
        if let Some(f) = &self.finding {
            o.push_str(&format!("  発見: {f}\n"));
        }
        if let Some(n) = &self.notice {
            o.push_str(&format!("  知らせ: {n}\n"));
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
        if let Some(c) = &self.commit {
            o.push_str(&c.render_text());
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
    fn parses_spike_reply() {
        let r = parse_reply(
            "KANTOKU_SPIKE_RESULT: no-go\nKANTOKU_SPIKE_CRITERION: p1 unmet\nKANTOKU_SPIKE_CRITERION: p2: met\n\
             KANTOKU_SPIKE_CRITERION: p3 maybe\nKANTOKU_SPIKE_EVIDENCE: 届かなかった\n",
        )
        .unwrap();
        assert_eq!(r.result, Some(SpikeVerdict::NoGo));
        assert_eq!(r.criteria.len(), 2);
        assert_eq!(r.criteria["p2"], CriterionResult::Met);
        assert_eq!(r.evidence.as_deref(), Some("届かなかった"));
        assert_eq!(parse_reply("KANTOKU_SPIKE_RESULT: undecided").unwrap().result, None);
        assert!(parse_reply("nothing").is_none());
    }
}

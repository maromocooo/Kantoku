//! `kantoku rehearse` / `kantoku spike run` / `kantoku fix` — the flows that
//! run an agent (design memo 5.2, 6.1, 6.2). The agents come from
//! [`crate::CliDeps::agent`] (agent CLIs by default; tests inject mocks), the
//! watch of `fix` from [`crate::CliDeps::runner`].
//!
//! ```text
//! kantoku rehearse --root REPO SCENARIO [--persona ID] [--force] [--json]
//! kantoku spike run --root REPO [SPIKE] [--force] [--json]
//! kantoku fix --root REPO [--scenario ID] [--dry-run] [--yes] [--max-retries N] [--worker KIND] [--no-model] [--json]
//! kantoku fix --root REPO --queue [--json]
//! kantoku fix --root REPO --enqueue SCENARIO [--check] [--json]
//! kantoku fix --root REPO --dequeue SCENARIO [--json]
//! ```

use std::io::Write;
use std::path::PathBuf;

use clap::Args;
use kantoku_core::agent_runs::fix::{self, FixOptions, FixOutcome};
use kantoku_core::confine;
use kantoku_core::agent_runs::fix_request;
use kantoku_core::agent_runs::recheck::{self, Baseline, MergeReport};
use kantoku_core::agent_runs::rehearse::{self, RehearseOptions, RehearseResult};
use kantoku_core::agent_runs::review_hints;
use kantoku_core::agent_runs::spike::{self, SpikeRunOptions, SpikeRunResult};
use kantoku_core::notice::stuck::RaiseOutcome;
use kantoku_core::settings::WorkerSettings;
use kantoku_core::watch::host::agent_timeout;
use kantoku_core::workers::{parse_agent_choice, AgentChoice, WorkerKind};

use crate::extra::{check_root, print_json, CmdResult, Failure};
use crate::{AgentRole, CliDeps, RunnerConfig, EXIT_FAILED, EXIT_OK, EXIT_REFUSED};

/// Environment variable choosing the developer agent of `kantoku fix`
/// (`claude` (default) | `codex` | `agy` | `none` | `cmd:<command line>`). `--worker` wins.
pub const WORKER_ENV: &str = "KANTOKU_WORKER";

#[derive(Debug, Args)]
pub(crate) struct RehearseArgs {
    /// Repository holding the Daihon v2 script.
    #[arg(long, value_name = "DIR", default_value = ".")]
    root: PathBuf,
    /// Scenario to rehearse.
    #[arg(value_name = "SCENARIO")]
    scenario: String,
    /// Persona to play (default: the first persona on the scenario's line).
    #[arg(long, value_name = "ID")]
    persona: Option<String>,
    /// Rehearse even if the auto checks have not all passed or the persona is not approved.
    #[arg(long)]
    force: bool,
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
pub(crate) struct SpikeRunArgs {
    #[arg(long, value_name = "DIR", default_value = ".")]
    root: PathBuf,
    /// Spike to run (default: the first one to settle, as in `kantoku spike list`).
    #[arg(value_name = "SPIKE")]
    spike: Option<String>,
    /// Run even if the spike is overdue or already has a result.
    #[arg(long)]
    force: bool,
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
pub(crate) struct FixArgs {
    #[arg(long, value_name = "DIR", default_value = ".")]
    root: PathBuf,
    /// Scenario to fix (default: the oldest scenario in the fix queue, else the first scenario with a failing auto check).
    #[arg(long, value_name = "ID")]
    scenario: Option<String>,
    /// Show the fix queue (each entry with why it is there: to build, or already failing before a fix loop) and stop.
    #[arg(long, conflicts_with_all = ["scenario", "dry_run", "yes", "worker", "no_model", "enqueue", "dequeue"])]
    queue: bool,
    /// Put a scenario on the fix queue as one to build (reason: build) and stop. Refused when it has no
    /// detail, unmet dependencies or an unapproved persona, is declined or already done, or when
    /// GEKIDAN_INSIDE_RUN is set (an agent started inside a fix loop or Sakka cannot add work for itself); DAIHON_AGENT alone is accepted.
    #[arg(long, value_name = "ID", conflicts_with_all = ["scenario", "dry_run", "yes", "worker", "no_model", "dequeue"])]
    enqueue: Option<String>,
    /// Take a scenario off the fix queue (whatever the reason) and stop. Refused when GEKIDAN_INSIDE_RUN is set; DAIHON_AGENT alone is accepted.
    #[arg(long, value_name = "ID", conflicts_with_all = ["scenario", "dry_run", "yes", "worker", "no_model"])]
    dequeue: Option<String>,
    /// With --enqueue: only tell whether the scenario could be put on the fix queue, by the same rules,
    /// without touching the queue (outcome would_add, already or refused; same exit codes as --enqueue).
    #[arg(long, requires = "enqueue")]
    check: bool,
    /// File the task under <ROOT>/.kantoku/tasks/ and stop.
    #[arg(long)]
    dry_run: bool,
    /// Do not ask before handing the task to the developer agent.
    #[arg(long)]
    yes: bool,
    /// How many times the developer agent may try.
    #[arg(long, value_name = "N", default_value_t = fix::DEFAULT_MAX_RETRIES)]
    max_retries: u32,
    /// Developer agent: claude, codex, agy or cmd:<command line> (default: $KANTOKU_WORKER, else claude).
    #[arg(long, value_name = "KIND")]
    worker: Option<String>,
    /// Re-verify with scripts only (no judge model, no strong model).
    #[arg(long)]
    no_model: bool,
    /// Give the verdict again for the run whose `kantoku fix --json` output is FILE, without calling the
    /// developer agent (used by the daemon after rebuilding a stale tool). Needs --scenario.
    #[arg(long, value_name = "FILE", requires = "scenario", conflicts_with_all = ["queue", "enqueue", "dequeue", "dry_run"])]
    rejudge: Option<PathBuf>,
    #[arg(long)]
    json: bool,
}

fn timeout() -> std::time::Duration {
    agent_timeout(&WorkerSettings::default())
}

fn progress(line: &str) {
    eprintln!("  │ {line}");
}

// ---------------------------------------------------------------------------
// kantoku rehearse
// ---------------------------------------------------------------------------

pub(crate) fn run_rehearse(a: &RehearseArgs, deps: &CliDeps, out: &mut dyn Write, _err: &mut dyn Write) -> CmdResult {
    let root = check_root(&a.root)?;
    let opts = RehearseOptions { scenario: a.scenario.clone(), persona: a.persona.clone(), force: a.force, timeout: timeout() };
    // 条件を先に確かめる（満たさなければモデルを用意せずに断る）。
    if !a.force {
        let project = kantoku_core::notice::open_project(&root)?;
        if let Err(unmet) = rehearse::preconditions(&project, &root, &a.scenario, a.persona.as_deref()) {
            return Ok(print_rehearse(&RehearseResult::Refused { scenario: a.scenario.clone(), unmet }, a.json, out));
        }
    }
    let yakusha = deps.agent(AgentRole::Strong).map_err(Failure::Failed)?;
    let r = rehearse::rehearse(&root, yakusha.as_ref(), &opts)?;
    Ok(print_rehearse(&r, a.json, out))
}

fn print_rehearse(r: &RehearseResult, json: bool, out: &mut dyn Write) -> i32 {
    if json {
        print_json(out, &serde_json::to_value(r).unwrap_or_default());
    } else {
        match r {
            RehearseResult::Refused { scenario, unmet } => {
                let _ = writeln!(out, "通し稽古をしません（{scenario}）:");
                for u in unmet {
                    let _ = writeln!(out, "  - {}\n    次: {}", u.reason, u.next);
                }
                let _ = writeln!(out, "  （条件を飛ばすなら --force）");
            }
            RehearseResult::Recorded(rep) => {
                let _ = write!(out, "{}", rep.render_text());
            }
        }
    }
    match r {
        RehearseResult::Refused { .. } => EXIT_REFUSED,
        RehearseResult::Recorded(_) => EXIT_OK,
    }
}

// ---------------------------------------------------------------------------
// kantoku spike run
// ---------------------------------------------------------------------------

pub(crate) fn run_spike(a: &SpikeRunArgs, deps: &CliDeps, out: &mut dyn Write, err: &mut dyn Write) -> CmdResult {
    let root = check_root(&a.root)?;
    let opts = SpikeRunOptions { spike: a.spike.clone(), force: a.force, timeout: timeout() };
    // 条件（期限切れ・結果あり・走らせるものがない）を先に確かめ、
    // 満たさなければ強いモデルを用意せずに止まる（rehearse と同じ）。
    let mut confine_report: Option<confine::Report> = None;
    let r = match spike::precheck(&root, &opts)? {
        Err(refused) => refused,
        Ok(_) => {
            // 閉じ込めの設定（`[confine]`）が読めなければ、強いモデルを起こさずに終わる。
            let config = confine::load(&root).map_err(Failure::Failed)?;
            let runner = deps.agent(AgentRole::Strong).map_err(Failure::Failed)?;
            let prepared = confine::prepare(&config, runner, &[]).map_err(Failure::Failed)?;
            let ran = spike::run_spike(&root, prepared.runner.as_ref(), &opts);
            // 試しの呼び出しの結果（`confine.probe`）を入れる。
            confine_report = Some(prepared.report_now());
            match ran {
                Ok(r) => r,
                // 動かしたあとで失敗したときも、--json には閉じ込めの形を出す（理由は今までどおり標準エラーに）。
                Err(e) if a.json => {
                    let _ = writeln!(err, "kantoku: {e}");
                    print_json(
                        out,
                        &serde_json::json!({ "outcome": "failed", "error": e, "confine": prepared.report_now() }),
                    );
                    return Ok(EXIT_FAILED);
                }
                Err(e) => {
                    if let Some(line) = prepared.report_now().closing_line() {
                        let _ = writeln!(out, "{line}");
                    }
                    return Err(Failure::Failed(e));
                }
            }
        }
    };
    if a.json {
        let mut v = serde_json::to_value(&r).unwrap_or_default();
        if let (Some(c), Some(obj)) = (&confine_report, v.as_object_mut()) {
            obj.insert("confine".into(), serde_json::to_value(c).unwrap_or_default());
        }
        print_json(out, &v);
    } else {
        match &r {
            SpikeRunResult::NothingToRun { message } => {
                let _ = writeln!(out, "{message}");
            }
            SpikeRunResult::Overdue { spike, prompt, choices, .. } => {
                let _ = writeln!(out, "先行調査 {spike} は走らせていません。{prompt}");
                for c in choices {
                    let _ = writeln!(out, "  - {c}");
                }
            }
            SpikeRunResult::AlreadyDecided { spike, result } => {
                let _ = writeln!(out, "先行調査 {spike} にはもう結果があります（{result}）。やり直すなら --force");
            }
            SpikeRunResult::Undecided(rep) => {
                let _ = write!(out, "{}", rep.render_text());
            }
            SpikeRunResult::Recorded(rep) => {
                let _ = write!(out, "{}", rep.render_text());
            }
        }
        if let Some(line) = confine_report.as_ref().and_then(|c| c.closing_line()) {
            let _ = writeln!(out, "{line}");
        }
    }
    Ok(match r {
        SpikeRunResult::Overdue { .. } | SpikeRunResult::AlreadyDecided { .. } => EXIT_REFUSED,
        // 決められなかった回は、試作の箱を残したときだけ 0（人が箱を見て記録する）。
        SpikeRunResult::Undecided(rep) if rep.r#box.is_some() => EXIT_OK,
        SpikeRunResult::Undecided(_) => EXIT_FAILED,
        SpikeRunResult::NothingToRun { .. } | SpikeRunResult::Recorded(_) => EXIT_OK,
    })
}

// ---------------------------------------------------------------------------
// kantoku fix
// ---------------------------------------------------------------------------

fn developer_role(a: &FixArgs) -> Result<AgentRole, Failure> {
    let raw = a
        .worker
        .clone()
        .or_else(|| std::env::var(WORKER_ENV).ok())
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "claude".into());
    match parse_agent_choice(&raw) {
        Ok(Some(AgentChoice::Cli(kind))) => Ok(AgentRole::Developer(kind)),
        Ok(Some(AgentChoice::Command(line))) => Ok(AgentRole::DeveloperCommand(line)),
        Ok(None) => Err(Failure::Failed(format!("開発役がありません（{WORKER_ENV}=none）。--dry-run なら起票だけできます"))),
        Err(e) => Err(Failure::Usage(format!("--worker（{WORKER_ENV}）は {e}"))),
    }
}

pub(crate) fn run_fix(a: &FixArgs, deps: &CliDeps, out: &mut dyn Write, err: &mut dyn Write) -> CmdResult {
    let root = check_root(&a.root)?;
    if a.queue {
        let project = kantoku_core::notice::open_project(&root)?;
        let queue = recheck::fix_queue(&project);
        if a.json {
            print_json(out, &serde_json::json!({ "queue": queue }));
        } else {
            let _ = write!(out, "{}", recheck::render_queue(&queue));
        }
        return Ok(EXIT_OK);
    }
    if let Some(id) = &a.enqueue {
        let r = if a.check {
            fix_request::check_enqueue(&root, id)?
        } else {
            fix_request::enqueue(&root, id)?
        };
        if a.json {
            print_json(out, &serde_json::to_value(&r).unwrap_or_default());
        } else {
            let _ = write!(out, "{}", r.render_text());
        }
        return Ok(if r.ok() { EXIT_OK } else { EXIT_REFUSED });
    }
    if let Some(id) = &a.dequeue {
        let r = fix_request::dequeue(&root, id)?;
        if a.json {
            print_json(out, &serde_json::to_value(&r).unwrap_or_default());
        } else {
            let _ = write!(out, "{}", r.render_text());
        }
        return Ok(match r {
            fix_request::DequeueResult::Removed { .. } => EXIT_OK,
            fix_request::DequeueResult::NotQueued { .. } => EXIT_FAILED,
            fix_request::DequeueResult::Refused { .. } => EXIT_REFUSED,
        });
    }
    if let Some(prev) = &a.rejudge {
        return run_rejudge(a, &root, prev, deps, out);
    }
    // Sakka が台本を書いている最中なら、断らずに、始める前に注意を 1 行だけ出す（印には触らない）。
    if let Some(w) = kantoku_core::sakka_writing::live(&root) {
        let _ = writeln!(err, "{}", w.warning_line());
    }
    let opts = FixOptions {
        scenario: a.scenario.clone(),
        dry_run: a.dry_run,
        yes: a.yes,
        max_retries: a.max_retries,
        timeout: timeout(),
        pending_blocker: pending_blocker(a.no_model),
    };
    // --dry-run は開発役を用意しない（起票だけ）。
    // 閉じ込めの設定（`[confine]`）が読めない・閉じ込められずに断るときは、開発役を起こさずに終わる。
    let (developer, confine_report) = if a.dry_run {
        (None, None)
    } else {
        let config = confine::load(&root).map_err(Failure::Failed)?;
        let runner = deps.agent(developer_role(a)?).map_err(Failure::Failed)?;
        let prepared = confine::prepare(&config, runner, &[]).map_err(Failure::Failed)?;
        (Some(prepared.runner.clone()), Some(prepared))
    };
    let watch = deps.runner(&RunnerConfig {
        no_model: a.no_model,
        rehearse: false,
    });
    let dry = DryRunWorker;
    let dev_ref: &dyn kantoku_core::workers::WorkerRunner = match &developer {
        Some(d) => d.as_ref(),
        None => &dry,
    };
    let json = a.json;
    let mut confirm = |task: &fix::FixTask| {
        let _ = write!(out, "{}", task.render_text());
        deps.confirm(&format!("開発役（{}）に着手させますか？", dev_ref.name()), out)
    };
    // 修正ループの前に落ちていたチェックを控える（merge の判定で「前から落ちていた」に分ける）。
    let before_project = kantoku_core::notice::open_project(&root)?;
    // 最後に merge した時点の控えの日時は、下の控えで書き換わる前に読む（今回足した・変えたチェックの印に使う）。
    let merged_at = review_hints::read_merged_at(&root);
    let baseline = Baseline::capture_for_fix(&root, &before_project);
    // 修正ループを始めた時点の自動のチェックの状態を控える（締めの手がかりに使う。判定には使わない）。
    let checks_before = review_hints::ChecksBefore::capture_with_merged_at(&before_project, merged_at.as_deref());
    // 修正ループを始めた時点の中身を控える（締めの「開発役が変えた前からある文書とテスト」の比べる元と、
    // ループの前から commit していない変更があった文書とテスト）。
    let loop_start = review_hints::LoopStart::capture(&root, &before_project.script.dir);
    drop(before_project);
    let run = fix::run_fix_full(&root, dev_ref, watch, &opts, &mut confirm, &progress);
    // 試しの呼び出しの結果（`confine.probe`）を入れた閉じ込めの形。
    let confine_report = confine_report.map(|p| p.report_now());
    let run = match run {
        Ok(run) => run,
        Err(e) => {
            // 開発役を起こせなかった（閉じ込めの試しで止めた回も）ときも、閉じ込めの形を出してから終わる。
            if json {
                // off（既定）のときは今までどおり何も出さない。
                if let Some(c) = confine_report.as_ref().filter(|c| c.mode != confine::Mode::Off.as_str()) {
                    print_json(out, &serde_json::json!({ "outcome": "failed", "error": e, "confine": c }));
                }
            } else if let Some(line) = confine_report.as_ref().and_then(|c| c.closing_line()) {
                let _ = writeln!(out, "{line}");
            }
            return Err(Failure::from(e));
        }
    };
    let (pending, r) = (run.pending, run.outcome);
    // 担当のシナリオが通ったら、台本全体をモデルなしで見張り直して merge してよいかを決める。
    let recheck_runner = deps.runner(&RunnerConfig {
        no_model: true,
        rehearse: false,
    });
    // --dry-run で落ちたチェックがないときは記録を変えない（見張り直さない）。
    let merge = if a.dry_run && matches!(r, FixOutcome::NothingFailing { .. } | FixOutcome::PendingLeft { .. }) {
        None
    } else {
        // 開発役を呼ぶ前に確かめた見張りで確かめられなかったチェックも、締めの一覧に出す
        // （置かれなかったので確かめられなかったものは、判定の行と次の一手で言い分ける）。
        let earlier = pending.as_ref().map(|p| p.loop_unverified.clone()).unwrap_or_default();
        recheck::judge_merge_full(&root, &r, &earlier, &baseline, recheck_runner, &progress, &|| {
            // 判定のための見張り直しの前に、道具の実行ファイルをいまのソースと中身で比べる
            // （ソースがこのリポジトリのルートの中にある道具だけ）。
            crate::build_info::tool_checks(&root)
        })?
    };
    // merge してよいのに commit していない変更が残っていたら、判定の直前に次の一手を出す。
    let merge = merge.map(|mut m| {
        m.uncommitted_changes = m.ok() && recheck::has_uncommitted_changes(&root);
        // 担当のシナリオが決まっていれば、読む人への手がかりを足す（判定は変えない）。
        if let Some(sc) = fix_scenario(&r) {
            if let Ok(p) = kantoku_core::notice::open_project(&root) {
                m.review = Some(review_hints::ReviewHints::build(&root, &p, &sc, &checks_before, &loop_start));
                let marks = kantoku_core::auto_merge::Policy::load(&root).skip_marks;
                m.test_guard = Some(review_hints::TestGuard::build(&root, &p.script.dir, &loop_start, &marks));
            }
        }
        m
    });
    // 開発役の作業のあいだの git の動き（HEAD・stash・reflog）。知らせるだけで、判定は変えない。
    let git_moves = r.git_moves();
    if json {
        let mut v = serde_json::to_value(&r).unwrap_or_default();
        if let (Some(p), Some(obj)) = (&pending, v.as_object_mut()) {
            obj.insert("pending".into(), serde_json::to_value(p).unwrap_or_default());
        }
        if let Some(obj) = v.as_object_mut() {
            obj.insert("git_moves".into(), serde_json::to_value(&git_moves).unwrap_or_default());
        }
        if let (Some(m), Some(obj)) = (&merge, v.as_object_mut()) {
            if let Some(mo) = serde_json::to_value(m).ok().and_then(|x| x.as_object().cloned()) {
                obj.extend(mo);
            }
        }
        if let (Some(c), Some(obj)) = (&confine_report, v.as_object_mut()) {
            obj.insert("confine".into(), serde_json::to_value(c).unwrap_or_default());
        }
        print_json(out, &v);
    } else {
        if let FixOutcome::PendingLeft { scenario, .. } = &r {
            // 落ちているチェックが無いことは今までどおり言い、そのあとに確かめられずに残った検証待ちを出す。
            let _ = writeln!(out, "`{scenario}` に落ちている auto のチェックはありません");
        }
        if let Some(p) = &pending {
            let _ = write!(out, "{}", p.render_text());
        }
        match (&r, &pending) {
            (FixOutcome::PendingLeft { scenario, .. }, Some(p)) if p.only_unplaced_left() => {
                let _ = writeln!(
                    out,
                    "{scenario}: 開発役は呼んでいません（再実行用スクリプトが置かれなかったので、製品を直しても確かめられない）"
                );
            }
            _ => print_fix(&r, &root, out),
        }
        // 閉じ込めの形（`mode` が off でないときだけ）。判定の行より前に出す。
        if let Some(line) = confine_report.as_ref().and_then(|c| c.closing_line()) {
            let _ = writeln!(out, "{line}");
        }
        // 判定の行と次の一手の行より前に、動いたリポジトリごとに 1 行ずつ出す。
        for g in &git_moves {
            let _ = writeln!(out, "{}", g.render_line());
        }
        if let Some(m) = &merge {
            let _ = write!(out, "{}", m.render_text());
        }
    }
    Ok(fix_exit_code(&r, merge.as_ref()))
}

/// 前の `kantoku fix --json` の出力から、判定を出し直すための結果を組み立てる。
/// 判定を出し直せるのは、道具がいまのソースと違うことで見張り直さずに終わる形（通った・
/// 落ちているチェックが無い・検証待ちが残った）だけ。担当のシナリオにいま落ちている自動の
/// チェックがあれば、通っていない（開発役は呼ばない）として出し直す。
fn rejudge_outcome(prev: &serde_json::Value, scenario: &str, root: &std::path::Path) -> Result<FixOutcome, Failure> {
    let kind = prev.get("outcome").and_then(|o| o.as_str()).unwrap_or_default();
    let prev_scenario = prev.get("scenario").and_then(|s| s.as_str());
    if prev_scenario.is_some_and(|s| s != scenario) {
        return Err(Failure::Usage(format!(
            "--rejudge の出力は {} の修正ループのもので、--scenario {scenario} と合いません",
            prev_scenario.unwrap_or_default()
        )));
    }
    let project = kantoku_core::notice::open_project(root)?;
    if project.script.scenario(scenario).is_none() {
        return Err(Failure::Usage(format!("シナリオ {scenario} がありません")));
    }
    let failing = fix::select_failing(&project, Some(scenario)).is_some();
    drop(project);
    if failing && matches!(kind, "resolved" | "nothing_failing" | "pending_left") {
        return Ok(FixOutcome::GaveUp { scenario: scenario.into(), attempts: Vec::new(), stuck: None, stuck_error: None });
    }
    match kind {
        "resolved" => Ok(FixOutcome::Resolved { scenario: scenario.into(), attempts: Vec::new() }),
        "nothing_failing" => Ok(FixOutcome::NothingFailing {
            message: prev.get("message").and_then(|m| m.as_str()).unwrap_or_default().to_string(),
            scenario: Some(scenario.into()),
            held: Vec::new(),
            pending_scenarios: Vec::new(),
        }),
        "pending_left" => {
            // `--json` では上の段の `pending` が検証待ちの報告（`unverified`）で上書きされている。
            let list = |v: &serde_json::Value| -> Vec<String> {
                v.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default()
            };
            let pending = match prev.get("pending") {
                Some(p) if p.is_array() => list(p),
                Some(p) => p.get("unverified").map(list).unwrap_or_default(),
                None => Vec::new(),
            };
            Ok(FixOutcome::PendingLeft {
                scenario: scenario.into(),
                pending,
                reason: prev.get("reason").and_then(|m| m.as_str()).unwrap_or_default().to_string(),
            })
        }
        other => Err(Failure::Usage(format!(
            "--rejudge で出し直せるのは、通った・落ちているチェックが無い・検証待ちが残った修正ループの判定だけです（{}）",
            if other.is_empty() { "結果の形が分かりません" } else { other }
        ))),
    }
}

/// `kantoku fix --rejudge <FILE>`: 開発役を呼ばずに、同じシナリオの判定だけを出し直す
/// （道具をいまのソースと比べ直し、台本全体をモデルなしで見張り直す）。
fn run_rejudge(
    a: &FixArgs,
    root: &std::path::Path,
    prev_path: &std::path::Path,
    deps: &CliDeps,
    out: &mut dyn Write,
) -> CmdResult {
    let scenario = a.scenario.clone().unwrap_or_default();
    let text = std::fs::read_to_string(prev_path)
        .map_err(|e| Failure::Usage(format!("--rejudge の {} を読めません: {e}", prev_path.display())))?;
    let prev: serde_json::Value = serde_json::from_str(text.trim())
        .map_err(|e| Failure::Usage(format!("--rejudge の {} が読めません: {e}", prev_path.display())))?;
    let r = rejudge_outcome(&prev, &scenario, root)?;
    let project = kantoku_core::notice::open_project(root)?;
    let merged_at = review_hints::read_merged_at(root);
    let baseline = Baseline::capture_for_fix(root, &project);
    let checks_before = review_hints::ChecksBefore::capture_with_merged_at(&project, merged_at.as_deref());
    let loop_start = review_hints::LoopStart::capture(root, &project.script.dir);
    drop(project);
    progress(&format!("{scenario} の判定を、開発役を呼ばずに出し直します"));
    let recheck_runner = deps.runner(&RunnerConfig { no_model: true, rehearse: false });
    let merge = recheck::judge_merge_with_tools(root, &r, &baseline, recheck_runner, &progress, &|| {
        crate::build_info::tool_checks(root)
    })?;
    let merge = merge.map(|mut m| {
        m.uncommitted_changes = m.ok() && recheck::has_uncommitted_changes(root);
        if let Ok(p) = kantoku_core::notice::open_project(root) {
            m.review = Some(review_hints::ReviewHints::build(root, &p, &scenario, &checks_before, &loop_start));
            let marks = kantoku_core::auto_merge::Policy::load(root).skip_marks;
            m.test_guard = Some(review_hints::TestGuard::build(root, &p.script.dir, &loop_start, &marks));
        }
        m
    });
    if a.json {
        let mut v = serde_json::to_value(&r).unwrap_or_default();
        if let Some(obj) = v.as_object_mut() {
            obj.insert("rejudged".into(), serde_json::Value::Bool(true));
            obj.insert("git_moves".into(), serde_json::json!([]));
            if let Some(mo) = merge.as_ref().and_then(|m| serde_json::to_value(m).ok()).and_then(|x| x.as_object().cloned()) {
                obj.extend(mo);
            }
        }
        print_json(out, &v);
    } else {
        let _ = writeln!(out, "{scenario}: 開発役を呼ばずに判定を出し直しました");
        if let Some(m) = &merge {
            let _ = write!(out, "{}", m.render_text());
        }
    }
    Ok(fix_exit_code(&r, merge.as_ref()))
}

/// 名指ししたシナリオの検証待ちのチェックを強いモデルで確かめられない理由（確かめられるなら `None`）。
fn pending_blocker(no_model: bool) -> Option<String> {
    if no_model {
        return Some("--no-model なので確かめていない".into());
    }
    match kantoku_core::watch::host::strong_choice_from_env() {
        Ok(Some(_)) => None,
        Ok(None) => Some(format!(
            "強いモデルが設定されていない（{}）ので確かめていない",
            kantoku_core::watch::host::STRONG_MODEL_ENV
        )),
        Err(e) => Some(format!("強いモデルを使えないので確かめていない（{e}）")),
    }
}

/// 修正ループの担当のシナリオ（決まっていなければ `None`）。
fn fix_scenario(r: &FixOutcome) -> Option<String> {
    match r {
        FixOutcome::NothingFailing { scenario, .. } => scenario.clone().filter(|s| !s.is_empty()),
        FixOutcome::Resolved { scenario, .. }
        | FixOutcome::ScriptTouched { scenario, .. }
        | FixOutcome::ScriptReported { scenario, .. }
        | FixOutcome::GaveUp { scenario, .. }
        | FixOutcome::PendingLeft { scenario, .. } => Some(scenario.clone()),
        FixOutcome::Planned { task } | FixOutcome::Declined { task } => Some(task.scenario.clone()),
    }
}

/// merge してよいときだけ 0（起票だけ・断られたときは今までどおり）。
fn fix_exit_code(r: &FixOutcome, merge: Option<&MergeReport>) -> i32 {
    match r {
        FixOutcome::Planned { .. } => EXIT_OK,
        FixOutcome::Declined { .. } => EXIT_REFUSED,
        FixOutcome::ScriptTouched { .. } | FixOutcome::GaveUp { .. } | FixOutcome::ScriptReported { .. } => EXIT_FAILED,
        FixOutcome::NothingFailing { .. } | FixOutcome::Resolved { .. } | FixOutcome::PendingLeft { .. } => match merge {
            Some(m) if !m.ok() => EXIT_FAILED,
            _ => EXIT_OK,
        },
    }
}

fn print_fix(r: &FixOutcome, root: &std::path::Path, out: &mut dyn Write) {
    let attempts_text = |attempts: &[fix::FixAttempt], out: &mut dyn Write| {
        for at in attempts {
            let _ = writeln!(
                out,
                "  試行 {}（{}）: {}{}",
                at.n,
                at.worker,
                if at.passed { "通った".to_string() } else { format!("通らない — {}", at.reason.clone().unwrap_or_default()) },
                at.worker_summary.as_deref().map(|s| format!("（開発役: {s}）")).unwrap_or_default()
            );
            for r in &at.repaired_scripts {
                let _ = writeln!(out, "    再実行用スクリプトを作り直した: {r}");
            }
        }
    };
    match r {
        FixOutcome::NothingFailing { message, held, pending_scenarios, .. } => {
            if held.is_empty() {
                let _ = writeln!(out, "{message}");
            } else {
                let _ = writeln!(out, "落ちている auto のチェックがあるシナリオは、どれも待っているので選びませんでした（--scenario で名指しすれば回します）:");
                for h in held {
                    let _ = writeln!(out, "  - {}: {}", h.scenario(), h.reason_ja());
                }
            }
            if !pending_scenarios.is_empty() {
                let _ = writeln!(
                    out,
                    "検証待ちの auto のチェックがあるシナリオ: {}（落ちているチェックが無いので選んでいません。確かめるには kantoku fix --scenario <id>）",
                    pending_scenarios.join(", ")
                );
            }
        }
        FixOutcome::PendingLeft { scenario, .. } => {
            let _ = writeln!(
                out,
                "{scenario}: 開発役は呼んでいません（検証待ちを確かめるには、強いモデルを使える打ち方で kantoku fix --scenario {scenario}）"
            );
        }
        FixOutcome::Planned { task } => {
            let _ = write!(out, "{}", task.render_text());
            let _ = writeln!(out, "  （--dry-run なので起票まで。着手させるなら kantoku fix --root {} --scenario {}）", root.display(), task.scenario);
        }
        FixOutcome::Declined { task } => {
            let _ = writeln!(out, "着手させませんでした。タスクは残っています: {}", task.path);
        }
        FixOutcome::Resolved { scenario, attempts } => {
            let _ = writeln!(out, "{scenario}: 落ちていたチェックが通りました（試行 {} 回）", attempts.len());
            attempts_text(attempts, out);
        }
        FixOutcome::ScriptTouched { scenario, attempts, files, originals, notice } => {
            let scripts: Vec<&String> = files.iter().filter(|f| !originals.contains(f)).collect();
            let mut why = Vec::new();
            // 閉じ込め（`[confine]`）が off でないときは、`.daihon.toml` も変えたら失格になる。
            let (config_file, rest): (Vec<&String>, Vec<&String>) =
                originals.iter().partition(|f| f.as_str() == kantoku_core::confine::CONFIG_FILE);
            let (guarded, plain): (Vec<&String>, Vec<&String>) =
                rest.into_iter().partition(|f| kantoku_core::agent_runs::PROTECTED_FILES.contains(&f.as_str()));
            if !config_file.is_empty() {
                why.push(format!("閉じ込めの設定がある {} を変えた", kantoku_core::confine::CONFIG_FILE));
            }
            if !plain.is_empty() {
                why.push(format!("原本の場所の {} を変えた", plain.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")));
            }
            if !guarded.is_empty() {
                why.push(format!("守るファイルの {} を変えた", guarded.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")));
            }
            if !scripts.is_empty() {
                why.push(format!(
                    "台本の場所の {} を変えた（書き換えた）",
                    scripts.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")
                ));
            }
            let _ = writeln!(
                out,
                "{scenario}: 開発役の試行を失格にしました（理由: {}）。見張りは回していません（記録は「通った」にしていません）。Kantoku はファイルを戻していません",
                why.join("。")
            );
            attempts_text(attempts, out);
            if let Some(n) = notice {
                let _ = writeln!(out, "  知らせ: {n}");
            }
        }
        FixOutcome::ScriptReported {
            scenario,
            attempts,
            report,
            repeat_of,
            sakka_reason,
            checks,
            different_from,
            prev_checks,
            stuck,
            stuck_error,
        } => {
            let list = |c: &[String]| if c.is_empty() { "書かれていない".to_string() } else { c.join(", ") };
            match repeat_of {
                None if different_from.is_some() => {
                    let _ = writeln!(
                        out,
                        "{scenario}: 開発役が台本の側の食い違い（原因: 台本）と報告したので、残りの試行を回さずに修正ループを止めました（見張り直していません）。\
                         前に Sakka が台本の側ではないと仕分けた発見 {}（食い違うチェック: {}）とは違う食い違い（食い違うチェック: {}）なので、詰まりとして Sakka に渡します",
                        different_from.as_deref().unwrap_or_default(),
                        list(prev_checks),
                        list(checks)
                    );
                }
                None => {
                    let _ = writeln!(
                        out,
                        "{scenario}: 開発役が台本の側の食い違い（原因: 台本）と報告したので、残りの試行を回さずに修正ループを止めました（見張り直していません）。詰まりとして Sakka に渡します"
                    );
                }
                Some(prev) => {
                    let _ = writeln!(
                        out,
                        "{scenario}: Sakka が台本の側ではないと仕分けた（発見 {prev}、理由: {}）のに、開発役がまた台本の側と報告したので、残りの試行を回さずに修正ループを止めました（見張り直していません）。オーナーの判断待ちです",
                        sakka_reason.as_deref().unwrap_or("記録なし")
                    );
                }
            }
            let _ = writeln!(out, "  開発役の報告（どこがどう食い違うか）: {report}");
            if !checks.is_empty() {
                let _ = writeln!(out, "  食い違うチェック: {}", checks.join(", "));
            }
            attempts_text(attempts, out);
            match stuck {
                Some(RaiseOutcome::Sent { receipt, finding }) => {
                    let _ = writeln!(out, "  詰まりの知らせ: {}", receipt.location);
                    if let Some(f) = finding {
                        let _ = writeln!(out, "  相談: sakka consult --finding {f}");
                    }
                }
                Some(RaiseOutcome::AlreadySent { at }) => {
                    let _ = writeln!(out, "  同じ詰まりは {at} に知らせ済みです");
                }
                Some(RaiseOutcome::Held { .. }) | None => {}
            }
            if let Some(e) = stuck_error {
                let _ = writeln!(out, "  詰まりの知らせを出せませんでした: {e}");
            }
        }
        FixOutcome::GaveUp { scenario, attempts, stuck, stuck_error } => {
            let _ = writeln!(out, "{scenario}: {} 回試しても通りませんでした", attempts.len());
            attempts_text(attempts, out);
            match stuck {
                Some(RaiseOutcome::Sent { receipt, finding }) => {
                    let _ = writeln!(out, "  詰まりの知らせ: {}", receipt.location);
                    if let Some(f) = finding {
                        let _ = writeln!(out, "  相談: sakka consult --finding {f}");
                    }
                }
                Some(RaiseOutcome::AlreadySent { at }) => {
                    let _ = writeln!(out, "  同じ詰まりは {at} に知らせ済みです");
                }
                Some(RaiseOutcome::Held { .. }) | None => {}
            }
            if let Some(e) = stuck_error {
                let _ = writeln!(out, "  詰まりの知らせを出せませんでした: {e}");
            }
        }
    }
}

/// `--dry-run` のときの開発役の代わり（呼ばれない）。
struct DryRunWorker;

impl kantoku_core::workers::WorkerRunner for DryRunWorker {
    fn kind(&self) -> WorkerKind {
        WorkerKind::Claude
    }

    fn execute(&self, task: &kantoku_core::workers::WorkerTask) -> kantoku_core::workers::ExecOutcome {
        kantoku_core::workers::ExecOutcome {
            command: "dry-run".into(),
            exit_code: None,
            stdout: String::new(),
            stderr: String::new(),
            timed_out: false,
            duration_ms: 0,
            spawn_error: Some(format!("--dry-run では開発役を動かしません（{}）", task.workdir.display())),
            error_text: String::new(),
        }
    }
}

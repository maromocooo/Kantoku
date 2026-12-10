//! `kantoku notify` / `manual` / `spike list` / `judge` — the parts of the
//! design memo 5.3, 5.4, 6.1 and 6.2 that need no model.
//!
//! ```text
//! kantoku notify --root REPO --test
//! kantoku manual --root REPO [--json] [--notify]
//! kantoku spike list --root REPO [--json] [--notify]
//! kantoku spike run --root REPO [SPIKE] [--force] [--json]     (agents.rs)
//! kantoku rehearse / kantoku fix                               (agents.rs)
//! kantoku judge --root REPO [--use local|off|cmd:<COMMAND>] [--json]
//! kantoku judge log --root REPO [--json] [--compare A B]
//! ```
//!
//! Notices only go to the test sink `<REPO>/.kantoku/notifications.jsonl`
//! (nothing is sent outside). The script is read through `daihon-core`.

use std::io::Write;
use std::path::{Path, PathBuf};

use clap::{Args, Subcommand};
use kantoku_core::notice::{self, manual, spikes, stuck};
use kantoku_judge::{compare_judges, read_log, summarize, JudgeConfig};

use crate::{EXIT_FAILED, EXIT_OK, EXIT_USAGE};

/// Subcommands flattened into the top-level `kantoku` command.
#[derive(Debug, Subcommand)]
pub(crate) enum ExtraCommand {
    /// Send a notice to the test sink (<ROOT>/.kantoku/notifications.jsonl).
    Notify(NotifyArgs),
    /// List the checks that need a human (manual checks, foundation checks, virtual-test gaps).
    Manual(ManualArgs),
    /// Spikes (risk investigations done before the risky scenarios).
    Spike {
        #[command(subcommand)]
        action: SpikeCommand,
    },
    /// Show or switch the judge model, or summarize its log.
    Judge(JudgeArgs),
    /// Yakusha's rehearsal: play a persona and try to reach a scenario's goal
    /// without being shown the steps (needs a strong model).
    Rehearse(crate::agents::RehearseArgs),
    /// The fix loop: file a task from the failing checks, let the developer
    /// agent work on it, re-run the watch, up to --max-retries times.
    Fix(crate::agents::FixArgs),
    /// Let the daemon run the fix queue automatically, one at a time, within
    /// the limits in <daemon state dir>/auto-fix.json (off by default).
    AutoFix(crate::auto_fix_cmd::AutoFixArgs),
    /// Hand a stopped scenario to the investigator (read-only) and get its cause sorted into
    /// tool / script / product / environment, in a fixed form; the full text goes to
    /// <ROOT>/.kantoku/investigations/.
    Investigate(crate::investigate_cmd::InvestigateArgs),
}

#[derive(Debug, Args)]
pub(crate) struct NotifyArgs {
    /// Repository (notices go to <ROOT>/.kantoku/notifications.jsonl).
    #[arg(long, value_name = "DIR", default_value = ".")]
    root: PathBuf,
    /// Send the fixed-form sample stuck notice once.
    #[arg(long)]
    test: bool,
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
pub(crate) struct ManualArgs {
    #[arg(long, value_name = "DIR", default_value = ".")]
    root: PathBuf,
    #[arg(long)]
    json: bool,
    /// Send the list to the test sink, only if it changed since the last notice.
    #[arg(long)]
    notify: bool,
}

#[derive(Debug, Subcommand)]
pub(crate) enum SpikeCommand {
    /// Question, deadline, result and waiting scenarios of each spike.
    List(SpikeListArgs),
    /// Run a spike with the strong model and record go / conditional / no-go
    /// with its evidence (default: the spike to settle first).
    Run(crate::agents::SpikeRunArgs),
}

#[derive(Debug, Args)]
pub(crate) struct SpikeListArgs {
    #[arg(long, value_name = "DIR", default_value = ".")]
    root: PathBuf,
    #[arg(long)]
    json: bool,
    /// Notify overdue open spikes to the test sink (once per set of overdue spikes).
    #[arg(long)]
    notify: bool,
}

#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true)]
pub(crate) struct JudgeArgs {
    #[command(subcommand)]
    action: Option<JudgeCommand>,
    /// Repository (settings in <ROOT>/.kantoku/judge.toml).
    #[arg(long, value_name = "DIR")]
    root: Option<PathBuf>,
    /// Switch the judge: local, off, or cmd:<command line>. Saved to judge.toml.
    #[arg(long = "use", value_name = "JUDGE")]
    use_: Option<String>,
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Subcommand)]
pub(crate) enum JudgeCommand {
    /// Summarize the judge log, or compare two judges on the same questions.
    Log(JudgeLogArgs),
}

#[derive(Debug, Args)]
pub(crate) struct JudgeLogArgs {
    #[arg(long, value_name = "DIR", default_value = ".")]
    root: PathBuf,
    #[arg(long)]
    json: bool,
    /// Agreement of two judges (names as in the log, e.g. heuristic cmd:local-judge).
    #[arg(long, num_args = 2, value_names = ["A", "B"])]
    compare: Option<Vec<String>>,
}

pub(crate) fn run(cmd: ExtraCommand, deps: &crate::CliDeps, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let result = match cmd {
        ExtraCommand::Rehearse(a) => crate::agents::run_rehearse(&a, deps, out, err),
        ExtraCommand::Fix(a) => crate::agents::run_fix(&a, deps, out, err),
        ExtraCommand::AutoFix(a) => crate::auto_fix_cmd::run(&a, out, err),
        ExtraCommand::Investigate(a) => crate::investigate_cmd::run(&a, out, err),
        ExtraCommand::Spike {
            action: SpikeCommand::Run(a),
        } => crate::agents::run_spike(&a, deps, out, err),
        ExtraCommand::Notify(a) => run_notify(&a, out),
        ExtraCommand::Manual(a) => run_manual(&a, out),
        ExtraCommand::Spike {
            action: SpikeCommand::List(a),
        } => run_spike_list(&a, out),
        ExtraCommand::Judge(a) => match a.action {
            Some(JudgeCommand::Log(l)) => run_judge_log(&l, out),
            None => run_judge(&a, out),
        },
    };
    match result {
        Ok(code) => code,
        Err(Failure::Usage(m)) => {
            let _ = writeln!(err, "kantoku: {m}");
            EXIT_USAGE
        }
        Err(Failure::Failed(m)) => {
            let _ = writeln!(err, "kantoku: {m}");
            EXIT_FAILED
        }
    }
}

pub(crate) enum Failure {
    Usage(String),
    Failed(String),
}

impl From<String> for Failure {
    fn from(m: String) -> Self {
        Failure::Failed(m)
    }
}

pub(crate) type CmdResult = Result<i32, Failure>;

pub(crate) fn print_json(out: &mut dyn Write, v: &serde_json::Value) {
    let _ = writeln!(
        out,
        "{}",
        serde_json::to_string_pretty(v).unwrap_or_default()
    );
}

/// `--root` を絶対パスにする（表示とファイルの置き場所をはっきりさせる）。
pub(crate) fn check_root(root: &Path) -> Result<PathBuf, Failure> {
    if root.is_dir() {
        Ok(std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf()))
    } else {
        Err(Failure::Usage(format!(
            "--root {} はフォルダではありません",
            root.display()
        )))
    }
}

// ---------------------------------------------------------------------------
// kantoku notify
// ---------------------------------------------------------------------------

fn run_notify(a: &NotifyArgs, out: &mut dyn Write) -> CmdResult {
    let root = check_root(&a.root)?;
    if !a.test {
        return Err(Failure::Usage(
            "今は `kantoku notify --root <リポジトリ> --test`（見本の知らせを試験用の出力先に出す）だけです".into(),
        ));
    }
    let (n, receipt) = stuck::send_test(&root)?;
    if a.json {
        print_json(
            out,
            &serde_json::json!({ "sink": receipt.sink, "location": receipt.location, "notice": n }),
        );
    } else {
        let _ = writeln!(out, "出した先: {}（{}）\n", receipt.location, receipt.sink);
        let _ = writeln!(out, "{}\n", n.title);
        let _ = write!(out, "{}", n.body);
    }
    Ok(EXIT_OK)
}

// ---------------------------------------------------------------------------
// kantoku manual
// ---------------------------------------------------------------------------

fn run_manual(a: &ManualArgs, out: &mut dyn Write) -> CmdResult {
    let root = check_root(&a.root)?;
    let project = notice::open_project(&root)?;
    let list = manual::build(&project);
    // 修正ループの順番待ち（人の確認には数えない。空なら何も出さない）。
    let queued = kantoku_core::agent_runs::recheck::fix_queue(&project).len();
    let outcome = if a.notify {
        Some(manual::notify_for_root(&root, &list)?)
    } else {
        None
    };
    if a.json {
        let mut v = serde_json::to_value(&list).unwrap_or_default();
        if let Some(o) = &outcome {
            v["notify"] = serde_json::to_value(o).unwrap_or_default();
        }
        if queued > 0 {
            v["fix_queue"] = serde_json::json!(queued);
        }
        print_json(out, &v);
        return Ok(EXIT_OK);
    }
    let _ = write!(out, "{}", list.render_text());
    if queued > 0 {
        let _ = writeln!(out, "\n修正ループの順番待ち: {queued} 件（開発役が直すもの。kantoku fix --root {} --queue で見る）", a.root.display());
    }
    if let Some(o) = outcome {
        let line = match o {
            manual::NotifyOutcome::Sent { location } => format!("知らせを出しました: {location}"),
            manual::NotifyOutcome::Unchanged { at } => {
                format!("前回の知らせ（{at}）から変わっていないので、出していません")
            }
            manual::NotifyOutcome::Empty => "確認する項目がないので、知らせは出していません".into(),
        };
        let _ = writeln!(out, "\n{line}");
    }
    Ok(EXIT_OK)
}

// ---------------------------------------------------------------------------
// kantoku spike list
// ---------------------------------------------------------------------------

fn run_spike_list(a: &SpikeListArgs, out: &mut dyn Write) -> CmdResult {
    let root = check_root(&a.root)?;
    let project = notice::open_project(&root)?;
    let list = spikes::build(&project);
    let outcome = if a.notify {
        Some(spikes::notify_for_root(&root, &list)?)
    } else {
        None
    };
    if a.json {
        let mut v = serde_json::to_value(&list).unwrap_or_default();
        if let Some(o) = &outcome {
            v["notify"] = serde_json::to_value(o).unwrap_or_default();
        }
        print_json(out, &v);
        return Ok(EXIT_OK);
    }
    let _ = write!(out, "{}", list.render_text());
    if let Some(o) = outcome {
        let line = match o {
            spikes::NotifyOutcome::Sent { location } => {
                format!("期限切れを知らせました: {location}")
            }
            spikes::NotifyOutcome::AlreadySent { at } => {
                format!("同じ期限切れは {at} に知らせ済みです")
            }
            spikes::NotifyOutcome::NothingOverdue => "期限切れの先行調査はありません".into(),
        };
        let _ = writeln!(out, "\n{line}");
    }
    Ok(EXIT_OK)
}

// ---------------------------------------------------------------------------
// kantoku judge / judge log
// ---------------------------------------------------------------------------

fn run_judge(a: &JudgeArgs, out: &mut dyn Write) -> CmdResult {
    let root = a
        .root
        .as_deref()
        .ok_or_else(|| Failure::Usage("--root <リポジトリ> を付けてください".into()))?;
    let root = &check_root(root)?;
    let path = JudgeConfig::default_path(root);
    let mut cfg =
        JudgeConfig::load(&path).map_err(|e| format!("{} を読めません: {e}", path.display()))?;
    let changed = if let Some(spec) = &a.use_ {
        cfg.apply_use(spec)
            .map_err(|e| Failure::Usage(e.to_string()))?;
        cfg.save(&path)
            .map_err(|e| format!("{} に書けません: {e}", path.display()))?;
        true
    } else {
        false
    };
    let mut resolved = cfg.clone();
    resolved.resolve_paths(root);
    let name = cfg.judge_name();
    if a.json {
        print_json(
            out,
            &serde_json::json!({
                "judge": name,
                "kind": cfg.kind,
                "config_path": path.display().to_string(),
                "config_exists": path.exists(),
                "log_path": resolved.log_path.display().to_string(),
                "changed": changed,
                "command": cfg.command,
                "thresholds": cfg.thresholds,
            }),
        );
        return Ok(EXIT_OK);
    }
    if changed {
        let _ = writeln!(
            out,
            "判定モデルを切り替えました: {name}（{}）",
            path.display()
        );
    } else {
        let _ = writeln!(out, "判定モデル: {name}");
        let _ = writeln!(
            out,
            "設定: {}{}",
            path.display(),
            if path.exists() {
                ""
            } else {
                "（なし。既定値: local）"
            }
        );
    }
    if let Some(c) = &cfg.command {
        let _ = writeln!(out, "コマンド: {} {}", c.program, c.args.join(" "));
    }
    let log = if resolved.log_path.as_os_str().is_empty() {
        "（取らない）".into()
    } else {
        resolved.log_path.display().to_string()
    };
    let _ = writeln!(out, "判定ログ: {log}");
    Ok(EXIT_OK)
}

fn run_judge_log(a: &JudgeLogArgs, out: &mut dyn Write) -> CmdResult {
    let root = check_root(&a.root)?;
    let cfg =
        JudgeConfig::load_for_root(&root).map_err(|e| format!("judge.toml を読めません: {e}"))?;
    if cfg.log_path.as_os_str().is_empty() {
        let _ = writeln!(
            out,
            "判定ログを取らない設定です（judge.toml の log_path = \"\"）"
        );
        return Ok(EXIT_OK);
    }
    let records = read_log(&cfg.log_path)
        .map_err(|e| format!("{} を読めません: {e}", cfg.log_path.display()))?;
    if let Some(pair) = &a.compare {
        let c = compare_judges(&records, &pair[0], &pair[1]);
        if a.json {
            print_json(out, &serde_json::to_value(&c).unwrap_or_default());
        } else {
            let _ = writeln!(out, "判定ログ: {}", cfg.log_path.display());
            let _ = write!(out, "{}", c.to_text());
        }
        return Ok(EXIT_OK);
    }
    let s = summarize(&records);
    if a.json {
        print_json(
            out,
            &serde_json::json!({ "log_path": cfg.log_path.display().to_string(), "summary": s }),
        );
        return Ok(EXIT_OK);
    }
    let _ = writeln!(out, "判定ログ: {}", cfg.log_path.display());
    if records.is_empty() {
        let _ = writeln!(out, "まだ判定がありません。");
    } else {
        let _ = write!(out, "{}", s.to_text());
    }
    Ok(EXIT_OK)
}

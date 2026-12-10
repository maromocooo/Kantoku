//! `kantoku` — the headless Kantoku CLI.
//!
//! Runs the one Kantoku background daemon and the watcher without the
//! desktop app, so they also work on machines without a screen (e.g.
//! Ubuntu). It depends only on [`kantoku_core`] — no tauri.
//!
//! ```text
//! kantoku daemon run|start|stop|status [--db PATH] [--state-dir DIR]
//! kantoku daemon install|uninstall      (macOS launchd)
//! kantoku watch --root REPO [--once | --interval 15m] [--scenario ID] [--force] [--no-model] [--json]
//! kantoku watch --root REPO --stop [--scenario ID]
//! kantoku status --root REPO [--json]
//! kantoku rehearse --root REPO SCENARIO [--persona ID] [--force] [--json]
//! kantoku spike run --root REPO [SPIKE] [--force] [--json]
//! kantoku fix --root REPO [--scenario ID] [--dry-run] [--yes] [--max-retries N] [--worker KIND] [--json]
//! kantoku auto-fix [--root REPO] --enable [--worker KIND] [--max-retries N] | --disable | --release SCENARIO | --resume
//! kantoku build-info [--json]
//! ```
//!
//! The watch reads the repository's Daihon script with `daihon-core` and
//! verifies the `[auto]` checks in three tiers (re-run script → judge model →
//! strong model); see `kantoku_core::watch::verify`. `--no-model` calls no
//! model at all. The strong model is an agent CLI chosen with
//! `KANTOKU_STRONG_MODEL` (`claude` (default) | `codex` | `agy` | `none` |
//! `cmd:<command line>` — an external command in place of a model).
//! The developer of `kantoku fix` is chosen the same way with `KANTOKU_WORKER`
//! or `--worker`.
//!
//! `kantoku watch` needs only the repository: no database, no project
//! registration, no app. Its state lives in `<REPO>/.kantoku/`. With
//! `--interval`, a running daemon takes the periodic watch over (one daemon
//! for plan runs and watches); otherwise the loop runs in the foreground.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use clap::{Args, Parser, Subcommand};
use kantoku_core::daemon::{self, DaemonClient, DaemonLaunch, DaemonStatus, LaunchdConfig};
use kantoku_core::settings::ExecutionMode;
use kantoku_core::workers::{WorkerKind, WorkerRunner};
use kantoku_core::watch::host::WatchSpec;
use kantoku_core::watch::{
    self, format_interval, CheckResult, ScheduleOwner, TickOutcome, WatchRunner, WatchStatus,
    WatchTarget, WatchVerdict, Watcher,
};

pub use kantoku_core::watch::host::default_runner;

mod agents;
mod auto_fix_cmd;
pub mod build_info;
mod extra;
mod investigate_cmd;
mod source_hash;
// 見本の写しの先行調査の期限が近くないかの確かめ。`tests/` の結合テストより先に回るよう、ライブラリの
// テストに置く（期限の値に頼る結合テストが先に落ちると、cargo test がそこで止まり、当たったファイルが出ないため）。
#[cfg(test)]
mod example_deadlines;

/// Exit code: success.
pub const EXIT_OK: i32 = 0;
/// Exit code: the command ran but failed (or a watch found failures).
pub const EXIT_FAILED: i32 = 1;
/// Exit code: bad usage.
pub const EXIT_USAGE: i32 = 2;
/// Exit code: `daemon status` — the daemon is not running.
pub const EXIT_NOT_RUNNING: i32 = 3;
/// Exit code: `watch` — no watch implementation is connected (nothing ran).
pub const EXIT_NOT_CONNECTED: i32 = 4;
/// Exit code: an agent run was not started because a condition is not met
/// (`rehearse` before the auto checks pass, an overdue `spike run`, a declined `fix`…).
pub const EXIT_REFUSED: i32 = 5;

/// How the CLI was asked to run the watch (passed to [`RunnerFactory`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnerConfig {
    /// `--no-model`.
    pub no_model: bool,
    /// `--rehearse`: Yakusha rehearses after the checks (default runner only).
    pub rehearse: bool,
}

/// Builds the [`WatchRunner`] for `kantoku watch` (tests inject mocks).
pub type RunnerFactory = Arc<dyn Fn(&RunnerConfig) -> Arc<dyn WatchRunner> + Send + Sync>;

/// Which agent an agent run needs (see [`AgentFactory`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentRole {
    /// The strong model: Yakusha (`rehearse`) and spike runs. Chosen with
    /// `KANTOKU_STRONG_MODEL` by default.
    Strong,
    /// The developer of `kantoku fix` (`--worker`).
    Developer(WorkerKind),
    /// The developer of `kantoku fix` as an external command
    /// (`--worker cmd:<command line>`; the line after `cmd:`).
    DeveloperCommand(String),
}

/// Builds the agent CLI for an agent run (tests inject mocks).
pub type AgentFactory = Arc<dyn Fn(AgentRole) -> Result<Arc<dyn WorkerRunner>, String> + Send + Sync>;

/// Asks the person whether to go on (`kantoku fix` without `--yes`).
pub type ConfirmFn = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Dependencies the CLI can be given (tests swap them out).
#[derive(Clone, Default)]
pub struct CliDeps {
    /// `None` = [`default_runner`]: the daihon-core runner (strong model from
    /// `KANTOKU_STRONG_MODEL`).
    pub runner_factory: Option<RunnerFactory>,
    /// `None` = the agent CLIs from the default worker settings
    /// (`KANTOKU_STRONG_MODEL` for [`AgentRole::Strong`]).
    pub agent_factory: Option<AgentFactory>,
    /// `None` = read a line from stdin (`y` / `yes` goes on).
    pub confirm: Option<ConfirmFn>,
}

impl CliDeps {
    pub fn with_runner(factory: RunnerFactory) -> Self {
        Self {
            runner_factory: Some(factory),
            ..Default::default()
        }
    }

    pub fn with_agents(mut self, factory: AgentFactory) -> Self {
        self.agent_factory = Some(factory);
        self
    }

    pub fn with_confirm(mut self, confirm: ConfirmFn) -> Self {
        self.confirm = Some(confirm);
        self
    }

    fn agent(&self, role: AgentRole) -> Result<Arc<dyn WorkerRunner>, String> {
        if let Some(f) = &self.agent_factory {
            return f(role);
        }
        let workers = kantoku_core::settings::WorkerSettings::default();
        match role {
            AgentRole::Strong => {
                let env = kantoku_core::watch::host::STRONG_MODEL_ENV;
                match kantoku_core::watch::host::strong_choice_from_env()? {
                    Some(choice) => choice.runner(&workers),
                    None => Err(format!(
                        "強いモデルがありません（{env}={}）。claude・codex・agy・cmd:<コマンド行> のどれかを選んでください",
                        std::env::var(env).unwrap_or_default().trim()
                    )),
                }
            }
            AgentRole::Developer(kind) => kantoku_core::workers::WorkerSet::from_settings(&workers)
                .get(kind)
                .ok_or_else(|| format!("開発役 {kind} がありません")),
            AgentRole::DeveloperCommand(line) => kantoku_core::workers::AgentChoice::Command(line).runner(&workers),
        }
    }

    fn confirm(&self, question: &str, out: &mut dyn Write) -> bool {
        if let Some(c) = &self.confirm {
            return c(question);
        }
        let _ = write!(out, "{question} [y/N] ");
        let _ = out.flush();
        let mut line = String::new();
        if std::io::stdin().read_line(&mut line).is_err() {
            return false;
        }
        matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
    }

    fn runner(&self, cfg: &RunnerConfig) -> Arc<dyn WatchRunner> {
        match &self.runner_factory {
            Some(f) => f(cfg),
            None => default_runner(
                &WatchSpec {
                    root: PathBuf::new(),
                    scenario: None,
                    interval_secs: 0,
                    skip_unchanged: true,
                    no_model: cfg.no_model,
                    rehearse: cfg.rehearse,
                },
                &kantoku_core::settings::WorkerSettings::default(),
            ),
        }
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "kantoku",
    version,
    about = "Kantoku headless CLI: the background daemon and the watcher, without the desktop app"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// The background daemon (autonomous plan runs and periodic watches).
    Daemon {
        #[command(subcommand)]
        action: DaemonCommand,
    },
    /// Run the watcher on a repository once or periodically (no DB / app needed).
    Watch(WatchArgs),
    /// Show the watch state of a repository.
    Status(StatusArgs),
    /// Show the commit and source hash this binary was built from, and whether
    /// the source now (or $KANTOKU_BUILD_SOURCE) has the same contents.
    BuildInfo(build_info::BuildInfoArgs),
    #[command(flatten)]
    Extra(extra::ExtraCommand),
}

/// Where to find the daemon from `watch` / `status`.
#[derive(Debug, Clone, Args)]
struct DaemonRef {
    /// Daemon database (only used to derive the daemon state dir).
    #[arg(long, value_name = "PATH")]
    db: Option<PathBuf>,
    /// Daemon state directory (default: $KANTOKU_STATE_DIR, else `<database dir>/state`).
    #[arg(long = "daemon-state-dir", value_name = "DIR")]
    daemon_state_dir: Option<PathBuf>,
}

impl DaemonRef {
    fn state_dir(&self) -> PathBuf {
        daemon::resolve_daemon_paths(self.db.clone(), self.daemon_state_dir.clone()).1
    }
}

#[derive(Debug, Clone, Args)]
struct WatchArgs {
    /// Repository to watch (state goes to <ROOT>/.kantoku/). Default: the
    /// current directory.
    #[arg(long, value_name = "DIR", default_value = ".")]
    root: PathBuf,
    /// Run one watch and exit (the default).
    #[arg(long, conflicts_with_all = ["interval", "stop"])]
    once: bool,
    /// Watch periodically, e.g. 1m, 15m, 1h (at least 1m). A running daemon
    /// takes it over unless --foreground is given.
    #[arg(long, value_name = "DURATION", conflicts_with = "stop")]
    interval: Option<String>,
    /// Limit the watch to one scenario.
    #[arg(long, value_name = "ID")]
    scenario: Option<String>,
    /// Run even if the code is unchanged since the last completed watch.
    #[arg(long)]
    force: bool,
    /// With --interval: run the loop in this process even if a daemon runs.
    #[arg(long, requires = "interval")]
    foreground: bool,
    /// Stop the periodic watch of this repository (daemon or foreground).
    #[arg(long)]
    stop: bool,
    /// Call no model (neither the judge model nor the strong model): re-run
    /// scripts and decide with the built-in heuristic only; checks that need
    /// a model are reported as `needs_model` and left unchanged.
    #[arg(long)]
    no_model: bool,
    /// After the checks, let Yakusha rehearse each scenario whose auto checks
    /// all passed (needs a strong model; never with --no-model). Default: as
    /// `<ROOT>/.kantoku/rehearse.json` says (off).
    #[arg(long, conflicts_with = "no_model")]
    rehearse: bool,
    /// Verify scenarios whose dependencies (`after:`) are not met yet too,
    /// instead of reporting them as not verified (only with a one-off watch;
    /// e.g. to see where an unfinished testbed stops).
    #[arg(long, conflicts_with_all = ["interval", "stop"])]
    ignore_dependencies: bool,
    /// Re-run the current re-run scripts only and record nothing: no model,
    /// no writes to the script directory or `.kantoku/`, no watch lock (for
    /// a developer to check before saying it is done). Prints passed /
    /// failed (one-line reason) / not run (why) per check; exits non-zero
    /// when a check failed.
    #[arg(long, conflicts_with_all = ["interval", "stop", "rehearse"])]
    no_record: bool,
    /// Print results as JSON.
    #[arg(long)]
    json: bool,
    #[command(flatten)]
    daemon: DaemonRef,
}

#[derive(Debug, Clone, Args)]
struct StatusArgs {
    /// Repository whose watch state to show.
    #[arg(long, value_name = "DIR", default_value = ".")]
    root: PathBuf,
    #[arg(long)]
    json: bool,
    #[command(flatten)]
    daemon: DaemonRef,
}

#[derive(Debug, Clone, Args)]
struct DaemonPaths {
    /// SQLite database (default: $KANTOKU_DB_PATH, else the desktop app's database).
    #[arg(long, value_name = "PATH")]
    db: Option<PathBuf>,
    /// Daemon state directory holding kantokud.sock / .pid / .log
    /// (default: $KANTOKU_STATE_DIR, else `<database dir>/state`).
    #[arg(long, value_name = "DIR")]
    state_dir: Option<PathBuf>,
    /// Directory of the launchd plist (default: $KANTOKU_LAUNCH_AGENTS_DIR,
    /// else ~/Library/LaunchAgents). macOS only.
    #[arg(long, value_name = "DIR")]
    launch_agents_dir: Option<PathBuf>,
}

impl DaemonPaths {
    fn resolve(&self) -> (PathBuf, PathBuf) {
        daemon::resolve_daemon_paths(self.db.clone(), self.state_dir.clone())
    }

    fn launchd(&self) -> LaunchdConfig {
        let mut cfg = LaunchdConfig::from_env();
        if let Some(dir) = &self.launch_agents_dir {
            cfg.plist_path = Some(dir.join(format!("{}.plist", cfg.label)));
        }
        cfg
    }
}

#[derive(Debug, Subcommand)]
enum DaemonCommand {
    /// Run the daemon in the foreground (what launchd and `start` execute).
    Run {
        #[command(flatten)]
        paths: DaemonPaths,
    },
    /// Start the daemon in the background (no-op when it already runs).
    Start {
        #[command(flatten)]
        paths: DaemonPaths,
        #[arg(long)]
        json: bool,
    },
    /// Ask the running daemon to shut down.
    Stop {
        #[command(flatten)]
        paths: DaemonPaths,
        #[arg(long)]
        json: bool,
    },
    /// Show whether the daemon runs (exit 0) or not (exit 3).
    Status {
        #[command(flatten)]
        paths: DaemonPaths,
        #[arg(long)]
        json: bool,
    },
    /// Register the daemon as a launchd user agent and load it (macOS).
    Install {
        #[command(flatten)]
        paths: DaemonPaths,
        #[arg(long)]
        json: bool,
    },
    /// Unload and remove the launchd user agent, then stop the daemon (macOS).
    Uninstall {
        #[command(flatten)]
        paths: DaemonPaths,
        #[arg(long)]
        json: bool,
    },
}

/// Parse `args` (including the program name) and run the command. Returns
/// the process exit code.
pub fn run<I, T>(args: I, deps: &CliDeps, out: &mut dyn Write, err: &mut dyn Write) -> i32
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let cli = match Cli::try_parse_from(args) {
        Ok(c) => c,
        Err(e) => {
            let code = if e.use_stderr() { EXIT_USAGE } else { EXIT_OK };
            let rendered = e.render().to_string();
            if e.use_stderr() {
                let _ = write!(err, "{rendered}");
            } else {
                let _ = write!(out, "{rendered}");
            }
            return code;
        }
    };
    match cli.command {
        Command::Daemon { action } => run_daemon(action, out, err),
        Command::Watch(args) => run_watch(&args, deps, out, err),
        Command::Status(args) => run_status(&args, out, err),
        Command::BuildInfo(args) => build_info::run(&args, out, err),
        Command::Extra(cmd) => extra::run(cmd, deps, out, err),
    }
}

// ---------------------------------------------------------------------------
// kantoku daemon …
// ---------------------------------------------------------------------------

fn current_launch() -> Result<DaemonLaunch, String> {
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    Ok(DaemonLaunch::cli(exe))
}

fn run_daemon(action: DaemonCommand, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let mode = ExecutionMode::default();
    let result: Result<(DaemonStatus, bool), String> = match &action {
        DaemonCommand::Run { paths } => {
            let (db, state_dir) = paths.resolve();
            let shutdown = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            // 実行ファイルが新しくなったら、修正ループを回していない合間に新しい実行ファイルで起き直す。
            let mut opts = daemon::DaemonOptions::new(&db, &state_dir).with_restart_on_new_binary(true);
            if let Ok(exe) = std::env::current_exe() {
                opts = opts.with_fix_exe(exe);
            }
            return match daemon::serve_with(opts, shutdown) {
                Ok(()) => EXIT_OK,
                Err(e) => {
                    let _ = writeln!(err, "kantoku daemon: {e}");
                    EXIT_FAILED
                }
            };
        }
        DaemonCommand::Start { paths, json } => {
            let (db, state_dir) = paths.resolve();
            if let Some((_, pid)) = live_daemon(&state_dir) {
                // One daemon per state dir: never start a second one.
                let status = daemon::inspect_status_with(&state_dir, mode, &paths.launchd());
                if *json {
                    let mut v = serde_json::to_value(&status).unwrap_or_default();
                    v["already_running"] = serde_json::json!(true);
                    let _ = writeln!(out, "{}", serde_json::to_string_pretty(&v).unwrap_or_default());
                } else {
                    let _ = writeln!(out, "デーモンはすでに動いています (pid {pid})。2 本目は起動しません。");
                    print_daemon_status(&status, out);
                }
                return EXIT_OK;
            }
            current_launch()
                .and_then(|launch| daemon::start_daemon_with(&launch, &db, &state_dir, mode, &paths.launchd()))
                .map(|s| (s, *json))
        }
        DaemonCommand::Stop { paths, json } => {
            let (_, state_dir) = paths.resolve();
            daemon::stop_daemon_with(&state_dir, mode, &paths.launchd()).map(|s| (s, *json))
        }
        DaemonCommand::Status { paths, json } => {
            let (_, state_dir) = paths.resolve();
            Ok((daemon::inspect_status_with(&state_dir, mode, &paths.launchd()), *json))
        }
        DaemonCommand::Install { paths, json } => {
            let (db, state_dir) = paths.resolve();
            current_launch()
                .and_then(|launch| daemon::install_daemon_with(&launch, &db, &state_dir, mode, &paths.launchd()))
                .map(|s| (s, *json))
        }
        DaemonCommand::Uninstall { paths, json } => {
            let (_, state_dir) = paths.resolve();
            daemon::uninstall_daemon_with(&state_dir, mode, &paths.launchd()).map(|s| (s, *json))
        }
    };
    let (status, json) = match result {
        Ok(v) => v,
        Err(e) => {
            let _ = writeln!(err, "kantoku daemon: {e}");
            return EXIT_FAILED;
        }
    };
    if json {
        let _ = writeln!(out, "{}", serde_json::to_string_pretty(&status).unwrap_or_default());
    } else {
        print_daemon_status(&status, out);
    }
    match action {
        DaemonCommand::Status { .. } if !status.running => EXIT_NOT_RUNNING,
        DaemonCommand::Stop { .. } | DaemonCommand::Uninstall { .. } if status.running => {
            let _ = writeln!(err, "kantoku daemon: デーモンがまだ応答しています");
            EXIT_FAILED
        }
        _ => EXIT_OK,
    }
}

fn print_daemon_status(s: &DaemonStatus, out: &mut dyn Write) {
    let state_dir = std::path::Path::new(&s.socket_path)
        .parent()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    if s.running {
        let _ = writeln!(out, "デーモン: 稼働中 (pid {})", s.pid.map(|p| p.to_string()).unwrap_or_default());
    } else {
        let _ = writeln!(out, "デーモン: 停止中");
    }
    let _ = writeln!(out, "  状態フォルダ: {state_dir}");
    let _ = writeln!(out, "  ソケット:     {}", s.socket_path);
    let _ = writeln!(out, "  ログ:         {}", s.log_path);
    if s.running {
        let plans = if s.running_plans.is_empty() {
            "なし".to_string()
        } else {
            s.running_plans.join(", ")
        };
        let _ = writeln!(out, "  実行中のプラン: {plans}");
        if let Some(bin) = &s.daemon_binary_path {
            let _ = writeln!(out, "  起動元:       {bin}");
        }
    }
    match (&s.plist_path, s.installed) {
        (Some(p), true) => {
            let _ = writeln!(out, "  launchd:      登録済み ({p})");
        }
        (Some(p), false) => {
            let _ = writeln!(out, "  launchd:      未登録 ({p})");
        }
        (None, _) => {}
    }
    if let Some(e) = &s.last_error {
        let _ = writeln!(out, "  注意: {e}");
    }
    if let Some(af) = &s.auto_fix {
        let _ = write!(out, "{}", af.render_text());
    }
}

// ---------------------------------------------------------------------------
// kantoku watch / status
// ---------------------------------------------------------------------------

fn resolve_root(raw: &Path, err: &mut dyn Write) -> Option<PathBuf> {
    match kantoku_core::normalize_dir_path(&raw.to_string_lossy()) {
        Some(p) => Some(std::fs::canonicalize(&p).unwrap_or(p)),
        None => {
            let _ = writeln!(err, "kantoku: リポジトリのフォルダがありません: {}", raw.display());
            None
        }
    }
}

/// The daemon at `state_dir`, if one answers.
fn live_daemon(state_dir: &Path) -> Option<(DaemonClient, u32)> {
    let client = DaemonClient::new(state_dir);
    let pid = client.ping().ok()?.0;
    Some((client, pid))
}

fn exit_for(outcome: &TickOutcome) -> i32 {
    match outcome {
        TickOutcome::Ran { report } => match report.verdict {
            WatchVerdict::Passed => EXIT_OK,
            WatchVerdict::NotConnected => EXIT_NOT_CONNECTED,
            WatchVerdict::Failed | WatchVerdict::Error => EXIT_FAILED,
        },
        TickOutcome::SkippedUnchanged { .. } | TickOutcome::SkippedLocked { .. } => EXIT_OK,
    }
}

/// `kantoku watch --json`: the tick outcome plus, at the top level,
/// `skipped_run` (the code was unchanged, nothing ran), `model_calls` and the
/// per-check results `checks` (`passed`・`failed`・`skipped`・`needs_model`・
/// `stale_script`・`kept`・`error`).
pub fn outcome_json(outcome: &TickOutcome) -> serde_json::Value {
    let mut v = serde_json::to_value(outcome).unwrap_or_default();
    v["skipped_run"] = serde_json::json!(!matches!(outcome, TickOutcome::Ran { .. }));
    let verify = match outcome {
        TickOutcome::Ran { report } => report.verify.as_ref(),
        _ => None,
    };
    v["model_calls"] = serde_json::json!(verify.map(|s| s.model_calls).unwrap_or(0));
    v["checks"] = serde_json::to_value(verify.map(|s| s.checks.clone()).unwrap_or_default()).unwrap_or_default();
    v
}

fn print_outcome(outcome: &TickOutcome, json: bool, out: &mut dyn Write) {
    if json {
        let _ = writeln!(out, "{}", serde_json::to_string(&outcome_json(outcome)).unwrap_or_default());
        return;
    }
    let now = chrono_now();
    match outcome {
        TickOutcome::Ran { report } => {
            // 中の仕組みの名前（`report.runner`）は出さない（`--json` には残る）。
            // 名指ししたシナリオを依存のせいで 1 つも確かめなかったときは、合格とも不合格とも書かない。
            let label = if dependency_skip(outcome).is_some() { "確かめていない" } else { report.verdict.label_ja() };
            let _ = writeln!(out, "[{now}] {label}: {}", report.summary);
            if let Some(line) = &report.changed_during {
                let _ = writeln!(out, "    {line}");
            }
            if let Some(v) = &report.verify {
                for (i, c) in v.checks.iter().enumerate() {
                    let _ = writeln!(
                        out,
                        "    {}/{}: {}{}{}",
                        c.scenario,
                        c.check,
                        c.result.label_ja(),
                        c.summary.as_deref().map(|s| format!(" — {s}")).unwrap_or_default(),
                        c.diagnosis.as_deref().map(|s| format!("（診断: {s}）")).unwrap_or_default()
                    );
                    if let Some(p) = c.repair.as_ref().and_then(|r| r.previous.as_deref()) {
                        let _ = writeln!(out, "      古い再実行用スクリプトは {p} に退避した");
                    }
                    // そのシナリオのチェックの最後に、詰まりの知らせを抑えたことを 1 行。
                    let last_of_scenario = v.checks.get(i + 1).is_none_or(|n| n.scenario != c.scenario);
                    if last_of_scenario {
                        for h in v.stuck_held.iter().filter(|h| h.scenario == c.scenario) {
                            let _ = writeln!(out, "    {}", stuck_held_line(h));
                        }
                    }
                }
                for h in v.stuck_held.iter().filter(|h| !v.checks.iter().any(|c| c.scenario == h.scenario)) {
                    let _ = writeln!(out, "    {}", stuck_held_line(h));
                }
                for n in &v.not_verified {
                    let _ = writeln!(out, "    {}: 確かめていない — {}", n.scenario, n.reason);
                }
                if let Some(line) = v.real_model_line() {
                    let _ = writeln!(out, "    {line}");
                }
            } else if report.verdict == WatchVerdict::Failed {
                if let Some(d) = &report.details {
                    for line in d.lines() {
                        let _ = writeln!(out, "    {line}");
                    }
                }
            }
        }
        other => {
            let _ = writeln!(out, "[{now}] {}", other.summary_ja());
        }
    }
}

/// The line telling that the watch held back a stuck notice for a scenario
/// (an untriaged stuck finding from the watch is still waiting).
fn stuck_held_line(h: &kantoku_core::watch::StuckHeld) -> String {
    format!(
        "{}: 仕分けていない「止まっている」の発見（{}）があるので、新しい知らせは出していない（triage.md で仕分けるまで増やさない）",
        h.scenario,
        h.findings.join("・")
    )
}

/// The first scenario with a failed check in a one-off watch (`None` when
/// no check failed).
fn first_failed_scenario(outcome: &TickOutcome) -> Option<&str> {
    let TickOutcome::Ran { report } = outcome else {
        return None;
    };
    report
        .verify
        .as_ref()?
        .checks
        .iter()
        .find(|c| c.result == CheckResult::Failed)
        .map(|c| c.scenario.as_str())
}

/// Quote `s` for a POSIX shell when it is not made of plain characters only.
fn shell_word(s: &str) -> String {
    let plain = !s.is_empty()
        && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:=@%+,".contains(c));
    if plain {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// The lines printed at the end of a one-off watch that ended with a failed
/// check: the fix loop of the first failing scenario and the page, as commands
/// to type in the same folder (Issue #26). Nothing when no check failed.
/// The scenario named with `--scenario` that a one-off watch did not verify
/// at all because its dependencies are not met (`None` otherwise).
fn dependency_skip(outcome: &TickOutcome) -> Option<&kantoku_core::watch::ScenarioNote> {
    let TickOutcome::Ran { report } = outcome else {
        return None;
    };
    report.scenario.as_ref()?;
    let v = report.verify.as_ref()?;
    if !v.skipped_for_dependencies() {
        return None;
    }
    v.not_verified.first()
}

fn next_step_lines(outcome: &TickOutcome, root_arg: &Path, root: &Path) -> Vec<String> {
    // `--root` を省いた（カレントディレクトリの）ときは、そのまま打てる短い形にする。
    let explicit = root_arg != Path::new(".");
    let root_s = shell_word(&root.to_string_lossy());
    let fix_root = if explicit { format!(" --root {root_s}") } else { String::new() };
    if let Some(note) = dependency_skip(outcome) {
        // 依存のせいで確かめなかった: 依存ごとに通っていないものと、依存を無視して確かめる打ち方。
        let mut lines = vec![format!("{} を確かめていません（依存が満たされていない）:", note.scenario)];
        for u in &note.unmet {
            lines.push(format!("  依存 {} の通っていないもの: {}", u.dependency, u.not_passed.join(", ")));
        }
        lines.push("次に打つコマンド:".to_string());
        lines.push(format!(
            "  依存を無視して確かめる: kantoku watch{fix_root} --once --scenario {} --ignore-dependencies",
            shell_word(&note.scenario)
        ));
        return lines;
    }
    let Some(sid) = first_failed_scenario(outcome) else {
        return Vec::new();
    };
    let view_root = if explicit { format!(" --workdir {root_s}") } else { String::new() };
    vec![
        "次に打つコマンド:".to_string(),
        format!("  落ちたシナリオを作らせる: kantoku fix{fix_root} --scenario {}", shell_word(sid)),
        format!("  ページで見る: daihon view{view_root} --serve"),
    ]
}

fn chrono_now() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

fn run_watch(args: &WatchArgs, deps: &CliDeps, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let Some(root) = resolve_root(&args.root, err) else {
        return EXIT_USAGE;
    };
    let target = WatchTarget::new(&root, args.scenario.clone());
    let daemon_state = args.daemon.state_dir();

    if args.stop {
        return stop_watch(&target, &daemon_state, out, err);
    }
    if args.no_record {
        return run_watch_no_record(&root, args, out, err);
    }

    let runner = deps.runner(&RunnerConfig {
        no_model: args.no_model,
        rehearse: args.rehearse,
    });
    let watcher = Watcher::new(target.clone(), runner)
        .skip_unchanged(!args.force)
        .ignore_dependencies(args.ignore_dependencies);
    let stderr_lock = Mutex::new(());
    let progress = |line: &str| {
        let _g = stderr_lock.lock();
        eprintln!("  │ {line}");
    };

    let Some(raw_interval) = &args.interval else {
        // --once (default)
        return match watcher.tick(&progress) {
            Ok(outcome) => {
                print_outcome(&outcome, args.json, out);
                if !args.json {
                    let lines = next_step_lines(&outcome, &args.root, &root);
                    if !lines.is_empty() {
                        let _ = writeln!(out);
                        for line in lines {
                            let _ = writeln!(out, "{line}");
                        }
                    }
                }
                exit_for(&outcome)
            }
            Err(e) => {
                let _ = writeln!(err, "kantoku watch: {e}");
                EXIT_FAILED
            }
        };
    };
    let interval = match watch::parse_watch_interval(raw_interval) {
        Ok(d) => d,
        Err(e) => {
            let _ = writeln!(err, "kantoku watch: {e}");
            return EXIT_USAGE;
        }
    };

    if !args.foreground {
        if let Some((client, pid)) = live_daemon(&daemon_state) {
            let spec = WatchSpec {
                root: root.clone(),
                scenario: target.scenario.clone(),
                interval_secs: interval.as_secs(),
                skip_unchanged: !args.force,
                no_model: args.no_model,
                rehearse: args.rehearse,
            };
            return match client.watch_add(spec) {
                Ok(info) => {
                    if args.json {
                        let _ = writeln!(out, "{}", serde_json::to_string(&info).unwrap_or_default());
                    } else {
                        let _ = writeln!(
                            out,
                            "デーモン（pid {pid}）が定期見張りを引き受けました: {} を {} ごと{}。\n  次に走る時刻: {}\n  状況: kantoku status --root {}\n  停止: kantoku watch --root {} --stop",
                            root.display(),
                            format_interval(interval),
                            if args.no_model { "（モデルなし）" } else { "" },
                            info.next_run_at.as_deref().unwrap_or("まもなく"),
                            root.display(),
                            root.display()
                        );
                    }
                    EXIT_OK
                }
                Err(e) => {
                    let _ = writeln!(err, "kantoku watch: デーモンに登録できませんでした: {e}");
                    EXIT_FAILED
                }
            };
        }
    }

    // Foreground loop until Ctrl-C or `kantoku watch --stop`.
    let guard = match watcher.acquire_schedule(ScheduleOwner::Foreground, interval) {
        Ok(g) => g,
        Err(e) => {
            let _ = writeln!(err, "kantoku watch: {e}");
            return EXIT_FAILED;
        }
    };
    if !args.json {
        let _ = writeln!(
            out,
            "定期見張りを開始します: {} を {} ごと（停止: Ctrl-C または kantoku watch --root {} --stop）",
            root.display(),
            format_interval(interval),
            root.display()
        );
    }
    watcher.run_scheduled(guard, &|| false, &progress, &mut |result| match result {
        Ok(outcome) => {
            print_outcome(outcome, args.json, out);
            let _ = out.flush();
        }
        Err(e) => {
            let _ = writeln!(err, "kantoku watch: {e}");
        }
    });
    if !args.json {
        let _ = writeln!(out, "定期見張りを停止しました");
    }
    EXIT_OK
}

/// `kantoku watch --no-record`: re-run scripts without touching any record.
fn run_watch_no_record(root: &Path, args: &WatchArgs, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    use kantoku_core::watch::rerun_only;
    let progress = |line: &str| eprintln!("  │ {line}");
    let timeout = kantoku_core::watch::limits::ScriptLimits::load_for_root(root).per_script;
    match rerun_only::rerun_without_record(root, args.scenario.as_deref(), timeout, &progress) {
        Ok(report) => {
            if args.json {
                let _ = writeln!(out, "{}", serde_json::to_string(&report).unwrap_or_default());
            } else {
                let _ = write!(out, "{}", report.render_text());
            }
            if report.failed() > 0 {
                EXIT_FAILED
            } else {
                EXIT_OK
            }
        }
        Err(e) => {
            let _ = writeln!(err, "kantoku watch: {e}");
            EXIT_FAILED
        }
    }
}

fn stop_watch(target: &WatchTarget, daemon_state: &Path, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let mut stopped = Vec::new();
    if let Some((client, pid)) = live_daemon(daemon_state) {
        match client.watch_remove(&target.root, target.scenario.as_deref()) {
            Ok(true) => stopped.push(format!("デーモン（pid {pid}）の定期見張り")),
            Ok(false) => {}
            Err(e) => {
                let _ = writeln!(err, "kantoku watch: デーモンから外せませんでした: {e}");
                return EXIT_FAILED;
            }
        }
    }
    match watch::request_stop(target) {
        Ok(true) if stopped.is_empty() => stopped.push("フォアグラウンドの定期見張り".into()),
        Ok(_) => {}
        Err(e) => {
            let _ = writeln!(err, "kantoku watch: {e}");
            return EXIT_FAILED;
        }
    }
    if stopped.is_empty() {
        let _ = writeln!(out, "止める定期見張りはありませんでした（{}）", target.root.display());
    } else {
        let _ = writeln!(out, "停止しました: {}（{}）", stopped.join("、"), target.root.display());
    }
    EXIT_OK
}

/// The periodic watches of one repository, from its scheduler files and the
/// daemon's list: is one registered, its interval, the next and last run.
pub fn periodic_json(st: &WatchStatus, hosted: &[kantoku_core::watch::host::HostedWatchInfo]) -> serde_json::Value {
    let root = Path::new(&st.root);
    let same_root = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()) == root;
    let mut watches = Vec::new();
    let mut seen_keys = Vec::new();
    for t in &st.targets {
        let daemon_spec = hosted
            .iter()
            .find(|h| same_root(&h.spec.root) && h.spec.target().key() == t.key);
        if t.schedule.is_none() && daemon_spec.is_none() {
            continue;
        }
        seen_keys.push(t.key.clone());
        let interval_secs = t
            .schedule
            .as_ref()
            .map(|s| s.interval_secs)
            .or(daemon_spec.map(|h| h.spec.interval_secs))
            .unwrap_or(0);
        let owner = match (&t.schedule, daemon_spec) {
            (Some(s), _) => serde_json::to_value(s.owner).unwrap_or_default(),
            (None, Some(_)) => serde_json::json!("daemon"),
            (None, None) => serde_json::Value::Null,
        };
        watches.push(serde_json::json!({
            "key": t.key,
            "scenario": t.scenario,
            "owner": owner,
            "pid": t.schedule.as_ref().map(|s| s.pid),
            "active": t.schedule.is_some(),
            "interval": format_interval(std::time::Duration::from_secs(interval_secs)),
            "interval_secs": interval_secs,
            "no_model": daemon_spec.map(|h| h.spec.no_model),
            "next_run_at": t.schedule.as_ref().and_then(|s| s.next_run_at.clone())
                .or_else(|| daemon_spec.and_then(|h| h.next_run_at.clone())),
            "last_run_at": t.last_tick_at,
            "last_run_by": t.last_tick_by,
            "last_run_outcome": t.last_tick_outcome,
            "error": daemon_spec.and_then(|h| h.error.clone()),
        }));
    }
    // Registered with the daemon but never ticked here yet.
    for h in hosted.iter().filter(|h| same_root(&h.spec.root)) {
        let key = h.spec.target().key();
        if seen_keys.contains(&key) {
            continue;
        }
        watches.push(serde_json::json!({
            "key": key,
            "scenario": h.spec.scenario,
            "owner": "daemon",
            "pid": null,
            "active": h.active,
            "interval": format_interval(std::time::Duration::from_secs(h.spec.interval_secs)),
            "interval_secs": h.spec.interval_secs,
            "no_model": h.spec.no_model,
            "next_run_at": h.next_run_at,
            "last_run_at": h.last_tick_at,
            "last_run_by": h.last_tick_at.as_ref().map(|_| "daemon"),
            "last_run_outcome": null,
            "error": h.error,
        }));
    }
    serde_json::json!({ "registered": !watches.is_empty(), "watches": watches })
}

fn run_status(args: &StatusArgs, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let Some(root) = resolve_root(&args.root, err) else {
        return EXIT_USAGE;
    };
    let st = watch::status(&root);
    let daemon = live_daemon(&args.daemon.state_dir());
    let daemon_pid = daemon.as_ref().map(|(_, pid)| *pid);
    let hosted = daemon.and_then(|(c, _)| c.watch_list().ok()).unwrap_or_default();
    let periodic = periodic_json(&st, &hosted);
    if args.json {
        let mut v = serde_json::to_value(&st).unwrap_or_default();
        v["daemon_pid"] = serde_json::json!(daemon_pid);
        v["periodic"] = periodic;
        let _ = writeln!(out, "{}", serde_json::to_string_pretty(&v).unwrap_or_default());
        return EXIT_OK;
    }
    print_status(&st, daemon_pid, out);
    if periodic["registered"] == false {
        let _ = writeln!(out, "  定期の見張り: 登録されていません");
    }
    EXIT_OK
}

fn print_status(st: &WatchStatus, daemon_pid: Option<u32>, out: &mut dyn Write) {
    let _ = writeln!(out, "見張りの状況: {}", st.root);
    let _ = writeln!(out, "  状態フォルダ: {}", st.state_dir);
    if !st.initialized {
        let _ = writeln!(
            out,
            "  まだ見張っていません（開始: kantoku watch --root {} --once）",
            st.root
        );
    }
    let running = match st.running_now {
        None => "いいえ".to_string(),
        Some(Some(pid)) => format!("はい（pid {pid}）"),
        Some(None) => "はい".to_string(),
    };
    let _ = writeln!(out, "  いま実行中: {running}");
    let _ = writeln!(out, "  コードの指紋: {}", st.current_fingerprint);
    for t in &st.targets {
        let label = t.scenario.as_deref().map(|s| format!("シナリオ {s}")).unwrap_or_else(|| "全体".into());
        let _ = writeln!(out, "  [{label}]");
        match &t.last_report {
            Some(r) => {
                let _ = writeln!(
                    out,
                    "    前回: {} {}（{}）— {}",
                    r.finished_at,
                    r.verdict.label_ja(),
                    r.runner,
                    r.summary
                );
            }
            None => {
                let _ = writeln!(out, "    前回: なし");
            }
        }
        let changed = match t.changed_since_last_run {
            Some(true) => "あり（次回は実行します）",
            Some(false) => "なし（次回は飛ばします。--force で実行）",
            None => "不明（完了した見張りがまだありません）",
        };
        let _ = writeln!(out, "    前回からのコード変更: {changed}");
        if let Some(at) = &t.last_tick_at {
            let _ = writeln!(
                out,
                "    最後に走った: {at}（{}、{}）",
                t.last_tick_by.map(|b| b.label_ja()).unwrap_or("不明"),
                match t.last_tick_outcome.as_deref() {
                    Some("skipped_unchanged") => "コードが変わっていないため飛ばした",
                    _ => "見張りを実行",
                }
            );
        }
        let _ = writeln!(
            out,
            "    実行 {} 回 / 飛ばし {} 回{}",
            t.runs,
            t.skips,
            t.last_skipped_at
                .as_deref()
                .map(|s| format!("（最後に飛ばした: {s}）"))
                .unwrap_or_default()
        );
        match &t.schedule {
            Some(s) => {
                let owner = match s.owner {
                    ScheduleOwner::Daemon => "デーモン",
                    ScheduleOwner::Foreground => "フォアグラウンド",
                };
                let _ = writeln!(
                    out,
                    "    定期実行: {owner}（pid {}）{} ごと / 次回 {}",
                    s.pid,
                    format_interval(std::time::Duration::from_secs(s.interval_secs)),
                    s.next_run_at.as_deref().unwrap_or("-")
                );
            }
            None => {
                let _ = writeln!(out, "    定期実行: なし");
            }
        }
    }
    match daemon_pid {
        Some(pid) => {
            let _ = writeln!(out, "  デーモン: 稼働中（pid {pid}）");
        }
        None => {
            let _ = writeln!(out, "  デーモン: 停止中");
        }
    }
}


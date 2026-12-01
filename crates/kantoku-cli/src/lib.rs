//! `kantoku` — the headless Kantoku CLI.
//!
//! Runs the one Kantoku background daemon and (from the next commits) the
//! watcher without the desktop app, so they also work on machines without a
//! screen (e.g. Ubuntu). It depends only on [`kantoku_core`] — no tauri.
//!
//! ```text
//! kantoku daemon run|start|stop|status [--db PATH] [--state-dir DIR]
//! kantoku daemon install|uninstall      (macOS launchd)
//! ```

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};
use kantoku_core::daemon::{self, DaemonLaunch, DaemonStatus, LaunchdConfig};
use kantoku_core::settings::ExecutionMode;

/// Exit code: success.
pub const EXIT_OK: i32 = 0;
/// Exit code: the command ran but failed (or a watch found failures).
pub const EXIT_FAILED: i32 = 1;
/// Exit code: bad usage.
pub const EXIT_USAGE: i32 = 2;
/// Exit code: `daemon status` — the daemon is not running.
pub const EXIT_NOT_RUNNING: i32 = 3;

/// Dependencies the CLI can be given (tests swap them out).
#[derive(Clone, Default)]
pub struct CliDeps {}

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
    let _ = deps;
    match cli.command {
        Command::Daemon { action } => run_daemon(action, out, err),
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
            return match daemon::serve(&db, &state_dir, shutdown) {
                Ok(()) => EXIT_OK,
                Err(e) => {
                    let _ = writeln!(err, "kantoku daemon: {e}");
                    EXIT_FAILED
                }
            };
        }
        DaemonCommand::Start { paths, json } => {
            let (db, state_dir) = paths.resolve();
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
}

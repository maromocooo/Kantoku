//! `kantoku auto-fix` — デーモンの自動の修正ループの登録・止まりの解除（daemon-auto-fix）。
//!
//! ```text
//! kantoku auto-fix [--root REPO] --enable [--worker KIND] [--max-retries N]
//! kantoku auto-fix [--root REPO] --disable
//! kantoku auto-fix [--root REPO] --release SCENARIO
//! kantoku auto-fix --resume
//! kantoku auto-fix [--json]                       (いまの様子を見る)
//! ```
//!
//! 登録と数えはデーモンの状態のフォルダに残る（デーモンが動いていなくてもでき、起こし直しても続く）。
//! 上限はオーナーが `<デーモンの状態のフォルダ>/auto-fix.json` に書く。目印 `DAIHON_AGENT` があるときは
//! 書き換えを断る。

use std::io::Write;
use std::path::PathBuf;

use clap::Args;
use kantoku_core::auto_fix;
use kantoku_core::daemon;
use kantoku_core::workers::parse_agent_choice;

use crate::extra::{print_json, CmdResult, Failure};
use crate::{EXIT_OK, EXIT_REFUSED};

#[derive(Debug, Args)]
pub(crate) struct AutoFixArgs {
    /// Repository to enable / disable / release (default: the current directory).
    #[arg(long, value_name = "DIR", default_value = ".")]
    root: PathBuf,
    /// Let the daemon run the fix queue of this repository (within the limits in auto-fix.json).
    #[arg(long, conflicts_with_all = ["disable", "release", "resume"])]
    enable: bool,
    /// Stop running the fix queue of this repository.
    #[arg(long, conflicts_with_all = ["enable", "release", "resume", "worker", "max_retries"])]
    disable: bool,
    /// Reset the failed runs of a scenario to 0 and let it be chosen again.
    #[arg(long, value_name = "SCENARIO", conflicts_with_all = ["enable", "disable", "resume", "worker", "max_retries"])]
    release: Option<String>,
    /// Lift a stop of the whole daemon (worker_failed / agent_limit / tool_stale).
    #[arg(long, conflicts_with_all = ["enable", "disable", "release", "worker", "max_retries"])]
    resume: bool,
    /// With --enable: developer agent passed to the fix loop (claude, codex, agy or cmd:<command line>;
    /// default: the daemon's $KANTOKU_WORKER, else claude).
    #[arg(long, value_name = "KIND", requires = "enable")]
    worker: Option<String>,
    /// With --enable: how many times the developer may try in one fix loop.
    #[arg(long, value_name = "N", requires = "enable")]
    max_retries: Option<u32>,
    /// Daemon state directory (default: $KANTOKU_STATE_DIR, else `<database dir>/state`).
    #[arg(long = "state-dir", value_name = "DIR")]
    state_dir: Option<PathBuf>,
    /// Daemon database (only used to derive the daemon state dir).
    #[arg(long, value_name = "PATH")]
    db: Option<PathBuf>,
    #[arg(long)]
    json: bool,
}

fn root_of(a: &AutoFixArgs) -> Result<PathBuf, Failure> {
    if !a.root.is_dir() {
        return Err(Failure::Usage(format!("--root {} はフォルダではありません", a.root.display())));
    }
    std::fs::canonicalize(&a.root).map_err(|e| Failure::Failed(format!("{} を絶対パスにできません: {e}", a.root.display())))
}

pub(crate) fn run(a: &AutoFixArgs, out: &mut dyn Write, err: &mut dyn Write) -> CmdResult {
    let (_, state_dir) = daemon::resolve_daemon_paths(a.db.clone(), a.state_dir.clone());
    let writes = a.enable || a.disable || a.release.is_some() || a.resume;
    if writes {
        if let Some(why) = auto_fix::refuse_for_agent() {
            let _ = writeln!(err, "kantoku auto-fix: {why}");
            if a.json {
                print_json(out, &serde_json::json!({ "refused": true, "reason": why }));
            }
            return Ok(EXIT_REFUSED);
        }
    }
    if a.enable {
        let root = root_of(a)?;
        if let Some(w) = &a.worker {
            match parse_agent_choice(w) {
                Ok(Some(_)) => {}
                Ok(None) => return Err(Failure::Usage("--worker none では修正ループを回せません".into())),
                Err(e) => return Err(Failure::Usage(format!("--worker は {e}"))),
            }
        }
        let existed = auto_fix::enable(&state_dir, &root, a.worker.clone(), a.max_retries)?;
        let limits = auto_fix::load_limits(&state_dir);
        if a.json {
            print_json(out, &serde_json::json!({ "enabled": root.display().to_string(), "updated": existed, "limits": limits }));
        } else {
            let _ = writeln!(
                out,
                "{}: 自動の修正ループを{}（開発役: {}、試行の上限: {}）",
                root.display(),
                if existed { "有効のまま、設定を書き換えました" } else { "有効にしました" },
                a.worker.as_deref().unwrap_or("デーモンの環境の KANTOKU_WORKER、無ければ既定"),
                a.max_retries.map(|n| n.to_string()).unwrap_or_else(|| "既定".into())
            );
            if limits.is_none() {
                let _ = writeln!(
                    out,
                    "  上限の設定 {} が無い（または runs_per_day・run_time が無い）ので、書くまで回しません",
                    state_dir.join(auto_fix::CONFIG_FILE).display()
                );
            }
            let _ = writeln!(out, "  デーモンは直しを入れません（commit も merge もしない）。直しが残ったら、入れるか戻すまで待ちます");
        }
        return Ok(EXIT_OK);
    }
    if a.disable {
        let root = root_of(a)?;
        let removed = auto_fix::disable(&state_dir, &root)?;
        if a.json {
            print_json(out, &serde_json::json!({ "disabled": root.display().to_string(), "was_enabled": removed }));
        } else if removed {
            let _ = writeln!(out, "{}: 自動の修正ループを無効にしました（回している 1 本は最後まで回ります）", root.display());
        } else {
            let _ = writeln!(out, "{}: もともと有効ではありません", root.display());
        }
        return Ok(EXIT_OK);
    }
    if let Some(sc) = &a.release {
        let root = root_of(a)?;
        let (prev, decisions) = auto_fix::release_with_decisions(&state_dir, &root, sc)?;
        if a.json {
            print_json(
                out,
                &serde_json::json!({
                    "released": sc,
                    "root": root.display().to_string(),
                    "failures_before": prev.map(|p| p.0),
                    "stopped_before": prev.map(|p| p.1),
                    "decisions_released": decisions,
                }),
            );
        } else {
            for d in &decisions {
                let _ = writeln!(
                    out,
                    "{sc}: 判断待ちを外しました（ブランチ {} は残しています。発見 {}）。また回す対象に戻したので、デーモンが次に見るときに、いまの dev から回し直します",
                    d.branch, d.finding
                );
            }
            match prev {
                Some((n, stopped)) => {
                    let _ = writeln!(
                        out,
                        "{sc}: 入れられずに終わった回を {n} から 0 に戻しました{}",
                        if stopped { "。止めを外したので、また選びます" } else { "" }
                    );
                }
                None => {
                    let _ = writeln!(out, "{sc}: 数えはありません（止めてもいません）");
                }
            }
        }
        return Ok(EXIT_OK);
    }
    if a.resume {
        let prev = auto_fix::resume(&state_dir)?;
        if a.json {
            print_json(out, &serde_json::json!({ "resumed": prev.is_some(), "stopped_before": prev }));
        } else {
            match prev {
                Some(s) => {
                    let _ = writeln!(out, "デーモン全体の止まり（{}、{}）を外しました。次に見るときから回します", s.reason, s.at);
                }
                None => {
                    let _ = writeln!(out, "デーモン全体は止まっていません");
                }
            }
        }
        return Ok(EXIT_OK);
    }
    // 書き換えなし: いまの様子。
    let status = match daemon::DaemonClient::new(&state_dir).auto_fix_status() {
        Ok(s) => s,
        Err(_) => auto_fix::offline_status(&state_dir),
    };
    if a.json {
        print_json(out, &serde_json::to_value(&status).unwrap_or_default());
    } else {
        let _ = write!(out, "{}", status.render_text());
    }
    Ok(EXIT_OK)
}

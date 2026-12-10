//! `kantoku investigate` — 止まった行を調べ役に渡し、原因の仕分けを決まった型で受け取る（investigate-command）。
//!
//! ```text
//! kantoku investigate [--root REPO] SCENARIO [--investigator claude|none|cmd:<コマンド行>] [--json]
//! ```
//!
//! 中身は [`kantoku_core::investigate`]。ここは表示（伏せ字にする）と終了コードだけ。

use std::io::Write;
use std::path::PathBuf;

use clap::Args;
use kantoku_core::daemon;
use kantoku_core::investigate::{self, Options, Outcome};
use kantoku_core::redact::Redactor;
use serde_json::{json, Value};

use crate::extra::{check_root, print_json, CmdResult};
use crate::{EXIT_FAILED, EXIT_OK, EXIT_REFUSED, EXIT_USAGE};

#[derive(Debug, Args)]
pub(crate) struct InvestigateArgs {
    /// Repository holding the script (default: the current directory).
    #[arg(long, value_name = "DIR", default_value = ".")]
    root: PathBuf,
    /// Scenario whose stop to investigate.
    #[arg(value_name = "SCENARIO")]
    scenario: String,
    /// Investigator: claude, none or cmd:<command line> (default: $KANTOKU_INVESTIGATOR, else
    /// `investigator` in <daemon state dir>/investigate.json, else claude).
    #[arg(long, value_name = "INVESTIGATOR")]
    investigator: Option<String>,
    /// Daemon state directory holding investigate.json (default: $KANTOKU_STATE_DIR, else `<database dir>/state`).
    #[arg(long = "state-dir", value_name = "DIR")]
    state_dir: Option<PathBuf>,
    #[arg(long)]
    json: bool,
}

pub(crate) fn run(a: &InvestigateArgs, out: &mut dyn Write, err: &mut dyn Write) -> CmdResult {
    let root = check_root(&a.root)?;
    let (_, state_dir) = daemon::resolve_daemon_paths(None, a.state_dir.clone());
    let redactor = Redactor::for_repo(&root);
    let opts = Options { scenario: a.scenario.clone(), investigator: a.investigator.clone(), state_dir };
    match investigate::investigate(&root, &opts) {
        Err(refusal) => {
            let msg = redactor.text(refusal.message());
            let _ = writeln!(err, "kantoku investigate: {msg}");
            if a.json {
                print_json(out, &json!({ "status": "refused", "reason": refusal.code(), "message": msg, "scenario": a.scenario }));
            }
            Ok(match refusal {
                investigate::Refusal::Usage(_) => EXIT_USAGE,
                investigate::Refusal::InsideRun(_) => EXIT_REFUSED,
                _ => EXIT_FAILED,
            })
        }
        Ok(o) => {
            if a.json {
                print_json(out, &outcome_json(&o, &redactor));
            } else {
                print_human(&o, &redactor, out);
            }
            Ok(if o.status == "ok" { EXIT_OK } else { EXIT_FAILED })
        }
    }
}

fn outcome_json(o: &Outcome, r: &Redactor) -> Value {
    let mut v = json!({
        "status": o.status,
        "scenario": o.scenario,
        "file": o.file,
        "missing": o.missing,
        "changed": o.changed,
        "denials": o.denials,
    });
    if let Some(res) = &o.result {
        for k in investigate::REQUIRED_KEYS.iter().chain(investigate::OPTIONAL_KEYS.iter()) {
            if let Some(x) = res.get(*k) {
                v[*k] = x.clone();
            }
        }
    }
    if let Some(e) = &o.error {
        v["error"] = json!(e);
    }
    if o.claude_overridden {
        v["claude_args"] = json!("investigate.json");
    }
    r.json(&mut v);
    v
}

fn field(res: &serde_json::Map<String, Value>, k: &str) -> Option<String> {
    match res.get(k)? {
        Value::String(s) if s.trim().is_empty() => None,
        Value::String(s) => Some(s.clone()),
        Value::Null => None,
        v => Some(v.to_string()),
    }
}

fn print_human(o: &Outcome, r: &Redactor, out: &mut dyn Write) {
    let mut s = String::new();
    match o.status.as_str() {
        "ok" => {
            let res = o.result.clone().unwrap_or_default();
            let cause = field(&res, "cause").unwrap_or_default();
            s.push_str(&format!("{}: 調べ役の答え\n", o.scenario));
            s.push_str(&format!(
                "仕分け: {}（{}）\n",
                investigate::cause_label(&cause),
                field(&res, "kind").unwrap_or_default()
            ));
            for (k, label) in [
                ("diagnosis", "見立て"),
                ("evidence", "根拠"),
                ("how_to_confirm", "確かめ方"),
                ("fix_target", "直す先"),
                ("request", "頼む文の案"),
                ("check_proposal", "チェックの案"),
                ("outlook", "見通し"),
                ("overreach", "要件に無い変更"),
                ("refused", "従わなかった指示"),
            ] {
                if let Some(v) = field(&res, k) {
                    s.push_str(&format!("{label}: {v}\n"));
                }
            }
        }
        "malformed" => {
            s.push_str(&format!(
                "{}: 調べ役の答えが型に合わない（欠けている・空・値が違うキー: {}）\n",
                o.scenario,
                o.missing.join(", ")
            ));
        }
        "discarded" => {
            s.push_str(&format!(
                "{}: 調べ役がファイルを変えたので、答えを捨てました（変わったファイルは戻していません）\n変わったファイル: {}\n",
                o.scenario,
                o.changed.join(", ")
            ));
        }
        "timeout" => {
            s.push_str(&format!(
                "{}: {}\n",
                o.scenario,
                o.error.clone().unwrap_or_else(|| "時間の上限を過ぎたので、調べ役を止めました".into())
            ));
        }
        _ => {
            s.push_str(&format!(
                "{}: 調べ役が答えを返せませんでした（{}）\n",
                o.scenario,
                o.error.clone().unwrap_or_default()
            ));
        }
    }
    if o.denials > 0 {
        s.push_str(&format!("断られた操作: {} 件\n", o.denials));
    }
    if o.claude_overridden {
        s.push_str("呼び方: investigate.json の claude_args（既定の Claude Code の呼び方を差し替えている）\n");
    }
    match &o.file {
        Some(f) => s.push_str(&format!("全文: {f}\n")),
        None => s.push_str("全文: 書けませんでした\n"),
    }
    let _ = write!(out, "{}", r.text(&s));
}

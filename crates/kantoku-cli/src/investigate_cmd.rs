//! `kantoku investigate` — 止まった行を調べ役に渡し、原因の仕分けを決まった型で受け取る（investigate-command）。
//!
//! ```text
//! kantoku investigate [--root REPO] SCENARIO [--investigator claude|none|cmd:<コマンド行>] [--json]
//! kantoku investigate [--root REPO] --counts [--json]
//! ```
//!
//! 中身は [`kantoku_core::investigate`]。ここは表示（伏せ字にする）と終了コードだけ。

use std::io::Write;
use std::path::{Path, PathBuf};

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
    #[arg(value_name = "SCENARIO", required_unless_present = "counts", conflicts_with = "counts")]
    scenario: Option<String>,
    /// Count findings already investigated (status ok) by cause and by kind. Does not call the investigator.
    #[arg(long)]
    counts: bool,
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
    let redactor = Redactor::for_repo(&root);
    if a.counts {
        return run_counts(&root, a.json, &redactor, out, err);
    }
    let scenario = a.scenario.clone().unwrap_or_default();
    let (_, state_dir) = daemon::resolve_daemon_paths(None, a.state_dir.clone());
    let opts = Options { scenario: scenario.clone(), investigator: a.investigator.clone(), state_dir };
    match investigate::investigate(&root, &opts) {
        Err(refusal) => {
            let msg = redactor.text(refusal.message());
            let _ = writeln!(err, "kantoku investigate: {msg}");
            if a.json {
                print_json(out, &json!({ "status": "refused", "reason": refusal.code(), "message": msg, "scenario": scenario }));
            }
            Ok(match refusal {
                investigate::Refusal::Usage(_) => EXIT_USAGE,
                investigate::Refusal::InsideRun(_) => EXIT_REFUSED,
                _ => EXIT_FAILED,
            })
        }
        Ok(o) => {
            let previous = previous_same_kind(&root, &o);
            if a.json {
                let mut v = outcome_json(&o, &redactor);
                if !previous.is_empty() {
                    v["repeat"] = json!(previous.len() + 1);
                }
                print_json(out, &v);
            } else {
                print_human(&o, &previous, &redactor, out);
            }
            Ok(if o.status == "ok" { EXIT_OK } else { EXIT_FAILED })
        }
    }
}

/// 結果が `ok` のとき、調べ役が付けた細かい種類と同じ種類の、前の発見の id（古い順。stuck-cause-repeat の r3）。
fn previous_same_kind(root: &Path, o: &Outcome) -> Vec<String> {
    if o.status != "ok" {
        return Vec::new();
    }
    let Some(kind) = o.result.as_ref().and_then(|r| r.get("kind")).and_then(Value::as_str) else {
        return Vec::new();
    };
    match kantoku_core::notice::open_project(root) {
        Ok(p) => investigate::same_kind_findings(&p, kind),
        Err(_) => Vec::new(),
    }
}

/// `kantoku investigate --counts`（stuck-cause-repeat の r4）。調べ役は呼ばず、1 日の上限にも数えない。
fn run_counts(root: &Path, as_json: bool, r: &Redactor, out: &mut dyn Write, err: &mut dyn Write) -> CmdResult {
    let project = match kantoku_core::notice::open_project(root) {
        Ok(p) => p,
        Err(e) => {
            let msg = r.text(&e);
            let _ = writeln!(err, "kantoku investigate: {msg}");
            if as_json {
                print_json(out, &json!({ "status": "refused", "reason": "usage", "message": msg }));
            }
            return Ok(EXIT_FAILED);
        }
    };
    let c = investigate::counts(&project);
    if as_json {
        let mut v = c.to_json();
        r.json(&mut v);
        print_json(out, &v);
        return Ok(EXIT_OK);
    }
    let total: usize = c.causes.iter().map(|x| x.1).sum();
    let mut s = format!("調べ役の仕分けが付いた発見: {total} 件\n原因ごと:\n");
    for (k, n) in &c.causes {
        s.push_str(&format!("  {}（{k}）: {n} 件\n", investigate::cause_label(k)));
    }
    s.push_str("細かい種類ごと（数の多い順）:\n");
    if c.kinds.is_empty() {
        s.push_str("  （無し）\n");
    }
    for k in &c.kinds {
        s.push_str(&format!(
            "  {}: {} 件（{}）: {}\n",
            k.kind,
            k.count,
            investigate::cause_label(&k.cause),
            k.findings.join(", ")
        ));
    }
    let _ = write!(out, "{}", r.text(&s));
    Ok(EXIT_OK)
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

fn print_human(o: &Outcome, previous: &[String], r: &Redactor, out: &mut dyn Write) {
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
            if !previous.is_empty() {
                s.push_str(&format!("これまでのカードで同じ種類: {} 件（{}）\n", previous.len(), previous.join(", ")));
            }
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

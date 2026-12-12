//! Tier 3 of the watch: the strong model ([`StrongModel`]).
//!
//! The strong model is asked only when the cheaper tiers cannot decide: the
//! first verification of a check (no re-run script yet), a script written for
//! an older definition, a failure to diagnose, or a judge that is not sure.
//! It actually follows the steps and leaves a re-run script; Kantoku then runs
//! that script itself and records the script's result: `by: model` (the
//! model as the actor) with the script and its exit code as evidence. A check
//! that cannot be scripted is recorded from the model's own observation
//! (`by: model`, with its summary as evidence). Later watches re-run the
//! script without the model and record `by: script`.
//!
//! When a re-run script fails, the strong model also tells whether the
//! product or the script is at fault ([`FailureCause`]); for a wrong script it
//! leaves a rewrite, which Kantoku uses only if it passes when Kantoku runs it
//! (see `verify.rs`).
//!
//! Implementations:
//! * [`AgentCliStrongModel`] — the existing agent CLIs (`claude` / `codex` /
//!   `agy`, through [`crate::workers`]).
//! * [`MockStrongModel`] — scripted answers for tests. Tests never call a
//!   real model.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::workers::{run_worker, WorkerKind, WorkerRunner, WorkerTask};

/// Why the strong model is asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StrongPurpose {
    /// No re-run script yet: verify for the first time and write one.
    FirstVerify,
    /// The script was written for an older definition: verify again and
    /// write a new one.
    Regenerate,
    /// The judge was not sure about a result: verify (and script) again.
    Escalated,
    /// The re-run script failed: follow the steps again and say whether the
    /// product or the script is at fault ([`StrongReply::cause`]). For a wrong
    /// script, leave a rewrite (Kantoku runs it and replaces the old script
    /// only when the rewrite passes).
    Diagnose,
}

/// One request to the strong model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrongRequest {
    pub purpose: StrongPurpose,
    /// Repository root (the working directory for the steps).
    pub root: PathBuf,
    pub scenario: String,
    pub check: String,
    pub step_title: String,
    /// The whole check line text (`<操作> → <期待>`).
    pub text: String,
    pub operation: String,
    pub expect: String,
    /// Definition hash the script must carry (`# def-hash:` line).
    pub def_hash: String,
    /// Where the model writes the script draft (under `.kantoku/`; Kantoku
    /// copies it into `state/scripts/` after checking its header).
    pub draft_path: PathBuf,
    /// The two header lines the script must have within its first 10 lines.
    pub header: String,
    /// Scenario context for the model (overview and steps, no state).
    pub context: String,
    /// For [`StrongPurpose::Diagnose`]: the failing script's output.
    #[serde(default)]
    pub previous_log: Option<String>,
    /// For [`StrongPurpose::Diagnose`]: the failing script itself.
    #[serde(default)]
    pub previous_script: Option<String>,
    /// For [`StrongPurpose::Diagnose`]: the failing script's exit code.
    #[serde(default)]
    pub previous_exit_code: Option<i32>,
    /// Set when the previous draft failed the model-free check
    /// ([`super::lint`]): the offending lines and how to fix them. The model
    /// is asked to write the script again.
    #[serde(default)]
    pub lint_feedback: Option<String>,
}

/// For [`StrongPurpose::Diagnose`]: who is at fault for the failing script.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureCause {
    /// The product does not meet the check's definition (the script is right).
    Product,
    /// The product meets the definition; the script is wrong (stricter than
    /// the expectation, relies on an old output format or on the environment).
    Script,
    /// Cannot tell.
    Unknown,
}

/// What the strong model observed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StrongVerdict {
    Passed,
    Failed,
    /// It could not carry out the steps here (environment, permissions…).
    Cannot,
}

/// The strong model's answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrongReply {
    /// Tool / model name recorded as `actor` (`claude`, `codex`, …).
    pub actor: String,
    pub verdict: StrongVerdict,
    /// One line of what it saw (or, for a diagnosis, why it failed).
    pub summary: String,
    /// The re-run script it wrote (`None` = the check cannot be scripted).
    /// For a diagnosis: the rewrite of a wrong script (only with
    /// [`FailureCause::Script`]).
    #[serde(default)]
    pub script: Option<String>,
    /// For a diagnosis: who is at fault (`None` = not answered = unknown).
    #[serde(default)]
    pub cause: Option<FailureCause>,
}

/// The swap point for tier 3.
pub trait StrongModel: Send + Sync {
    fn name(&self) -> &str;
    fn verify(&self, req: &StrongRequest) -> Result<StrongReply, String>;
}

// ---------------------------------------------------------------------------
// Mock
// ---------------------------------------------------------------------------

type MockFn = dyn Fn(&StrongRequest) -> Result<StrongReply, String> + Send + Sync;

/// Test double: answers with a closure and counts the calls.
pub struct MockStrongModel {
    name: String,
    answer: Arc<MockFn>,
    calls: AtomicU32,
    seen: std::sync::Mutex<Vec<StrongRequest>>,
}

impl MockStrongModel {
    pub fn new(answer: impl Fn(&StrongRequest) -> Result<StrongReply, String> + Send + Sync + 'static) -> Self {
        Self {
            name: "mock-strong".into(),
            answer: Arc::new(answer),
            calls: AtomicU32::new(0),
            seen: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// A mock that writes `body` (a bash script body, without the header) as
    /// the re-run script and reports `verdict`.
    pub fn scripting(body: &'static str, verdict: StrongVerdict) -> Self {
        Self::new(move |req| {
            Ok(StrongReply {
                actor: "mock-strong".into(),
                verdict,
                summary: format!("手順を踏んで {} のスクリプトを書いた", req.check),
                script: Some(format!("#!/usr/bin/env bash\n{}\nset -euo pipefail\n{body}\n", req.header)),
                cause: None,
            })
        })
    }

    pub fn calls(&self) -> u32 {
        self.calls.load(Ordering::SeqCst)
    }

    pub fn seen(&self) -> Vec<StrongRequest> {
        self.seen.lock().map(|v| v.clone()).unwrap_or_default()
    }
}

impl StrongModel for MockStrongModel {
    fn name(&self) -> &str {
        &self.name
    }

    fn verify(&self, req: &StrongRequest) -> Result<StrongReply, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut v) = self.seen.lock() {
            v.push(req.clone());
        }
        (self.answer)(req)
    }
}

// ---------------------------------------------------------------------------
// Agent CLI
// ---------------------------------------------------------------------------

/// Tier 3 through an existing agent CLI (a [`WorkerRunner`]).
///
/// The agent runs in the repository and is told to write the script draft
/// under `.kantoku/` only. If it changes anything else in the repository, its
/// answer is not used (the watcher must not change the code or the script).
pub struct AgentCliStrongModel {
    runner: Arc<dyn WorkerRunner>,
    timeout: Duration,
    name: String,
}

impl AgentCliStrongModel {
    pub fn new(runner: Arc<dyn WorkerRunner>, timeout: Duration) -> Self {
        let name = runner.name();
        Self { runner, timeout, name }
    }

    /// The configured worker of `kind` from the app's worker settings.
    pub fn from_settings(settings: &crate::settings::WorkerSettings, kind: WorkerKind) -> Option<Self> {
        let set = crate::workers::WorkerSet::from_settings(settings);
        let runner = set.get(kind)?;
        Some(Self::new(runner, Duration::from_secs(settings.timeout_secs.max(60))))
    }
}

pub const RESULT_MARKER: &str = "KANTOKU_VERIFY_RESULT:";
pub const SUMMARY_MARKER: &str = "KANTOKU_VERIFY_SUMMARY:";
/// The diagnosis line: `KANTOKU_VERIFY_CAUSE: product|script|unknown`.
pub const CAUSE_MARKER: &str = "KANTOKU_VERIFY_CAUSE:";

/// What a script (first one or rewrite) checks: exactly the expectation.
const SCRIPT_SCOPE_RULES: &str = "- 期待に書かれたことは 1 つも落とさずに全部確かめる。\n\
     - 期待に書かれていないこと（行全体の完全一致・行数・順番・ほかの出力がないことなど）は確かめない。定義にない厳しさを足さない。\n";

/// The prompt given to the agent CLI.
pub fn agent_prompt(req: &StrongRequest) -> String {
    let diagnose = req.purpose == StrongPurpose::Diagnose;
    let task = match req.purpose {
        StrongPurpose::Diagnose => format!(
            "このチェックの再実行用スクリプトが落ちました。落ちたのがプロダクトのせいか、スクリプトのせいかを切り分けてください。\n\
             1. スクリプトの出力だけで決めず、チェックの操作を自分で実際に踏み直し、結果が期待を満たすか確かめる。\n\
             2. 次のどれかに決める:\n\
             \x20  - product: プロダクトが期待を満たしていない（スクリプトは正しい）。\n\
             \x20  - script: プロダクトは期待を満たしていて、スクリプトのほうが間違っている（期待より厳しい・古い出力の形に頼っている・環境に頼っている）。\
             このときだけ、書き直したスクリプトを `{draft}` に書く。\n\
             \x20  - unknown: どちらか判断できない。\n\
             3. 書き直しは「落ちたスクリプトを通るようにする」ことではない。期待を確かめるスクリプトを書き直す。甘くしない。\n\n\
             落ちたスクリプト（終了コード {code}）:\n```bash\n{script}\n```\n\nスクリプトの出力:\n```\n{log}\n```",
            draft = req.draft_path.display(),
            code = req.previous_exit_code.map(|c| c.to_string()).unwrap_or_else(|| "なし".into()),
            script = req.previous_script.as_deref().unwrap_or("（読めなかった）").trim_end(),
            log = req.previous_log.as_deref().unwrap_or("（出力なし）"),
        ),
        _ => format!(
            "このチェックの手順を実際に踏んで確かめ、2 回目からモデルなしで確かめ直せる再実行用スクリプト（bash）を `{}` に書いてください。",
            req.draft_path.display()
        ),
    };
    let task = match req.lint_feedback.as_deref() {
        Some(feedback) => format!("{task}\n\n{}", feedback.trim_end()),
        None => task,
    };
    format!(
        "あなたは Kantoku の見張り役です。台本のチェックを 1 つ、手順を実際に踏んで確かめます。\n\n\
         リポジトリ: {root}\n\
         シナリオ: {scenario} / Step: {step}\n\
         チェック {check}: {text}\n\
         - 操作: {op}\n\
         - 期待: {expect}\n\n\
         {task}\n\n\
         スクリプトの決まり（docs/scenario-format.md 18.6）:\n\
         - 書く場所（リポジトリのルートから）: {draft}\n\
         - 先頭 10 行以内に次の 2 行を入れる:\n{header}\n\
         - カレントディレクトリはリポジトリのルート。終了コードは 0 = 通った、77 = この環境では実行できない、それ以外 = 落ちた。\n\
         {scope}\
         {ng_line}\
         {style}\
         {rerun}\
         {background}\
         {real_model}\
         {agent_mark}\
         {os_rule}\
         {agent_stdin}\
         - 一時ディレクトリを使って後片づけをし、リポジトリを汚さない。鍵・トークン・実在のホスト名・個人の情報を書かない。\n\n\
         守ること:\n\
         - リポジトリのファイル（コード・台本・state/）を変えない。書いてよいのは上のスクリプトの下書きだけ。\n\
         {rules}\
         - 自分で「通った」と記録しない。{answer}\n\n\
         シナリオの文脈:\n{context}\n",
        root = req.root.display(),
        scenario = req.scenario,
        step = req.step_title,
        check = req.check,
        text = req.text,
        op = req.operation,
        expect = req.expect,
        header = req.header,
        draft = req.draft_path.strip_prefix(&req.root).unwrap_or(&req.draft_path).display(),
        scope = SCRIPT_SCOPE_RULES,
        ng_line = super::lint::NG_LINE_RULE,
        style = super::lint::STYLE_RULE,
        rerun = super::lint::RERUN_RULE,
        background = super::lint::BACKGROUND_RULE,
        real_model = super::lint::real_model_rule(),
        agent_mark = super::lint::AGENT_MARK_RULE,
        os_rule = super::lint::OS_RULE,
        agent_stdin = super::lint::AGENT_STDIN_RULE,
        answer = if diagnose {
            format!(
                "結果は最後に次の 3 行で答える:\n\
                 {CAUSE_MARKER} product|script|unknown\n\
                 {RESULT_MARKER} passed|failed|cannot（自分で踏み直して、期待を満たしたか）\n\
                 {SUMMARY_MARKER} <product なら落ちた理由、script なら古いスクリプトがなぜ間違っていたかを 1 行で>"
            )
        } else {
            format!(
                "結果は最後に次の 2 行で答える:\n\
                 {RESULT_MARKER} passed|failed|cannot\n\
                 {SUMMARY_MARKER} <見たことを 1 行で>"
            )
        },
        context = req.context,
        rules = crate::agent_runs::REPORTING_RULES,
    )
}

/// Read the two result lines from the agent's output.
pub fn parse_agent_output(stdout: &str) -> (Option<StrongVerdict>, Option<String>) {
    let mut verdict = None;
    let mut summary = None;
    for line in stdout.lines() {
        let line = line.trim().trim_start_matches(['-', '*', ' ', '`']);
        if let Some(v) = line.strip_prefix(RESULT_MARKER) {
            verdict = match v.trim().trim_matches('`').to_ascii_lowercase().as_str() {
                "passed" | "pass" => Some(StrongVerdict::Passed),
                "failed" | "fail" => Some(StrongVerdict::Failed),
                "cannot" => Some(StrongVerdict::Cannot),
                _ => verdict,
            };
        } else if let Some(s) = line.strip_prefix(SUMMARY_MARKER) {
            let s = s.trim().trim_matches('`').trim();
            if !s.is_empty() {
                summary = Some(s.to_string());
            }
        }
    }
    (verdict, summary)
}

/// Read the diagnosis line (`KANTOKU_VERIFY_CAUSE:`) from the agent's output.
pub fn parse_cause(stdout: &str) -> Option<FailureCause> {
    let mut cause = None;
    for line in stdout.lines() {
        let line = line.trim().trim_start_matches(['-', '*', ' ', '`']);
        if let Some(v) = line.strip_prefix(CAUSE_MARKER) {
            cause = match v.trim().trim_matches('`').to_ascii_lowercase().as_str() {
                "product" => Some(FailureCause::Product),
                "script" => Some(FailureCause::Script),
                "unknown" => Some(FailureCause::Unknown),
                _ => cause,
            };
        }
    }
    cause
}

fn is_under(rel: &str, prefix: &Path) -> bool {
    Path::new(rel).starts_with(prefix)
}

impl StrongModel for AgentCliStrongModel {
    fn name(&self) -> &str {
        &self.name
    }

    fn verify(&self, req: &StrongRequest) -> Result<StrongReply, String> {
        if let Some(parent) = req.draft_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        let _ = std::fs::remove_file(&req.draft_path);
        let result = run_worker(
            self.runner.as_ref(),
            &WorkerTask {
                worker: self.runner.kind(),
                prompt: agent_prompt(req),
                workdir: req.root.clone(),
                timeout: self.timeout,
                env: Vec::new(),
            },
        );
        if let Some(e) = &result.spawn_error {
            return Err(format!("強いモデル（{}）を起動できません: {e}", self.name()));
        }
        if result.timed_out {
            return Err(format!("強いモデル（{}）が時間内に終わりませんでした", self.name()));
        }
        let allowed = Path::new(super::STATE_DIR_NAME);
        let touched: Vec<String> = result
            .changed_files
            .iter()
            .map(|f| f.path.clone())
            .filter(|p| !is_under(p, allowed))
            .collect();
        if !touched.is_empty() {
            return Err(format!(
                "強いモデル（{}）がリポジトリのファイルを変えたため、結果を使いません: {}",
                self.name(),
                touched.join(", ")
            ));
        }
        let (verdict, summary) = parse_agent_output(&result.stdout);
        let script = std::fs::read_to_string(&req.draft_path).ok().filter(|s| !s.trim().is_empty());
        let verdict = verdict.ok_or_else(|| {
            format!("強いモデル（{}）の答えに `{RESULT_MARKER}` の行がありません", self.name())
        })?;
        let cause = if req.purpose == StrongPurpose::Diagnose { parse_cause(&result.stdout) } else { None };
        Ok(StrongReply {
            actor: self.name().to_string(),
            verdict,
            summary: summary.unwrap_or_else(|| "（所見の行なし）".into()),
            // A diagnosis carries a script only as the rewrite of a wrong script.
            script: if req.purpose == StrongPurpose::Diagnose && cause != Some(FailureCause::Script) { None } else { script },
            cause,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workers::{MockResponse, MockWorkerRunner};

    fn request(dir: &Path) -> StrongRequest {
        StrongRequest {
            purpose: StrongPurpose::FirstVerify,
            root: dir.to_path_buf(),
            scenario: "s".into(),
            check: "s1-c1".into(),
            step_title: "t".into(),
            text: "`true` を実行する → 終了コード 0".into(),
            operation: "`true` を実行する".into(),
            expect: "終了コード 0".into(),
            def_hash: "sha256:x".into(),
            draft_path: dir.join(".kantoku/verify/drafts/s/s1-c1.sh"),
            header: "# daihon-check: s/s1-c1\n# def-hash: sha256:x".into(),
            context: String::new(),
            previous_log: None,
            previous_script: None,
            previous_exit_code: None,
            lint_feedback: None,
        }
    }

    #[test]
    fn every_prompt_carries_the_brace_rule_and_a_rewrite_carries_the_feedback() {
        let dir = tempfile::tempdir().unwrap();
        let mut req = request(dir.path());
        for purpose in [StrongPurpose::FirstVerify, StrongPurpose::Regenerate, StrongPurpose::Diagnose] {
            req.purpose = purpose;
            let p = agent_prompt(&req);
            assert!(p.contains("${code}") && p.contains("波かっこ") && p.contains("必ず囲む"), "{p}");
            assert!(p.contains("同じ結果") && p.contains("一時フォルダ") && p.contains("残りに頼らない"), "{p}");
            assert!(
                p.lines().any(|l| l.contains("DAIHON_AGENT") && l.contains("unset") && l.contains("env -i") && l.contains("77")),
                "the agent mark rule: {p}"
            );
            assert!(
                p.lines().any(|l| l.contains("GEKIDAN_INSIDE_RUN") && l.contains("unset") && l.contains("77")),
                "the inside-run mark rule: {p}"
            );
            let lines: Vec<&str> = p.lines().collect();
            assert!(
                lines.iter().enumerate().any(|(i, l)| l.contains("OS に依存")
                    && l.contains("77")
                    && (l.contains("macOS") || lines.get(i + 1).is_some_and(|n| n.contains("macOS")))),
                "the OS rule (script-os-rule r1): {p}"
            );
            assert!(
                p.lines().any(|l| l.contains("env -i")
                    && l.contains("DAIHON_AGENT=\"${DAIHON_AGENT-}\"")
                    && l.contains("GEKIDAN_INSIDE_RUN=\"${GEKIDAN_INSIDE_RUN-}\"")),
                "the env -i form (script-os-rule r2): {p}"
            );
        }
        req.purpose = StrongPurpose::FirstVerify;
        req.lint_feedback = Some("検査に引っかかった行:\n- 4 行目: echo bad\n".into());
        let p = agent_prompt(&req);
        assert!(p.contains("- 4 行目: echo bad"), "{p}");
        assert!(p.contains("チェック s1-c1:"), "{p}");
    }

    #[test]
    fn every_prompt_asks_for_the_cause_on_an_ng_line_after_the_script_rules() {
        let dir = tempfile::tempdir().unwrap();
        let mut req = request(dir.path());
        for purpose in [StrongPurpose::FirstVerify, StrongPurpose::Regenerate, StrongPurpose::Escalated, StrongPurpose::Diagnose] {
            req.purpose = purpose;
            let p = agent_prompt(&req);
            let rules_at = p.lines().position(|l| l.starts_with("スクリプトの決まり")).expect("rules heading");
            let after: Vec<&str> = p.lines().skip(rules_at + 1).collect();
            assert!(after.iter().any(|l| l.starts_with("- ") && l.contains("NG:") && l.contains("落ち")), "{p}");
            assert!(after.iter().any(|l| l.starts_with("- ") && l.contains("通ったときは `NG:` で始まる行を出さない")), "{p}");
            assert!(after.iter().any(|l| l.starts_with("- 書く場所（リポジトリのルートから）: ")), "{p}");
        }
    }

    #[test]
    fn every_prompt_tells_fake_agents_to_read_the_request_from_stdin() {
        let dir = tempfile::tempdir().unwrap();
        let mut req = request(dir.path());
        for purpose in [StrongPurpose::FirstVerify, StrongPurpose::Regenerate, StrongPurpose::Escalated, StrongPurpose::Diagnose] {
            req.purpose = purpose;
            let p = agent_prompt(&req);
            let rules_at = p.lines().position(|l| l.starts_with("スクリプトの決まり")).expect("rules heading");
            let after: Vec<&str> = p.lines().skip(rules_at + 1).collect();
            let at = after
                .iter()
                .position(|l| l.starts_with("- ") && l.contains("標準入力") && l.contains("偽"))
                .unwrap_or_else(|| panic!("the stdin rule (kantoku-prompt-not-arg r9): {p}"));
            assert!(after[at].contains("引数") || after.get(at + 1).is_some_and(|n| n.contains("引数")), "{p}");
            assert!(after.iter().any(|l| l.starts_with("- 書く場所（リポジトリのルートから）: ")), "{p}");
            assert!(after.iter().any(|l| l.starts_with("- ") && l.contains("NG:")), "{p}");
            assert!(after.iter().any(|l| l.contains("OS に依存")), "{p}");
        }
    }

    #[test]
    fn parses_result_lines() {
        let (v, s) = parse_agent_output("work…\n- KANTOKU_VERIFY_RESULT: `passed`\nKANTOKU_VERIFY_SUMMARY: 出た\n");
        assert_eq!(v, Some(StrongVerdict::Passed));
        assert_eq!(s.as_deref(), Some("出た"));
        assert_eq!(parse_agent_output("nothing").0, None);
    }

    #[test]
    fn prompt_carries_header_rules_and_draft_path() {
        let dir = tempfile::tempdir().unwrap();
        let p = agent_prompt(&request(dir.path()));
        assert!(p.contains("# def-hash: sha256:x"));
        assert!(p.contains(".kantoku/verify/drafts/s/s1-c1.sh"));
        assert!(p.contains(RESULT_MARKER));
        assert!(p.contains("自分で「通った」と記録しない"));
        assert!(p.contains("期待に書かれていないこと"), "no extra strictness: {p}");
        assert!(p.contains("1 つも落とさずに"), "everything in the expectation: {p}");
        assert!(!p.contains(CAUSE_MARKER));
    }

    #[test]
    fn diagnosis_prompt_asks_for_the_cause_and_a_rewrite_only_for_a_wrong_script() {
        let dir = tempfile::tempdir().unwrap();
        let mut req = request(dir.path());
        req.purpose = StrongPurpose::Diagnose;
        req.previous_script = Some("sample-cli list | grep -qx demo".into());
        req.previous_exit_code = Some(1);
        req.previous_log = Some("(no output)".into());
        let p = agent_prompt(&req);
        assert!(p.contains(CAUSE_MARKER) && p.contains("product|script|unknown"), "{p}");
        assert!(p.contains("grep -qx demo") && p.contains("終了コード 1"), "{p}");
        assert!(p.contains("自分で実際に踏み直し"), "{p}");
        assert!(p.contains("1 つも落とさずに") && p.contains("甘くしない"), "{p}");
        assert_eq!(parse_cause("x\n- KANTOKU_VERIFY_CAUSE: `script`\n"), Some(FailureCause::Script));
        assert_eq!(parse_cause("KANTOKU_VERIFY_CAUSE: maybe"), None);
    }

    #[test]
    fn agent_cli_diagnosis_keeps_the_draft_only_for_a_wrong_script() {
        let dir = tempfile::tempdir().unwrap();
        let mut req = request(dir.path());
        req.purpose = StrongPurpose::Diagnose;
        let answer = |cause: &'static str| {
            Arc::new(MockWorkerRunner::new(WorkerKind::Claude, move |_, _| MockResponse {
                stdout: format!("KANTOKU_VERIFY_CAUSE: {cause}\nKANTOKU_VERIFY_RESULT: passed\nKANTOKU_VERIFY_SUMMARY: 完全一致は要らない\n"),
                writes: vec![(".kantoku/verify/drafts/s/s1-c1.sh".into(), "#!/usr/bin/env bash\ntrue\n".into())],
                ..Default::default()
            }))
        };
        let r = AgentCliStrongModel::new(answer("script"), Duration::from_secs(5)).verify(&req).unwrap();
        assert_eq!(r.cause, Some(FailureCause::Script));
        assert!(r.script.is_some());
        let r = AgentCliStrongModel::new(answer("product"), Duration::from_secs(5)).verify(&req).unwrap();
        assert_eq!(r.cause, Some(FailureCause::Product));
        assert!(r.script.is_none());
    }

    #[test]
    fn agent_cli_answer_without_result_line_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let runner = Arc::new(MockWorkerRunner::new(WorkerKind::Claude, |_, _| MockResponse {
            stdout: "done".into(),
            ..Default::default()
        }));
        let m = AgentCliStrongModel::new(runner, Duration::from_secs(5));
        assert!(m.verify(&request(dir.path())).is_err());
    }

    #[test]
    fn agent_cli_reads_the_draft_and_refuses_repository_edits() {
        let dir = tempfile::tempdir().unwrap();
        let ok = Arc::new(MockWorkerRunner::new(WorkerKind::Codex, |_, _| MockResponse {
            stdout: "KANTOKU_VERIFY_RESULT: passed\nKANTOKU_VERIFY_SUMMARY: 0 で終わった\n".into(),
            writes: vec![(".kantoku/verify/drafts/s/s1-c1.sh".into(), "#!/usr/bin/env bash\ntrue\n".into())],
            ..Default::default()
        }));
        let reply = AgentCliStrongModel::new(ok, Duration::from_secs(5))
            .verify(&request(dir.path()))
            .unwrap();
        assert_eq!(reply.actor, "codex");
        assert_eq!(reply.verdict, StrongVerdict::Passed);
        assert!(reply.script.unwrap().contains("true"));

        let bad = Arc::new(MockWorkerRunner::new(WorkerKind::Claude, |_, _| MockResponse {
            stdout: "KANTOKU_VERIFY_RESULT: passed\n".into(),
            writes: vec![("src/main.rs".into(), "fn main() {}".into())],
            ..Default::default()
        }));
        let err = AgentCliStrongModel::new(bad, Duration::from_secs(5))
            .verify(&request(dir.path()))
            .unwrap_err();
        assert!(err.contains("src/main.rs"), "{err}");
    }
}

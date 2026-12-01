//! Tier 3 of the watch: the strong model ([`StrongModel`]).
//!
//! The strong model is asked only when the cheaper tiers cannot decide: the
//! first verification of a check (no re-run script yet), a script written for
//! an older definition, a failure to diagnose, or a judge that is not sure.
//! It actually follows the steps and leaves a re-run script; Kantoku then runs
//! that script itself and records the script's result (`by: script`). Only a
//! check that cannot be scripted is recorded from the model's own
//! observation (`by: model`, with its summary as evidence).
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
    /// The re-run script failed: say why (the result stays as the script
    /// recorded it; nothing is rewritten).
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
    #[serde(default)]
    pub script: Option<String>,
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

/// The prompt given to the agent CLI.
pub fn agent_prompt(req: &StrongRequest) -> String {
    let task = match req.purpose {
        StrongPurpose::Diagnose => format!(
            "再実行用スクリプトが落ちました。手順を実際に踏み、落ちた理由を 1 行で答えてください。スクリプトは書き直さないでください。\n\nスクリプトの出力:\n```\n{}\n```",
            req.previous_log.as_deref().unwrap_or("（出力なし）")
        ),
        _ => format!(
            "このチェックの手順を実際に踏んで確かめ、2 回目からモデルなしで確かめ直せる再実行用スクリプト（bash）を `{}` に書いてください。",
            req.draft_path.display()
        ),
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
         {draft_line}\
         - 先頭 10 行以内に次の 2 行を入れる:\n{header}\n\
         - カレントディレクトリはリポジトリのルート。終了コードは 0 = 通った、77 = この環境では実行できない、それ以外 = 落ちた。\n\
         - 一時ディレクトリを使って後片づけをし、リポジトリを汚さない。鍵・トークン・実在のホスト名・個人の情報を書かない。\n\n\
         守ること:\n\
         - リポジトリのファイル（コード・台本・state/）を変えない。書いてよいのは上のスクリプトの下書きだけ。\n\
         {rules}\
         - 自分で「通った」と記録しない。結果は最後に次の 2 行で答える:\n\
         {RESULT_MARKER} passed|failed|cannot\n\
         {SUMMARY_MARKER} <見たことを 1 行で>\n\n\
         シナリオの文脈:\n{context}\n",
        root = req.root.display(),
        scenario = req.scenario,
        step = req.step_title,
        check = req.check,
        text = req.text,
        op = req.operation,
        expect = req.expect,
        header = req.header,
        draft_line = if req.purpose == StrongPurpose::Diagnose {
            String::new()
        } else {
            format!(
                "- 書く場所（リポジトリのルートから）: {}\n",
                req.draft_path.strip_prefix(&req.root).unwrap_or(&req.draft_path).display()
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
        Ok(StrongReply {
            actor: self.name().to_string(),
            verdict,
            summary: summary.unwrap_or_else(|| "（所見の行なし）".into()),
            script: if req.purpose == StrongPurpose::Diagnose { None } else { script },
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

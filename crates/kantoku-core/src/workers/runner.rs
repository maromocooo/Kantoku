//! Worker runners: real CLI processes and an in-process mock.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use serde::{Deserialize, Serialize};

use super::workspace;
use super::WorkerKind;
use crate::llm::stream::{CliStreamParser, StreamEvent};
use crate::memory::ChangedFile;
use crate::process::{self, CommandSpec, ProcessProgress};
use crate::prompt_input::{move_prompt_to_stdin, PromptInput};
use crate::runtime_log::{LogLevel, RuntimeLogger};
use crate::settings::{CliKind, WorkerSettings};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerTask {
    pub worker: WorkerKind,
    pub prompt: String,
    pub workdir: PathBuf,
    pub timeout: Duration,
    /// Extra environment variables for the agent process (e.g. the developer's mark
    /// [`super::DEVELOPER_MARK_ENV`] that the fix loop puts on its developer).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<(String, String)>,
}

impl WorkerTask {
    /// `spec` with this task's extra environment variables.
    pub fn apply_env(&self, mut spec: CommandSpec) -> CommandSpec {
        for (k, v) in &self.env {
            spec = spec.env(k, v);
        }
        spec
    }
}

/// Structured lines a worker may print so the overseer can pick up results
/// without anyone copy-pasting them:
/// `KANTOKU_SUMMARY: ...`, `KANTOKU_ACHIEVED: ...`, `KANTOKU_DECISION: ...`,
/// `KANTOKU_SPEC_CHANGE: ...`, `KANTOKU_VERIFY: <command>`,
/// `KANTOKU_USAGE: <command>`, and (only when genuinely blocked on a human
/// decision) `KANTOKU_QUESTION: <question>` + optional `KANTOKU_OPTIONS: opt1 | opt2`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerMarkers {
    pub summary: Option<String>,
    /// Worker's self-report of what the user can now do (always shown as self-report in UI).
    #[serde(default)]
    pub achieved: Option<String>,
    /// Decisions the worker made autonomously (persisted to memory and micro-reports).
    #[serde(default)]
    pub decisions: Vec<String>,
    /// Deviations or adjustments from the original spec reported by the worker.
    #[serde(default)]
    pub spec_changes: Vec<String>,
    pub verify_commands: Vec<String>,
    pub usage_commands: Vec<String>,
    pub question: Option<String>,
    pub question_options: Vec<String>,
}

pub fn parse_markers(stdout: &str) -> WorkerMarkers {
    let mut m = WorkerMarkers::default();
    for line in stdout.lines() {
        let line = line.trim().trim_start_matches(['-', '*', ' ', '`']);
        let take = |prefix: &str| {
            line.strip_prefix(prefix)
                .map(|rest| rest.trim().trim_matches('`').trim().to_string())
                .filter(|s| !s.is_empty())
        };
        if let Some(s) = take("KANTOKU_SUMMARY:") {
            m.summary = Some(match m.summary.take() {
                Some(prev) => format!("{prev} {s}"),
                None => s,
            });
        } else if let Some(a) = take("KANTOKU_ACHIEVED:") {
            m.achieved = Some(match m.achieved.take() {
                Some(prev) => format!("{prev} {a}"),
                None => a,
            });
        } else if let Some(d) = take("KANTOKU_DECISION:") {
            if !m.decisions.contains(&d) {
                m.decisions.push(d);
            }
        } else if let Some(sc) = take("KANTOKU_SPEC_CHANGE:") {
            if !m.spec_changes.contains(&sc) {
                m.spec_changes.push(sc);
            }
        } else if let Some(c) = take("KANTOKU_VERIFY:") {
            if !m.verify_commands.contains(&c) {
                m.verify_commands.push(c);
            }
        } else if let Some(c) = take("KANTOKU_USAGE:") {
            if !m.usage_commands.contains(&c) {
                m.usage_commands.push(c);
            }
        } else if let Some(q) = take("KANTOKU_QUESTION:") {
            m.question = Some(match m.question.take() {
                Some(prev) => format!("{prev}\n{q}"),
                None => q,
            });
        } else if let Some(opts) = take("KANTOKU_OPTIONS:") {
            for opt in opts.split(['|', '｜']) {
                let clean = opt.trim();
                if !clean.is_empty() && !m.question_options.iter().any(|x| x == clean) {
                    m.question_options.push(clean.to_string());
                }
            }
        }
    }
    m
}

/// Raw outcome of executing a worker (before workspace diffing).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecOutcome {
    pub command: String,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub duration_ms: u64,
    /// The CLI could not be launched at all (e.g. not installed).
    pub spawn_error: Option<String>,
    /// CLI がエラーとして出した文（返事の文とは別。Claude Code と Codex 以外は空）。
    #[serde(default)]
    pub error_text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerRunResult {
    pub worker: WorkerKind,
    pub command: String,
    pub workdir: String,
    pub exit_code: Option<i32>,
    pub success: bool,
    pub timed_out: bool,
    pub spawn_error: Option<String>,
    pub stdout: String,
    pub stderr: String,
    pub changed_files: Vec<ChangedFile>,
    pub duration_ms: u64,
    pub started_at: String,
    pub finished_at: String,
    pub markers: WorkerMarkers,
    /// CLI がエラーとして出した文（返事の文とは別。Claude Code と Codex 以外は空）。
    #[serde(default)]
    pub error_text: String,
}

pub trait WorkerRunner: Send + Sync {
    fn kind(&self) -> WorkerKind;
    /// Name recorded as `actor` and shown to people (`claude`, `cmd:fake.sh`…).
    fn name(&self) -> String {
        self.kind().as_str().to_string()
    }
    /// Execute the task in `task.workdir` (no diffing; see [`run_worker`]).
    fn execute(&self, task: &WorkerTask) -> ExecOutcome;
    /// Execute the task while streaming live tool/stdout/stderr activity to
    /// `logger`. Defaults to [`Self::execute`] (used by mocks).
    fn execute_with_logger(
        &self,
        task: &WorkerTask,
        _logger: &RuntimeLogger,
        _source: &str,
    ) -> ExecOutcome {
        self.execute(task)
    }
    /// 閉じ込め（`.daihon.toml` の `[confine]`。[`crate::confine`]）を付けた口。
    /// 付けられない口は `None`（既定。Claude Code だけが付けられる）。
    fn confined(&self, _launch: &crate::confine::ClaudeLaunch) -> Option<Arc<dyn WorkerRunner>> {
        None
    }
    /// 版（`--version` の出力）。分からない口は `None`（既定）。閉じ込めの試しの控えに使う。
    fn version(&self) -> Option<String> {
        None
    }
    /// 出力に手を加えずに起こす（閉じ込めの試しの呼び出し。道具の呼び出しの結果も出力に残す）。
    /// 既定は [`Self::execute`]。
    fn execute_raw(&self, task: &WorkerTask) -> ExecOutcome {
        self.execute(task)
    }
}

/// 出力を組み立て直さずに、そのまま返す（stream-json の行も、道具の呼び出しの結果も残す）。
fn execute_spec_raw(spec: &CommandSpec, timeout: Duration) -> ExecOutcome {
    let command = spec.display();
    let idle_timeout = (!timeout.is_zero()).then_some(timeout);
    match process::run_with_idle_timeout(spec, idle_timeout, None, &mut |_: ProcessProgress| {}) {
        Ok(o) => ExecOutcome {
            command,
            exit_code: o.exit_code,
            stdout: o.stdout,
            stderr: o.stderr,
            timed_out: o.timed_out,
            duration_ms: o.duration_ms,
            spawn_error: None,
            error_text: String::new(),
        },
        Err(e) => ExecOutcome {
            command,
            exit_code: None,
            stdout: String::new(),
            stderr: e.to_string(),
            timed_out: false,
            duration_ms: 0,
            spawn_error: Some(e.to_string()),
            error_text: String::new(),
        },
    }
}

/// Run a worker and collect the structured result, including the files this
/// run changed in the working directory.
pub fn run_worker(runner: &dyn WorkerRunner, task: &WorkerTask) -> WorkerRunResult {
    run_worker_with_logger(runner, task, &RuntimeLogger::disabled(), "")
}

/// Run a worker while streaming live raw logs (tool calls, commands, thinking,
/// stdout/stderr lines) into `logger` under `source`.
pub fn run_worker_with_logger(
    runner: &dyn WorkerRunner,
    task: &WorkerTask,
    logger: &RuntimeLogger,
    source: &str,
) -> WorkerRunResult {
    let started_at = Utc::now().to_rfc3339();
    let before = workspace::capture(&task.workdir);
    let out = if logger.is_enabled() {
        runner.execute_with_logger(task, logger, source)
    } else {
        runner.execute(task)
    };
    let after = workspace::capture(&task.workdir);
    let changed_files = workspace::diff(&before, &after, &task.workdir);
    let markers = parse_markers(&out.stdout);
    let silent_permission_failure = out.exit_code == Some(0)
        && out.stdout.trim().is_empty()
        && changed_files.is_empty()
        && out.stderr.to_ascii_lowercase().contains("permission");
    WorkerRunResult {
        worker: runner.kind(),
        command: out.command,
        workdir: task.workdir.to_string_lossy().into_owned(),
        success: out.spawn_error.is_none()
            && !out.timed_out
            && out.exit_code == Some(0)
            && !silent_permission_failure,
        exit_code: out.exit_code,
        timed_out: out.timed_out,
        spawn_error: out.spawn_error,
        stdout: out.stdout,
        stderr: out.stderr,
        changed_files,
        duration_ms: out.duration_ms,
        started_at,
        finished_at: Utc::now().to_rfc3339(),
        markers,
        error_text: out.error_text,
    }
}

fn execute_spec_streaming(
    spec: &CommandSpec,
    timeout: Duration,
    cli_kind: CliKind,
    logger: &RuntimeLogger,
    source: &str,
) -> ExecOutcome {
    let command = spec.display();
    let mut parser = CliStreamParser::new(cli_kind);
    let heartbeat = logger.is_enabled().then_some(Duration::from_secs(15));
    let mut last_activity = Duration::ZERO;
    let mut on_progress = |p: ProcessProgress| match p {
        ProcessProgress::Heartbeat { elapsed } => {
            if elapsed.saturating_sub(last_activity) >= Duration::from_secs(15) {
                logger.log(
                    LogLevel::Info,
                    source,
                    format!("作業プロセス稼働中… ({}s 経過)", elapsed.as_secs()),
                    Some(elapsed),
                );
            }
        }
        ProcessProgress::Stdout { line, elapsed } => {
            let events = parser.feed_line(&line);
            if !events.is_empty() {
                last_activity = elapsed;
            }
            for ev in events {
                if let StreamEvent::LogLine(msg) = ev {
                    logger.log(LogLevel::Info, source, msg, Some(elapsed));
                }
            }
        }
        ProcessProgress::Stderr { line, elapsed } => {
            last_activity = elapsed;
            logger.log(LogLevel::Warn, source, format!("stderr: {line}"), Some(elapsed));
        }
    };
    let idle_timeout = (!timeout.is_zero()).then_some(timeout);
    match process::run_with_idle_timeout(spec, idle_timeout, heartbeat, &mut on_progress) {
        Ok(o) => {
            let error_text = parser.error_text();
            let (final_stdout, trailing) = parser.finalize(&o.stdout);
            let took = Duration::from_millis(o.duration_ms);
            for ev in trailing {
                if let StreamEvent::LogLine(msg) = ev {
                    logger.log(LogLevel::Info, source, msg, Some(took));
                }
            }
            if o.timed_out {
                logger.log(
                    LogLevel::Error,
                    source,
                    format!(
                        "無応答タイムアウト: {}s 間出力が途絶えたため中断しました（総経過 {}）",
                        timeout.as_secs(),
                        crate::runtime_log::secs(took)
                    ),
                    Some(took),
                );
            }
            ExecOutcome {
                command,
                exit_code: o.exit_code,
                stdout: final_stdout,
                stderr: o.stderr,
                timed_out: o.timed_out,
                duration_ms: o.duration_ms,
                spawn_error: None,
                error_text,
            }
        }
        Err(e) => ExecOutcome {
            command,
            exit_code: None,
            stdout: String::new(),
            stderr: e.to_string(),
            timed_out: false,
            duration_ms: 0,
            spawn_error: Some(e.to_string()),
            error_text: String::new(),
        },
    }
}

// ---------------------------------------------------------------------------
// Real CLI runners
// ---------------------------------------------------------------------------

/// `claude -p --permission-mode acceptEdits --allowedTools Bash --model <m> --effort <e> <prompt>`
///
/// `--allowedTools Bash` gives `claude` the same workspace command-execution
/// capability as `codex -s workspace-write` and `agy --sandbox
/// --dangerously-skip-permissions`, so every worker can run build/test commands
/// reproducibly in headless mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeWorkerRunner {
    pub binary: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub extra_args: Vec<String>,
    /// 閉じ込めの旗（`None` なら今までどおり）。
    pub confine: Option<crate::confine::ClaudeLaunch>,
}

impl ClaudeWorkerRunner {
    pub fn new(binary: impl Into<String>) -> Self {
        Self {
            binary: binary.into(),
            model: Some("claude-opus-5-5".into()),
            effort: Some("high".into()),
            extra_args: Vec::new(),
            confine: None,
        }
    }

    pub fn command(&self, task: &WorkerTask) -> CommandSpec {
        let mut spec = CommandSpec::new(&self.binary)
            .args(["-p", "--permission-mode", "acceptEdits", "--allowedTools", "Bash"])
            .env("DAIHON_INTERNAL_RUN", "1")
            .cwd(&task.workdir);
        spec = task.apply_env(spec);
        if !self.extra_args.iter().any(|a| a == "--output-format" || a.starts_with("--output-format=")) {
            spec = spec.args(["--output-format", "stream-json", "--verbose"]);
        }
        for dir in crate::attachments::extract_attachment_dirs(&task.prompt) {
            if dir != task.workdir {
                spec = spec.args(["--add-dir".to_string(), dir.to_string_lossy().into_owned()]);
            }
        }
        if let Some(m) = &self.model {
            spec = spec.args(["--model", m]);
        }
        if let Some(e) = &self.effort {
            spec = spec.args(["--effort", e]);
        }
        if let Some(c) = &self.confine {
            spec = spec.args(c.args()).env(crate::confine::CLAUDE_MD_ENV, "1");
        }
        spec.args(self.extra_args.clone()).arg(&task.prompt)
    }

    /// 本番で起こす直前の形: [`Self::command`] から頼みを引数から外し、標準入力に移したもの。
    pub fn launch_command(&self, task: &WorkerTask) -> CommandSpec {
        move_prompt_to_stdin(self.command(task), &task.prompt, PromptInput::Claude)
    }
}

impl WorkerRunner for ClaudeWorkerRunner {
    fn kind(&self) -> WorkerKind {
        WorkerKind::Claude
    }
    fn confined(&self, launch: &crate::confine::ClaudeLaunch) -> Option<Arc<dyn WorkerRunner>> {
        let mut r = self.clone();
        r.confine = Some(launch.clone());
        Some(Arc::new(r))
    }
    fn version(&self) -> Option<String> {
        let spec = CommandSpec::new(&self.binary).arg("--version").env("DAIHON_INTERNAL_RUN", "1");
        let o = process::run_with_idle_timeout(&spec, Some(Duration::from_secs(60)), None, &mut |_: ProcessProgress| {}).ok()?;
        let v = o.stdout.trim().to_string();
        (o.exit_code == Some(0) && !o.timed_out && !v.is_empty()).then_some(v)
    }
    fn execute_raw(&self, task: &WorkerTask) -> ExecOutcome {
        execute_spec_raw(&self.launch_command(task), task.timeout)
    }
    fn execute(&self, task: &WorkerTask) -> ExecOutcome {
        execute_spec_streaming(&self.launch_command(task), task.timeout, CliKind::Claude, &RuntimeLogger::disabled(), "")
    }
    fn execute_with_logger(
        &self,
        task: &WorkerTask,
        logger: &RuntimeLogger,
        source: &str,
    ) -> ExecOutcome {
        execute_spec_streaming(&self.launch_command(task), task.timeout, CliKind::Claude, logger, source)
    }
}

/// `codex exec -C <dir> -s workspace-write --skip-git-repo-check [-m <m>] [-c model_reasoning_effort=<e>] <prompt>`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexWorkerRunner {
    pub binary: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub extra_args: Vec<String>,
}

impl CodexWorkerRunner {
    pub fn new(binary: impl Into<String>) -> Self {
        Self {
            binary: binary.into(),
            model: None,
            effort: None,
            extra_args: Vec::new(),
        }
    }

    pub fn command(&self, task: &WorkerTask) -> CommandSpec {
        let mut spec = CommandSpec::new(&self.binary)
            .arg("exec")
            .arg("-C")
            .arg(task.workdir.to_string_lossy())
            .args(["-s", "workspace-write", "--skip-git-repo-check"])
            .env("DAIHON_INTERNAL_RUN", "1")
            .cwd(&task.workdir);
        spec = task.apply_env(spec);
        if !self.extra_args.iter().any(|a| a == "--json") {
            spec = spec.arg("--json");
        }
        for dir in crate::attachments::extract_attachment_dirs(&task.prompt) {
            if dir != task.workdir {
                spec = spec.args(["--add-dir".to_string(), dir.to_string_lossy().into_owned()]);
            }
        }
        for att in crate::attachments::extract_existing_attachments(&task.prompt)
            .into_iter()
            .filter(|a| a.is_image)
        {
            spec = spec.args(["-i".to_string(), att.path.to_string_lossy().into_owned()]);
        }
        if let Some(m) = self.model.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            spec = spec.args(["-m", m]);
        }
        if let Some(e) = self.effort.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            spec = spec.args(["-c".to_string(), format!("model_reasoning_effort={e}")]);
        }
        spec.args(self.extra_args.clone()).arg(&task.prompt)
    }

    /// 本番で起こす直前の形: 頼みの位置を `-` にし、全文を標準入力に移したもの。
    pub fn launch_command(&self, task: &WorkerTask) -> CommandSpec {
        move_prompt_to_stdin(self.command(task), &task.prompt, PromptInput::Codex)
    }
}

impl WorkerRunner for CodexWorkerRunner {
    fn kind(&self) -> WorkerKind {
        WorkerKind::Codex
    }
    fn execute(&self, task: &WorkerTask) -> ExecOutcome {
        execute_spec_streaming(&self.launch_command(task), task.timeout, CliKind::Codex, &RuntimeLogger::disabled(), "")
    }
    fn execute_with_logger(
        &self,
        task: &WorkerTask,
        logger: &RuntimeLogger,
        source: &str,
    ) -> ExecOutcome {
        execute_spec_streaming(&self.launch_command(task), task.timeout, CliKind::Codex, logger, source)
    }
}

/// `agy --disable-slash-commands --sandbox --dangerously-skip-permissions [--model <m>] [--effort <e>] --print=<prompt>`
///
/// `--sandbox` restricts terminal commands to the workspace while
/// `--dangerously-skip-permissions` lets headless `--print` runs execute
/// build/test commands instead of auto-denying `"command"` permission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgyWorkerRunner {
    pub binary: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub extra_args: Vec<String>,
}

impl AgyWorkerRunner {
    pub fn new(binary: impl Into<String>) -> Self {
        Self {
            binary: binary.into(),
            model: None,
            effort: None,
            extra_args: Vec::new(),
        }
    }

    pub fn command(&self, task: &WorkerTask) -> CommandSpec {
        let mut spec = CommandSpec::new(&self.binary)
            .args([
                "--disable-slash-commands",
                "--sandbox",
                "--dangerously-skip-permissions",
            ])
            .env("DAIHON_INTERNAL_RUN", "1")
            .cwd(&task.workdir);
        spec = task.apply_env(spec);
        if !self.extra_args.iter().any(|a| a == "--output-format" || a.starts_with("--output-format=")) {
            spec = spec.args(["--output-format", "stream-json"]);
        }
        for dir in crate::attachments::extract_attachment_dirs(&task.prompt) {
            if dir != task.workdir {
                spec = spec.args(["--add-dir".to_string(), dir.to_string_lossy().into_owned()]);
            }
        }
        if let Some(m) = self.model.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            spec = spec.args(["--model", m]);
        }
        if let Some(e) = self.effort.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            spec = spec.args(["--effort", e]);
        }
        spec.args(self.extra_args.clone())
            .arg(format!("--print={}", task.prompt))
    }

    /// 本番で起こす直前の形: `--print` に値を付けず、`--input-format stream-json` を付けて、
    /// 頼みの全文を 1 行の JSON にして標準入力に移したもの。
    pub fn launch_command(&self, task: &WorkerTask) -> CommandSpec {
        move_prompt_to_stdin(self.command(task), &task.prompt, PromptInput::Agy)
    }
}

impl WorkerRunner for AgyWorkerRunner {
    fn kind(&self) -> WorkerKind {
        WorkerKind::Agy
    }
    fn execute(&self, task: &WorkerTask) -> ExecOutcome {
        execute_spec_streaming(&self.launch_command(task), task.timeout, CliKind::Agy, &RuntimeLogger::disabled(), "")
    }
    fn execute_with_logger(
        &self,
        task: &WorkerTask,
        logger: &RuntimeLogger,
        source: &str,
    ) -> ExecOutcome {
        execute_spec_streaming(&self.launch_command(task), task.timeout, CliKind::Agy, logger, source)
    }
}

// ---------------------------------------------------------------------------
// Worker set
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
pub struct WorkerSet {
    runners: BTreeMap<WorkerKind, Arc<dyn WorkerRunner>>,
}

impl WorkerSet {
    pub fn new() -> Self {
        Self::default()
    }

    /// Real CLI runners configured from settings.
    pub fn from_settings(s: &WorkerSettings) -> Self {
        let clean = |v: &str| {
            let trimmed = v.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        };
        let clean_opt = |v: &Option<String>| v.as_deref().and_then(clean);

        let mut claude = ClaudeWorkerRunner::new(&s.claude_binary);
        claude.model = clean(&s.claude_model);
        claude.effort = clean(&s.claude_effort);
        let mut codex = CodexWorkerRunner::new(&s.codex_binary);
        codex.model = clean_opt(&s.codex_model);
        codex.effort = clean_opt(&s.codex_effort);
        let mut agy = AgyWorkerRunner::new(&s.agy_binary);
        agy.model = clean_opt(&s.agy_model);
        agy.effort = clean_opt(&s.agy_effort);
        Self::new().with(claude).with(codex).with(agy)
    }

    pub fn with(mut self, runner: impl WorkerRunner + 'static) -> Self {
        self.runners.insert(runner.kind(), Arc::new(runner));
        self
    }

    pub fn with_arc(mut self, runner: Arc<dyn WorkerRunner>) -> Self {
        self.runners.insert(runner.kind(), runner);
        self
    }

    pub fn get(&self, kind: WorkerKind) -> Option<Arc<dyn WorkerRunner>> {
        self.runners.get(&kind).cloned()
    }

    pub fn kinds(&self) -> Vec<WorkerKind> {
        self.runners.keys().copied().collect()
    }
}

// ---------------------------------------------------------------------------
// In-process mock (tests / demos)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MockResponse {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    /// `(relative path, content)` written into the workdir.
    pub writes: Vec<(String, String)>,
    /// Relative paths removed from the workdir.
    pub deletes: Vec<String>,
}

type MockHandler = dyn Fn(&WorkerTask, usize) -> MockResponse + Send + Sync;

/// A worker that runs a closure instead of a process. The closure receives
/// the task and the 0-based call index for this worker.
pub struct MockWorkerRunner {
    kind: WorkerKind,
    handler: Box<MockHandler>,
    calls: Mutex<Vec<WorkerTask>>,
}

impl MockWorkerRunner {
    pub fn new(
        kind: WorkerKind,
        handler: impl Fn(&WorkerTask, usize) -> MockResponse + Send + Sync + 'static,
    ) -> Self {
        Self {
            kind,
            handler: Box::new(handler),
            calls: Mutex::new(Vec::new()),
        }
    }

    pub fn calls(&self) -> Vec<WorkerTask> {
        self.calls.lock().map(|c| c.clone()).unwrap_or_default()
    }
}

fn apply_write(dir: &Path, rel: &str, content: &str) {
    let path = dir.join(rel);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, content);
}

impl WorkerRunner for MockWorkerRunner {
    fn kind(&self) -> WorkerKind {
        self.kind
    }

    fn execute(&self, task: &WorkerTask) -> ExecOutcome {
        let index = {
            let mut calls = self.calls.lock().expect("mock calls lock");
            calls.push(task.clone());
            calls.len() - 1
        };
        let resp = (self.handler)(task, index);
        for (rel, content) in &resp.writes {
            apply_write(&task.workdir, rel, content);
        }
        for rel in &resp.deletes {
            let _ = std::fs::remove_file(task.workdir.join(rel));
        }
        ExecOutcome {
            command: format!("mock-{}", self.kind),
            exit_code: Some(resp.exit_code),
            stdout: resp.stdout,
            stderr: resp.stderr,
            timed_out: false,
            duration_ms: 1,
            spawn_error: None,
            error_text: String::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_inside_run_mark_keeps_the_parent_value() {
        assert_eq!(super::super::inside_run_mark(None), "kantoku-fix");
        assert_eq!(super::super::inside_run_mark(Some("")), "kantoku-fix");
        assert_eq!(super::super::inside_run_mark(Some("  ")), "kantoku-fix");
        assert_eq!(super::super::inside_run_mark(Some("outer-x")), "outer-x");
        let env = super::super::developer_env();
        assert!(env.iter().any(|(k, v)| k == "DAIHON_AGENT" && v == "kantoku-developer"));
        assert!(env.iter().any(|(k, v)| k == "GEKIDAN_INSIDE_RUN" && !v.trim().is_empty()));
    }

    #[test]
    fn task_env_reaches_every_agent_command() {
        let mut t = task(Path::new("/tmp/x"));
        t.env = vec![(super::super::DEVELOPER_MARK_ENV.into(), super::super::DEVELOPER_MARK_VALUE.into())];
        let mark = |c: &CommandSpec| c.env.get(super::super::DEVELOPER_MARK_ENV).cloned();
        assert_eq!(mark(&ClaudeWorkerRunner::new("claude").command(&t)).as_deref(), Some("kantoku-developer"));
        assert_eq!(mark(&CodexWorkerRunner::new("codex").command(&t)).as_deref(), Some("kantoku-developer"));
        assert_eq!(mark(&AgyWorkerRunner::new("agy").command(&t)).as_deref(), Some("kantoku-developer"));
        let cmd = super::super::CommandWorkerRunner::new("sh", vec![]);
        assert_eq!(mark(&cmd.command(&t, Path::new("/tmp/p.md"))).as_deref(), Some("kantoku-developer"));
        assert_eq!(mark(&ClaudeWorkerRunner::new("claude").command(&task(Path::new("/tmp/x")))), None, "目印は頼んだときだけ");
    }

    fn task(dir: &Path) -> WorkerTask {
        WorkerTask {
            worker: WorkerKind::Claude,
            prompt: "do it".into(),
            workdir: dir.to_path_buf(),
            timeout: Duration::from_secs(5),
            env: Vec::new(),
        }
    }

    #[test]
    fn markers_are_parsed() {
        let m = parse_markers(
            "work...\nKANTOKU_SUMMARY: added greet.sh\n- KANTOKU_VERIFY: `sh tests/t.sh`\nKANTOKU_USAGE: ./greet.sh Bob\nKANTOKU_VERIFY: sh tests/t.sh\n",
        );
        assert_eq!(m.summary.as_deref(), Some("added greet.sh"));
        assert_eq!(m.verify_commands, vec!["sh tests/t.sh"]);
        assert_eq!(m.usage_commands, vec!["./greet.sh Bob"]);
    }

    #[test]
    fn cli_commands_match_spec() {
        let dir = tempfile::tempdir().unwrap();
        let t = task(dir.path());
        let c = ClaudeWorkerRunner::new("claude").command(&t);
        assert_eq!(
            c.args,
            [
                "-p",
                "--permission-mode",
                "acceptEdits",
                "--allowedTools",
                "Bash",
                "--output-format",
                "stream-json",
                "--verbose",
                "--model",
                "claude-opus-5-5",
                "--effort",
                "high",
                "do it",
            ]
        );
        assert_eq!(c.env.get("DAIHON_INTERNAL_RUN").map(String::as_str), Some("1"));
        let c = CodexWorkerRunner::new("codex").command(&t);
        assert_eq!(c.args[..2], ["exec", "-C"]);
        assert!(c.args.windows(2).any(|w| w == ["-s", "workspace-write"]));
        assert!(c.args.iter().any(|a| a == "--json"));
        assert_eq!(c.env.get("DAIHON_INTERNAL_RUN").map(String::as_str), Some("1"));
        assert_eq!(c.args.last().unwrap(), "do it");
        let c = AgyWorkerRunner::new("agy").command(&t);
        assert_eq!(
            c.args,
            [
                "--disable-slash-commands",
                "--sandbox",
                "--dangerously-skip-permissions",
                "--output-format",
                "stream-json",
                "--print=do it",
            ]
        );
        assert_eq!(c.env.get("DAIHON_INTERNAL_RUN").map(String::as_str), Some("1"));
        let mut codex = CodexWorkerRunner::new("codex");
        codex.model = Some("gpt-5.4".into());
        codex.effort = Some("high".into());
        let c = codex.command(&t);
        assert!(c.args.windows(2).any(|w| w == ["-m", "gpt-5.4"]));
        assert!(c.args.windows(2).any(|w| w == ["-c", "model_reasoning_effort=high"]));

        let mut agy = AgyWorkerRunner::new("agy");
        agy.model = Some("gemini-3-pro".into());
        agy.effort = Some("xhigh".into());
        let c = agy.command(&t);
        assert_eq!(
            c.args,
            [
                "--disable-slash-commands",
                "--sandbox",
                "--dangerously-skip-permissions",
                "--output-format",
                "stream-json",
                "--model",
                "gemini-3-pro",
                "--effort",
                "xhigh",
                "--print=do it",
            ]
        );
        assert_eq!(c.cwd.as_deref(), Some(dir.path()));
    }

    #[test]
    fn silent_exit_zero_permission_denial_is_treated_as_failure() {
        let dir = tempfile::tempdir().unwrap();
        let mock = MockWorkerRunner::new(WorkerKind::Agy, |_, _| MockResponse {
            exit_code: 0,
            stdout: String::new(),
            stderr: "jetski: no output produced — a tool required the \"command\" permission".into(),
            ..Default::default()
        });
        let r = run_worker(&mock, &task(dir.path()));
        assert!(!r.success, "silent exit-0 permission denial must surface as failure");
    }

    #[test]
    fn missing_cli_is_reported_not_panicking() {
        let dir = tempfile::tempdir().unwrap();
        let r = run_worker(&ClaudeWorkerRunner::new("/nonexistent/claude"), &task(dir.path()));
        assert!(!r.success);
        assert!(r.spawn_error.is_some());
    }

    #[test]
    fn mock_runner_writes_files_and_records_calls() {
        let dir = tempfile::tempdir().unwrap();
        let mock = MockWorkerRunner::new(WorkerKind::Codex, |_, i| MockResponse {
            stdout: format!("call {i}\nKANTOKU_SUMMARY: ok"),
            writes: vec![("a/b.txt".into(), "x".into())],
            ..Default::default()
        });
        let r = run_worker(&mock, &task(dir.path()));
        assert!(r.success);
        assert_eq!(r.changed_files.len(), 1);
        assert_eq!(r.markers.summary.as_deref(), Some("ok"));
        assert_eq!(mock.calls().len(), 1);
    }

    #[test]
    fn worker_cli_commands_pass_attachment_dirs_and_codex_images() {
        let dir = tempfile::tempdir().unwrap();
        let png: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        let att = crate::attachments::save_attachment_bytes(dir.path(), "p1", "bug.png", Some("image/png"), png).unwrap();
        let att_dir = Path::new(&att.path).parent().unwrap().to_string_lossy().into_owned();
        let mut t = task(dir.path());
        t.prompt = crate::attachments::append_attachments_to_message("修正して", std::slice::from_ref(&att));

        let cl = ClaudeWorkerRunner::new("claude").command(&t);
        assert!(cl.args.windows(2).any(|w| w == ["--add-dir", att_dir.as_str()]));

        let cx = CodexWorkerRunner::new("codex").command(&t);
        assert!(cx.args.windows(2).any(|w| w == ["--add-dir", att_dir.as_str()]));
        assert!(cx.args.windows(2).any(|w| w == ["-i", att.path.as_str()]));

        let ag = AgyWorkerRunner::new("agy").command(&t);
        assert!(ag.args.windows(2).any(|w| w == ["--add-dir", att_dir.as_str()]));
    }
}

//! Local CLI transport (`claude` / `codex` / `agy` / custom) run as a clean,
//! read-only planning session in an empty scratch directory, so the overseer
//! never mutates code or loads project instruction files as its cwd, while
//! optionally granting read-only access to the target repository when answering
//! questions, clarifying requirements, or drafting plans.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::llm_brain::{LlmBrain, TextCompleter};
use super::stream::{CliStreamParser, StreamEvent};
use super::{BrainError, BrainResult};
use crate::process::{self, CommandSpec, ProcessProgress};
use crate::prompt_input::{move_prompt_to_stdin, PromptInput};
use crate::runtime_log::{secs, LogLevel, RuntimeLogger};
use crate::settings::{BrainSettings, CliKind};

/// How often a waiting CLI call reports "still running" in the runtime log.
pub const CLI_HEARTBEAT: Duration = Duration::from_secs(5);

pub type CliOverseerBrain = LlmBrain<CliCompleter>;

#[derive(Debug, Clone)]
pub struct CliCompleter {
    pub kind: CliKind,
    pub binary: String,
    pub model: String,
    pub effort: String,
    pub permission_mode: String,
    pub extra_args: Vec<String>,
    pub timeout: Duration,
    /// Empty working directory for the clean session (created on demand).
    pub scratch_dir: PathBuf,
    /// Runtime log for launch / heartbeat / stderr / exit lines.
    pub logger: RuntimeLogger,
    pub heartbeat: Duration,
}

impl CliCompleter {
    pub fn from_settings(b: &BrainSettings) -> Self {
        Self {
            kind: b.cli_kind,
            binary: b.cli_binary.clone(),
            model: b.cli_model.clone(),
            effort: b.cli_effort.clone(),
            permission_mode: b.cli_permission_mode.clone(),
            extra_args: b.cli_extra_args.clone(),
            timeout: Duration::from_secs(b.cli_timeout_secs),
            scratch_dir: std::env::temp_dir().join("kantoku-overseer-session"),
            logger: RuntimeLogger::disabled(),
            heartbeat: CLI_HEARTBEAT,
        }
    }

    pub fn with_logger(mut self, logger: RuntimeLogger) -> Self {
        self.logger = logger;
        self
    }

    /// The command line without the prompt, for the runtime log
    /// (e.g. `claude -p --model opus --effort high ...`).
    pub fn command_summary(&self) -> String {
        self.command_summary_with_repo(None)
    }

    pub fn command_summary_with_repo(&self, repo_root: Option<&Path>) -> String {
        let spec = self.command_with_repo("", repo_root);
        std::iter::once(spec.program.clone())
            .chain(
                spec.args
                    .iter()
                    .filter(|a| !a.is_empty() && a.as_str() != "--print=")
                    .map(|a| process::display_arg(a)),
            )
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// The exact command line for one completion without repository access.
    pub fn command(&self, prompt: &str) -> CommandSpec {
        self.command_with_repo(prompt, None)
    }

    /// The exact command line for one completion. When `repo_root` points to
    /// an existing directory, grants **read-only** access to that repository
    /// while keeping `cwd` in the clean scratch directory (for Claude / Agy)
    /// and enforcing read-only sandbox/mode across all CLI providers.
    pub fn command_with_repo(&self, prompt: &str, repo_root: Option<&Path>) -> CommandSpec {
        let valid_repo = repo_root.filter(|p| p.is_dir());
        let attachments = crate::attachments::extract_existing_attachments(prompt);
        let attachment_dirs = crate::attachments::extract_attachment_dirs(prompt);
        let base = CommandSpec::new(&self.binary).cwd(&self.scratch_dir);
        let non_empty = |s: &str| (!s.trim().is_empty()).then(|| s.to_string());
        let has_extra_flag = |flag: &str| self.extra_args.iter().any(|a| a == flag || a.starts_with(&format!("{flag}=")));
        match self.kind {
            CliKind::Claude => {
                let mut spec = base.arg("-p");
                if !has_extra_flag("--output-format") {
                    spec = spec.args([
                        "--output-format".to_string(),
                        "stream-json".to_string(),
                        "--verbose".to_string(),
                        "--include-partial-messages".to_string(),
                    ]);
                }
                if let Some(m) = non_empty(&self.model) {
                    spec = spec.args(["--model".to_string(), m]);
                }
                if let Some(e) = non_empty(&self.effort) {
                    spec = spec.args(["--effort".to_string(), e]);
                }
                if let Some(p) = non_empty(&self.permission_mode) {
                    spec = spec.args(["--permission-mode".to_string(), p]);
                }
                if valid_repo.is_some() || !attachment_dirs.is_empty() {
                    if let Some(dir) = valid_repo {
                        spec = spec.args(["--add-dir".to_string(), dir.to_string_lossy().into_owned()]);
                    }
                    for dir in &attachment_dirs {
                        if valid_repo != Some(dir.as_path()) {
                            spec = spec.args(["--add-dir".to_string(), dir.to_string_lossy().into_owned()]);
                        }
                    }
                    spec = spec
                        .args(["--tools".to_string(), "Read,Glob,Grep".to_string()])
                        .args(["--allowedTools".to_string(), "Read,Glob,Grep".to_string()])
                        .arg("--strict-mcp-config");
                } else {
                    spec = spec
                        .args(["--tools".to_string(), String::new()])
                        .arg("--strict-mcp-config");
                }
                spec.arg("--no-session-persistence")
                    .args(self.extra_args.clone())
                    .stdin(prompt)
            }
            CliKind::Codex => {
                let work_dir = valid_repo.unwrap_or(&self.scratch_dir);
                let mut spec = base
                    .arg("exec")
                    .arg("-C")
                    .arg(work_dir.to_string_lossy())
                    .args(["-s", "read-only", "--skip-git-repo-check"]);
                if !has_extra_flag("--json") {
                    spec = spec.arg("--json");
                }
                for dir in &attachment_dirs {
                    if dir.as_path() != work_dir {
                        spec = spec.args(["--add-dir".to_string(), dir.to_string_lossy().into_owned()]);
                    }
                }
                for att in attachments.iter().filter(|a| a.is_image) {
                    spec = spec.args(["-i".to_string(), att.path.to_string_lossy().into_owned()]);
                }
                if let Some(m) = non_empty(&self.model) {
                    spec = spec.args(["-m".to_string(), m]);
                }
                if let Some(e) = non_empty(&self.effort) {
                    spec = spec.args(["-c".to_string(), format!("model_reasoning_effort={e}")]);
                }
                spec.args(self.extra_args.clone()).arg(prompt)
            }
            CliKind::Agy => {
                let mut spec = base.args(["--disable-slash-commands", "--mode", "plan"]);
                if !has_extra_flag("--output-format") {
                    spec = spec.args(["--output-format", "stream-json"]);
                }
                if let Some(dir) = valid_repo {
                    spec = spec.args(["--add-dir".to_string(), dir.to_string_lossy().into_owned()]);
                }
                for dir in &attachment_dirs {
                    if valid_repo != Some(dir.as_path()) {
                        spec = spec.args(["--add-dir".to_string(), dir.to_string_lossy().into_owned()]);
                    }
                }
                if let Some(m) = non_empty(&self.model) {
                    spec = spec.args(["--model".to_string(), m]);
                }
                if let Some(e) = non_empty(&self.effort) {
                    spec = spec.args(["--effort".to_string(), e]);
                }
                spec.args(self.extra_args.clone()).arg(format!("--print={prompt}"))
            }
            CliKind::Custom => base.args(self.extra_args.clone()).stdin(prompt),
        }
    }

    /// 本番で起こす直前の形。codex と agy は、[`Self::command_with_repo`] の形から頼みを
    /// 引数から外して標準入力に移す（codex は頼みの位置を `-` に、agy は 1 行の JSON に包む）。
    /// claude と自分で決めたコマンドは、もともと標準入力で渡しているので変えない。
    pub fn launch_command(&self, prompt: &str, repo_root: Option<&Path>) -> CommandSpec {
        let spec = self.command_with_repo(prompt, repo_root);
        match self.kind {
            CliKind::Codex => move_prompt_to_stdin(spec, prompt, PromptInput::Codex),
            CliKind::Agy => move_prompt_to_stdin(spec, prompt, PromptInput::Agy),
            CliKind::Claude | CliKind::Custom => spec,
        }
    }

    fn complete_inner(
        &self,
        system: &str,
        user: &str,
        repo_root: Option<&Path>,
        mut on_delta: Option<&mut dyn FnMut(&str)>,
    ) -> BrainResult<String> {
        let source = format!("overseer/{}", self.label());
        let log = &self.logger;
        std::fs::create_dir_all(&self.scratch_dir).map_err(|e| {
            let msg = format!("scratch dir: {e}");
            log.error(&source, format!("CLI を準備できません: {msg}"));
            BrainError::Transport(msg)
        })?;
        let prompt = format!("{system}\n\n---\n\n{user}");
        let valid_repo = repo_root.filter(|p| p.is_dir());
        let spec = self.launch_command(&prompt, valid_repo);
        let model = if self.model.trim().is_empty() { "既定" } else { self.model.as_str() };
        log.info(
            &source,
            format!(
                "CLI 起動: {}（モデル: {model} / タイムアウト: {}s / プロンプト {} 文字{}）",
                self.command_summary_with_repo(valid_repo),
                self.timeout.as_secs(),
                prompt.chars().count(),
                if valid_repo.is_some() { " / リポジトリ読取可" } else { "" }
            ),
        );
        let mut parser = CliStreamParser::new(self.kind);
        let mut last_activity = Duration::ZERO;
        let idle_heartbeat_gap = self.heartbeat;
        let mut on_progress = |p: ProcessProgress| match p {
            ProcessProgress::Heartbeat { elapsed } => {
                // Only emit generic "still running" heartbeats when no real activity
                // arrived recently, so live tool/stdout logs are not buried in noise.
                if elapsed.saturating_sub(last_activity) >= idle_heartbeat_gap {
                    log.log(
                        LogLevel::Info,
                        &source,
                        format!("プロセス稼働中… ({}s 経過)", elapsed.as_secs()),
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
                    match ev {
                        StreamEvent::LogLine(msg) => {
                            log.log(LogLevel::Info, &source, msg, Some(elapsed));
                        }
                        StreamEvent::TextDelta(chunk) => {
                            if let Some(cb) = on_delta.as_deref_mut() {
                                cb(&chunk);
                            }
                        }
                    }
                }
            }
            ProcessProgress::Stderr { line, elapsed } => {
                last_activity = elapsed;
                log.log(LogLevel::Warn, &source, format!("stderr: {line}"), Some(elapsed));
            }
        };
        let heartbeat = log.is_enabled().then_some(self.heartbeat);
        let idle_timeout = (!self.timeout.is_zero()).then_some(self.timeout);
        let out = process::run_with_idle_timeout(&spec, idle_timeout, heartbeat, &mut on_progress).map_err(|e| {
            log.error(&source, format!("CLI を起動できません: {e}"));
            BrainError::Transport(e.to_string())
        })?;
        let took = Duration::from_millis(out.duration_ms);
        if out.timed_out {
            log.log(
                LogLevel::Error,
                &source,
                format!(
                    "CLI 無応答タイムアウト: {}s 間出力が途絶えたため打ち切りました（総経過 {}）",
                    self.timeout.as_secs(),
                    secs(took)
                ),
                Some(took),
            );
            return Err(BrainError::Transport(format!(
                "`{}` timed out after {}s of inactivity",
                self.binary,
                self.timeout.as_secs()
            )));
        }
        if out.exit_code != Some(0) {
            let tail = process::tail_lines(&out.stderr, 5);
            log.log(
                LogLevel::Error,
                &source,
                format!(
                    "CLI 異常終了: exit {:?}（{}）{}",
                    out.exit_code,
                    secs(took),
                    if tail.is_empty() { String::new() } else { format!(" — {tail}") }
                ),
                Some(took),
            );
            return Err(BrainError::Transport(format!(
                "`{}` exited with {:?}: {}",
                self.binary, out.exit_code, tail
            )));
        }
        let (final_text, trailing) = parser.finalize(&out.stdout);
        for ev in trailing {
            if let StreamEvent::LogLine(msg) = ev {
                log.log(LogLevel::Info, &source, msg, Some(took));
            }
        }
        log.log(
            LogLevel::Info,
            &source,
            format!("CLI 完了: exit 0（{}・出力 {} 文字）", secs(took), final_text.chars().count()),
            Some(took),
        );
        Ok(final_text)
    }
}

impl TextCompleter for CliCompleter {
    fn label(&self) -> String {
        let kind = match self.kind {
            CliKind::Claude => "claude",
            CliKind::Codex => "codex",
            CliKind::Agy => "agy",
            CliKind::Custom => "custom",
        };
        format!("cli:{kind}")
    }

    fn supports_repo_read(&self) -> bool {
        !matches!(self.kind, CliKind::Custom)
    }

    fn complete(&self, system: &str, user: &str) -> BrainResult<String> {
        self.complete_inner(system, user, None, None)
    }

    fn complete_with_repo(&self, system: &str, user: &str, repo_root: Option<&Path>) -> BrainResult<String> {
        self.complete_inner(system, user, repo_root, None)
    }

    fn complete_with_repo_stream(
        &self,
        system: &str,
        user: &str,
        repo_root: Option<&Path>,
        on_delta: &mut dyn FnMut(&str),
    ) -> BrainResult<String> {
        self.complete_inner(system, user, repo_root, Some(on_delta))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::BrainSettings;

    #[test]
    fn default_claude_command_is_clean_plan_session() {
        let c = CliCompleter::from_settings(&BrainSettings::default());
        let spec = c.command("hello");
        assert_eq!(spec.program, "claude");
        assert_eq!(
            spec.args,
            [
                "-p",
                "--output-format",
                "stream-json",
                "--verbose",
                "--include-partial-messages",
                "--model",
                "claude-opus-5-5",
                "--effort",
                "high",
                "--permission-mode",
                "plan",
                "--tools",
                "",
                "--strict-mcp-config",
                "--no-session-persistence"
            ]
        );
        assert_eq!(spec.stdin.as_deref(), Some("hello"));
        assert_eq!(spec.cwd.as_deref(), Some(c.scratch_dir.as_path()));
    }

    #[test]
    fn codex_agy_and_custom_variants() {
        let mut b = BrainSettings {
            cli_kind: CliKind::Codex,
            cli_binary: "codex".into(),
            cli_model: "".into(),
            ..Default::default()
        };
        let spec = CliCompleter::from_settings(&b).command("p");
        assert_eq!(spec.args[0], "exec");
        assert!(spec.args.windows(2).any(|w| w == ["-s", "read-only"]));
        assert!(spec.args.windows(2).any(|w| w == ["-c", "model_reasoning_effort=high"]));
        assert_eq!(spec.args.last().unwrap(), "p");

        b.cli_kind = CliKind::Agy;
        b.cli_binary = "agy".into();
        let spec = CliCompleter::from_settings(&b).command("p");
        assert!(spec.args.windows(2).any(|w| w == ["--mode", "plan"]));
        assert_eq!(spec.args.last().unwrap(), "--print=p");

        b.cli_kind = CliKind::Custom;
        b.cli_binary = "my-llm".into();
        b.cli_extra_args = vec!["--json".into()];
        let spec = CliCompleter::from_settings(&b).command("p");
        assert_eq!(spec.args, ["--json"]);
        assert_eq!(spec.stdin.as_deref(), Some("p"));
    }

    #[test]
    fn command_summary_hides_the_prompt() {
        let c = CliCompleter::from_settings(&BrainSettings::default());
        assert_eq!(
            c.command_summary(),
            "claude -p --output-format stream-json --verbose --include-partial-messages --model claude-opus-5-5 --effort high --permission-mode plan --tools --strict-mcp-config --no-session-persistence"
        );
        let b = BrainSettings {
            cli_kind: CliKind::Agy,
            cli_binary: "agy".into(),
            ..Default::default()
        };
        let s = CliCompleter::from_settings(&b).command_summary();
        assert!(s.starts_with("agy --disable-slash-commands --mode plan"));
        assert!(!s.contains("--print"));
    }

    fn custom_cli(script: &str, log: &RuntimeLogger) -> CliCompleter {
        let b = BrainSettings {
            cli_kind: CliKind::Custom,
            cli_binary: "sh".into(),
            cli_model: "test-model".into(),
            cli_extra_args: vec!["-c".into(), script.into()],
            ..Default::default()
        };
        let mut c = CliCompleter::from_settings(&b).with_logger(log.clone());
        c.heartbeat = Duration::from_millis(100);
        c.scratch_dir = std::env::temp_dir().join(format!("kantoku-cli-test-{}", uuid::Uuid::new_v4()));
        c
    }

    #[test]
    fn complete_logs_launch_heartbeat_stderr_and_exit() {
        use crate::runtime_log::RuntimeLogBuffer;
        use std::sync::Arc;
        let buffer = Arc::new(RuntimeLogBuffer::default());
        let log = RuntimeLogger::new(buffer.clone());
        let c = custom_cli("cat >/dev/null; echo warming >&2; sleep 0.35; echo '{\"ok\":1}'", &log);
        let out = c.complete("sys", "user").unwrap();
        assert!(out.contains("ok"));
        let entries = buffer.list();
        let msgs: Vec<&str> = entries.iter().map(|e| e.message.as_str()).collect();
        assert!(msgs[0].starts_with("CLI 起動: sh -c"), "{msgs:?}");
        assert!(msgs[0].contains("モデル: test-model"));
        assert!(msgs.iter().any(|m| m.starts_with("プロセス稼働中…")), "{msgs:?}");
        assert!(msgs.contains(&"stderr: warming"), "{msgs:?}");
        assert!(msgs.last().unwrap().starts_with("CLI 完了: exit 0"));
        assert!(entries.iter().all(|e| e.source == "overseer/cli:custom"));
        assert!(entries.last().unwrap().elapsed_secs.is_some());
    }

    #[test]
    fn complete_logs_errors_and_timeouts() {
        use crate::runtime_log::RuntimeLogBuffer;
        use std::sync::Arc;
        let buffer = Arc::new(RuntimeLogBuffer::default());
        let log = RuntimeLogger::new(buffer.clone());
        let c = custom_cli("cat >/dev/null; echo 'not logged in' >&2; exit 2", &log);
        assert!(c.complete("s", "u").is_err());
        let last = buffer.list().pop().unwrap();
        assert_eq!(last.level, LogLevel::Error);
        assert!(last.message.contains("CLI 異常終了: exit Some(2)"));
        assert!(last.message.contains("not logged in"));

        let mut c = custom_cli("sleep 30", &log);
        c.timeout = Duration::from_millis(200);
        assert!(c.complete("s", "u").is_err());
        let last = buffer.list().pop().unwrap();
        assert_eq!(last.level, LogLevel::Error);
        assert!(last.message.starts_with("CLI 無応答タイムアウト"));
    }

    #[test]
    fn command_with_repo_grants_read_only_access_for_existing_dir_only() {
        let repo = tempfile::tempdir().unwrap();
        let repo_str = repo.path().to_string_lossy().into_owned();
        let missing = repo.path().join("does-not-exist");

        // Claude: clean scratch cwd + --add-dir + strict Read,Glob,Grep-only toolset & no MCP hang.
        let claude = CliCompleter::from_settings(&BrainSettings::default());
        let with_dir = claude.command_with_repo("hi", Some(repo.path()));
        assert_eq!(with_dir.cwd.as_deref(), Some(claude.scratch_dir.as_path()));
        assert!(with_dir.args.windows(2).any(|w| w == ["--add-dir", repo_str.as_str()]));
        assert!(with_dir.args.windows(2).any(|w| w == ["--tools", "Read,Glob,Grep"]));
        assert!(with_dir.args.windows(2).any(|w| w == ["--allowedTools", "Read,Glob,Grep"]));
        assert!(with_dir.args.iter().any(|a| a == "--strict-mcp-config"));
        // Missing dir falls back to no --add-dir and empty --tools "".
        let without_dir = claude.command_with_repo("hi", Some(&missing));
        assert!(!without_dir.args.iter().any(|a| a == "--add-dir"));
        assert!(without_dir.args.windows(2).any(|w| w == ["--tools", ""]));

        // Codex: -C <repo> with -s read-only.
        let codex = CliCompleter::from_settings(&BrainSettings {
            cli_kind: CliKind::Codex,
            cli_binary: "codex".into(),
            ..Default::default()
        });
        let codex_spec = codex.command_with_repo("hi", Some(repo.path()));
        assert!(codex_spec.args.windows(2).any(|w| w == ["-C", repo_str.as_str()]));
        assert!(codex_spec.args.windows(2).any(|w| w == ["-s", "read-only"]));

        // Agy: clean scratch cwd + --mode plan + --add-dir <repo>.
        let agy = CliCompleter::from_settings(&BrainSettings {
            cli_kind: CliKind::Agy,
            cli_binary: "agy".into(),
            ..Default::default()
        });
        let agy_spec = agy.command_with_repo("hi", Some(repo.path()));
        assert_eq!(agy_spec.cwd.as_deref(), Some(agy.scratch_dir.as_path()));
        assert!(agy_spec.args.windows(2).any(|w| w == ["--mode", "plan"]));
        assert!(agy_spec.args.windows(2).any(|w| w == ["--add-dir", repo_str.as_str()]));
    }

    #[test]
    fn command_with_repo_grants_attachment_access_for_claude_codex_and_agy() {
        let dir = tempfile::tempdir().unwrap();
        let png: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        let att = crate::attachments::save_attachment_bytes(
            dir.path(),
            "p1",
            "shot.png",
            Some("image/png"),
            png,
        )
        .unwrap();
        let att_dir = Path::new(&att.path).parent().unwrap().to_string_lossy().into_owned();
        let prompt = crate::attachments::append_attachments_to_message("この画面を見て", std::slice::from_ref(&att));

        // Claude enables Read + --add-dir even without a repo_root!
        let claude = CliCompleter::from_settings(&BrainSettings::default());
        let c = claude.command_with_repo(&prompt, None);
        assert!(c.args.windows(2).any(|w| w == ["--add-dir", att_dir.as_str()]));
        assert!(c.args.windows(2).any(|w| w == ["--tools", "Read,Glob,Grep"]));

        // Codex passes `-i <image>` + `--add-dir <att_dir>`.
        let codex = CliCompleter::from_settings(&BrainSettings {
            cli_kind: CliKind::Codex,
            cli_binary: "codex".into(),
            ..Default::default()
        });
        let cx = codex.command_with_repo(&prompt, None);
        assert!(cx.args.windows(2).any(|w| w == ["-i", att.path.as_str()]));
        assert!(cx.args.windows(2).any(|w| w == ["--add-dir", att_dir.as_str()]));

        // Agy passes `--add-dir <att_dir>`.
        let agy = CliCompleter::from_settings(&BrainSettings {
            cli_kind: CliKind::Agy,
            cli_binary: "agy".into(),
            ..Default::default()
        });
        let ag = agy.command_with_repo(&prompt, None);
        assert!(ag.args.windows(2).any(|w| w == ["--add-dir", att_dir.as_str()]));
    }

    #[test]
    fn claude_stream_json_emits_live_tool_logs_and_text_deltas() {
        use crate::runtime_log::RuntimeLogBuffer;
        use std::sync::Arc;

        let dir = tempfile::tempdir().unwrap();
        let mock_claude = dir.path().join("mock-claude");
        let script = r#"#!/bin/sh
cat >/dev/null
printf '%s\n' '{"type":"system","subtype":"init","model":"claude-opus-5-5"}'
printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Read","input":{"file_path":"/tmp/eddy/src/ask.rs"}}]}}'
printf '%s\n' '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"原因は "}}}'
printf '%s\n' '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"ask.rs です。"}}}'
printf '%s\n' '{"type":"result","result":"原因は ask.rs です。","num_turns":2,"duration_ms":1200}'
"#;
        std::fs::write(&mock_claude, script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&mock_claude).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&mock_claude, perms).unwrap();
        }

        let buffer = Arc::new(RuntimeLogBuffer::default());
        let log = RuntimeLogger::new(buffer.clone());
        let b = BrainSettings {
            cli_kind: CliKind::Claude,
            cli_binary: mock_claude.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let mut completer = CliCompleter::from_settings(&b).with_logger(log);
        completer.scratch_dir = dir.path().join("scratch");

        let mut chunks = Vec::new();
        let final_text = completer
            .complete_with_repo_stream("sys", "user", None, &mut |c| chunks.push(c.to_string()))
            .unwrap();
        assert_eq!(final_text, "原因は ask.rs です。");
        assert_eq!(chunks, vec!["原因は ", "ask.rs です。"]);

        let msgs: Vec<String> = buffer.list().into_iter().map(|e| e.message).collect();
        assert!(
            msgs.iter().any(|m| m.contains("Read") && m.contains("ask.rs")),
            "expected live tool log in runtime log: {msgs:?}"
        );
    }
}

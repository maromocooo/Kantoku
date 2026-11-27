//! Local CLI transport (`claude` / `codex` / `agy` / custom) run as a clean,
//! read-only planning session in an empty scratch directory, so the overseer
//! never sees repository detail logs or project instruction files.

use std::path::PathBuf;
use std::time::Duration;

use super::llm_brain::{LlmBrain, TextCompleter};
use super::{BrainError, BrainResult};
use crate::process::{self, CommandSpec, ProcessProgress};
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
            timeout: Duration::from_secs(b.cli_timeout_secs.max(1)),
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
        let spec = self.command("");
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

    /// The exact command line for one completion (prompt included).
    pub fn command(&self, prompt: &str) -> CommandSpec {
        let base = CommandSpec::new(&self.binary).cwd(&self.scratch_dir);
        let non_empty = |s: &str| (!s.trim().is_empty()).then(|| s.to_string());
        match self.kind {
            CliKind::Claude => {
                let mut spec = base.arg("-p");
                if let Some(m) = non_empty(&self.model) {
                    spec = spec.args(["--model".to_string(), m]);
                }
                if let Some(e) = non_empty(&self.effort) {
                    spec = spec.args(["--effort".to_string(), e]);
                }
                if let Some(p) = non_empty(&self.permission_mode) {
                    spec = spec.args(["--permission-mode".to_string(), p]);
                }
                spec.arg("--no-session-persistence")
                    .args(self.extra_args.clone())
                    .stdin(prompt)
            }
            CliKind::Codex => {
                let mut spec = base
                    .arg("exec")
                    .arg("-C")
                    .arg(self.scratch_dir.to_string_lossy())
                    .args(["-s", "read-only", "--skip-git-repo-check"]);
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

    fn complete(&self, system: &str, user: &str) -> BrainResult<String> {
        let source = format!("overseer/{}", self.label());
        let log = &self.logger;
        std::fs::create_dir_all(&self.scratch_dir).map_err(|e| {
            let msg = format!("scratch dir: {e}");
            log.error(&source, format!("CLI を準備できません: {msg}"));
            BrainError::Transport(msg)
        })?;
        let prompt = format!("{system}\n\n---\n\n{user}");
        let spec = self.command(&prompt);
        let model = if self.model.trim().is_empty() { "既定" } else { self.model.as_str() };
        log.info(
            &source,
            format!(
                "CLI 起動: {}（モデル: {model} / タイムアウト: {}s / プロンプト {} 文字）",
                self.command_summary(),
                self.timeout.as_secs(),
                prompt.chars().count()
            ),
        );
        let mut on_progress = |p: ProcessProgress| match p {
            ProcessProgress::Heartbeat { elapsed } => {
                log.log(
                    LogLevel::Info,
                    &source,
                    format!("プロセス稼働中… ({}s 経過)", elapsed.as_secs()),
                    Some(elapsed),
                );
            }
            ProcessProgress::Stderr { line, elapsed } => {
                log.log(LogLevel::Warn, &source, format!("stderr: {line}"), Some(elapsed));
            }
        };
        let heartbeat = log.is_enabled().then_some(self.heartbeat);
        let out = process::run_with_progress(&spec, self.timeout, heartbeat, &mut on_progress).map_err(|e| {
            log.error(&source, format!("CLI を起動できません: {e}"));
            BrainError::Transport(e.to_string())
        })?;
        let took = Duration::from_millis(out.duration_ms);
        if out.timed_out {
            log.log(
                LogLevel::Error,
                &source,
                format!("CLI タイムアウト: {}s で打ち切りました", self.timeout.as_secs()),
                Some(took),
            );
            return Err(BrainError::Transport(format!(
                "`{}` timed out after {}s",
                self.binary,
                self.timeout.as_secs()
            )));
        }
        if out.exit_code != Some(0) {
            let tail = process::tail_lines(&out.stderr, 5);
            log.log(
                LogLevel::Error,
                &source,
                format!("CLI 異常終了: exit {:?}（{}）{}", out.exit_code, secs(took), if tail.is_empty() { String::new() } else { format!(" — {tail}") }),
                Some(took),
            );
            return Err(BrainError::Transport(format!(
                "`{}` exited with {:?}: {}",
                self.binary, out.exit_code, tail
            )));
        }
        log.log(
            LogLevel::Info,
            &source,
            format!("CLI 完了: exit 0（{}・出力 {} 文字）", secs(took), out.stdout.chars().count()),
            Some(took),
        );
        Ok(out.stdout)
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
            ["-p", "--model", "claude-opus-5-5", "--effort", "high", "--permission-mode", "plan", "--no-session-persistence"]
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
            "claude -p --model claude-opus-5-5 --effort high --permission-mode plan --no-session-persistence"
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
        assert!(last.message.starts_with("CLI タイムアウト"));
    }
}

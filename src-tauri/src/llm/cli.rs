//! Local CLI transport (`claude` / `codex` / `agy` / custom) run as a clean,
//! read-only planning session in an empty scratch directory, so the overseer
//! never sees repository detail logs or project instruction files.

use std::path::PathBuf;
use std::time::Duration;

use super::llm_brain::{LlmBrain, TextCompleter};
use super::{BrainError, BrainResult};
use crate::process::{self, CommandSpec};
use crate::settings::{BrainSettings, CliKind};

pub type CliOverseerBrain = LlmBrain<CliCompleter>;

#[derive(Debug, Clone, PartialEq, Eq)]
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
        }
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
        std::fs::create_dir_all(&self.scratch_dir)
            .map_err(|e| BrainError::Transport(format!("scratch dir: {e}")))?;
        let prompt = format!("{system}\n\n---\n\n{user}");
        let spec = self.command(&prompt);
        let out = process::run(&spec, self.timeout).map_err(|e| BrainError::Transport(e.to_string()))?;
        if out.timed_out {
            return Err(BrainError::Transport(format!(
                "`{}` timed out after {}s",
                self.binary,
                self.timeout.as_secs()
            )));
        }
        if out.exit_code != Some(0) {
            return Err(BrainError::Transport(format!(
                "`{}` exited with {:?}: {}",
                self.binary,
                out.exit_code,
                process::tail_lines(&out.stderr, 5)
            )));
        }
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
            ["-p", "--model", "opus", "--effort", "high", "--permission-mode", "plan", "--no-session-persistence"]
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
}

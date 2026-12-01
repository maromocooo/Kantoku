//! Judge settings (TOML) and building a judge from them.
//!
//! ```toml
//! kind = "command"            # heuristic (alias: local) | command | off
//! log_path = ".kantoku/judge/log.jsonl"   # "" turns logging off
//!
//! [command]
//! program = "/path/to/local-judge"
//! args = ["--model", "small"]
//! timeout_ms = 10000
//! name = "local-small"
//!
//! [thresholds]
//! promote_without_script = 0.95
//!
//! [shadow]                    # optional: a second judge asked the same
//! kind = "heuristic"          # questions, logged only (for comparison)
//! ```

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::log::{JudgeLog, LoggedJudge};
use crate::{CommandJudge, HeuristicConfig, HeuristicJudge, Judge, JudgeError, OffJudge, Question, Thresholds, Verdict};

/// Which judge to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JudgeKind {
    /// [`HeuristicJudge`]: local, model-free.
    #[default]
    #[serde(alias = "local")]
    Heuristic,
    /// [`CommandJudge`]: an external command.
    Command,
    /// [`OffJudge`]: always unknown.
    Off,
}

/// `[command]` section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandConfig {
    pub program: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    /// Judge name in verdicts and logs. Defaults to `cmd:<program file name>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Working directory for the command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
}

fn default_timeout_ms() -> u64 {
    10_000
}

/// Default log location, relative to the project root.
pub const DEFAULT_LOG_PATH: &str = ".kantoku/judge/log.jsonl";

/// Default settings file location, relative to the project root.
pub const DEFAULT_CONFIG_PATH: &str = ".kantoku/judge.toml";

/// Judge settings. Every field has a default, so an empty file is valid.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct JudgeConfig {
    pub kind: JudgeKind,
    /// JSONL log of every judgement. Empty = no log. Relative paths are
    /// resolved by [`JudgeConfig::resolve_paths`] (or against the current
    /// directory if never resolved).
    pub log_path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<CommandConfig>,
    pub thresholds: Thresholds,
    pub heuristic: HeuristicConfig,
    /// A second judge asked the same questions. Its answers are only logged
    /// (to its own `log_path`, or this one's if it has none).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shadow: Option<Box<JudgeConfig>>,
}

impl Default for JudgeConfig {
    fn default() -> Self {
        JudgeConfig {
            kind: JudgeKind::default(),
            log_path: PathBuf::from(DEFAULT_LOG_PATH),
            command: None,
            thresholds: Thresholds::default(),
            heuristic: HeuristicConfig::default(),
            shadow: None,
        }
    }
}

impl JudgeConfig {
    pub fn from_toml_str(s: &str) -> Result<Self, JudgeError> {
        let c: JudgeConfig =
            toml::from_str(s).map_err(|e| JudgeError::Config(e.to_string()))?;
        c.validate()?;
        Ok(c)
    }

    pub fn to_toml_string(&self) -> Result<String, JudgeError> {
        toml::to_string(self).map_err(|e| JudgeError::Config(e.to_string()))
    }

    /// Load from a file; a missing file gives the defaults.
    pub fn load(path: &Path) -> Result<Self, JudgeError> {
        match std::fs::read_to_string(path) {
            Ok(s) => Self::from_toml_str(&s),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    /// Save to a file (creates directories).
    pub fn save(&self, path: &Path) -> Result<(), JudgeError> {
        self.validate()?;
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, self.to_toml_string()?)?;
        Ok(())
    }

    /// `<root>/.kantoku/judge.toml`.
    pub fn default_path(root: &Path) -> PathBuf {
        root.join(DEFAULT_CONFIG_PATH)
    }

    /// Load `<root>/.kantoku/judge.toml` (defaults if missing) with relative
    /// paths resolved against `root`.
    pub fn load_for_root(root: &Path) -> Result<Self, JudgeError> {
        let mut c = Self::load(&Self::default_path(root))?;
        c.resolve_paths(root);
        Ok(c)
    }

    /// Make relative `log_path` / `command.cwd` absolute against `base`
    /// (also in the shadow config).
    pub fn resolve_paths(&mut self, base: &Path) {
        if !self.log_path.as_os_str().is_empty() && self.log_path.is_relative() {
            self.log_path = base.join(&self.log_path);
        }
        if let Some(cwd) = self.command.as_mut().and_then(|c| c.cwd.as_mut()) {
            if cwd.is_relative() {
                *cwd = base.join(&*cwd);
            }
        }
        if let Some(s) = self.shadow.as_mut() {
            s.resolve_paths(base);
        }
    }

    pub fn validate(&self) -> Result<(), JudgeError> {
        self.thresholds.validate()?;
        if self.kind == JudgeKind::Command {
            match &self.command {
                None => return Err(JudgeError::Config("kind = \"command\" needs a [command] section".into())),
                Some(c) if c.program.trim().is_empty() => {
                    return Err(JudgeError::Config("command.program is empty".into()))
                }
                Some(c) if c.timeout_ms == 0 => {
                    return Err(JudgeError::Config("command.timeout_ms must be > 0".into()))
                }
                _ => {}
            }
        }
        if let Some(s) = &self.shadow {
            if s.shadow.is_some() {
                return Err(JudgeError::Config("a shadow judge cannot have its own shadow".into()));
            }
            s.validate()?;
        }
        Ok(())
    }

    /// Apply a `--use` value: `local` / `heuristic`, `off`, or
    /// `cmd:<command line>` (split like a shell would, with quotes).
    /// Other settings (thresholds, log) are kept.
    pub fn apply_use(&mut self, spec: &str) -> Result<(), JudgeError> {
        let spec = spec.trim();
        match spec {
            "local" | "heuristic" => self.kind = JudgeKind::Heuristic,
            "off" => self.kind = JudgeKind::Off,
            _ => {
                let Some(line) = spec.strip_prefix("cmd:") else {
                    return Err(JudgeError::Config(format!(
                        "unknown judge {spec:?} (use local, off, or cmd:<command>)"
                    )));
                };
                let mut words = split_command_line(line)?.into_iter();
                let program = words
                    .next()
                    .ok_or_else(|| JudgeError::Config("cmd: needs a command".into()))?;
                let timeout_ms = self.command.as_ref().map_or_else(default_timeout_ms, |c| c.timeout_ms);
                self.kind = JudgeKind::Command;
                self.command = Some(CommandConfig {
                    program,
                    args: words.collect(),
                    timeout_ms,
                    name: None,
                    cwd: None,
                });
            }
        }
        self.validate()
    }

    /// The name the built judge will have (for `kantoku judge` output and
    /// for picking records out of a shared log).
    pub fn judge_name(&self) -> String {
        match self.kind {
            JudgeKind::Heuristic => "heuristic".into(),
            JudgeKind::Off => "off".into(),
            JudgeKind::Command => self.command.as_ref().map_or_else(
                || "command".into(),
                |c| c.name.clone().unwrap_or_else(|| command_judge(c).name().to_string()),
            ),
        }
    }
}

fn command_judge(c: &CommandConfig) -> CommandJudge {
    let mut j = CommandJudge::new(c.program.clone(), c.args.clone())
        .with_timeout(Duration::from_millis(c.timeout_ms));
    if let Some(n) = &c.name {
        j = j.with_name(n.clone());
    }
    if let Some(d) = &c.cwd {
        j = j.with_cwd(d.clone());
    }
    j
}

fn build_bare(cfg: &JudgeConfig) -> Result<Box<dyn Judge>, JudgeError> {
    Ok(match cfg.kind {
        JudgeKind::Heuristic => Box::new(HeuristicJudge::new(cfg.heuristic.clone())),
        JudgeKind::Off => Box::new(OffJudge),
        JudgeKind::Command => {
            let c = cfg
                .command
                .as_ref()
                .ok_or_else(|| JudgeError::Config("kind = \"command\" needs a [command] section".into()))?;
            Box::new(command_judge(c))
        }
    })
}

fn with_log(judge: Box<dyn Judge>, path: &Path) -> Box<dyn Judge> {
    if path.as_os_str().is_empty() {
        judge
    } else {
        Box::new(LoggedJudge::new(judge, JudgeLog::new(path)))
    }
}

/// Build the configured judge, wrapped with logging (if `log_path` is set)
/// and with its shadow (if any).
pub fn build_judge(cfg: &JudgeConfig) -> Result<Box<dyn Judge>, JudgeError> {
    cfg.validate()?;
    let primary = with_log(build_bare(cfg)?, &cfg.log_path);
    let Some(shadow_cfg) = &cfg.shadow else {
        return Ok(primary);
    };
    let shadow_log = if shadow_cfg.log_path.as_os_str().is_empty() {
        &cfg.log_path
    } else {
        &shadow_cfg.log_path
    };
    let shadow = with_log(build_bare(shadow_cfg)?, shadow_log);
    Ok(Box::new(ShadowJudge::new(primary, shadow)))
}

/// Asks two judges the same question and returns the primary's verdict. The
/// shadow's answer (or error) is discarded here; wrap it in a
/// [`LoggedJudge`] to keep it. Runs the shadow after the primary, on the
/// same thread, so it adds its latency.
pub struct ShadowJudge {
    primary: Box<dyn Judge>,
    shadow: Box<dyn Judge>,
}

impl ShadowJudge {
    pub fn new(primary: Box<dyn Judge>, shadow: Box<dyn Judge>) -> Self {
        ShadowJudge { primary, shadow }
    }
}

impl Judge for ShadowJudge {
    fn name(&self) -> &str {
        self.primary.name()
    }

    fn judge(&self, q: &Question) -> Result<Verdict, JudgeError> {
        let result = self.primary.judge(q);
        let _ = self.shadow.judge(q);
        result
    }
}

/// Split a command line into words: whitespace separates, `'...'` and
/// `"..."` group, `\` escapes the next character (outside single quotes).
pub fn split_command_line(line: &str) -> Result<Vec<String>, JudgeError> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut chars = line.chars();
    let mut quote: Option<char> = None;
    while let Some(ch) = chars.next() {
        match (quote, ch) {
            (Some('\''), '\'') | (Some('"'), '"') => quote = None,
            (Some('\''), c) => cur.push(c),
            (_, '\\') => {
                let next = chars
                    .next()
                    .ok_or_else(|| JudgeError::Config("trailing backslash in command".into()))?;
                cur.push(next);
                in_word = true;
            }
            (Some(_), c) => cur.push(c),
            (None, '\'' | '"') => {
                quote = Some(ch);
                in_word = true;
            }
            (None, c) if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            (None, c) => {
                cur.push(c);
                in_word = true;
            }
        }
    }
    if quote.is_some() {
        return Err(JudgeError::Config("unclosed quote in command".into()));
    }
    if in_word {
        words.push(cur);
    }
    Ok(words)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{read_log, Answer, MockJudge, QuestionKind};

    #[test]
    fn empty_toml_is_default() {
        let c = JudgeConfig::from_toml_str("").unwrap();
        assert_eq!(c, JudgeConfig::default());
        assert_eq!(c.kind, JudgeKind::Heuristic);
    }

    #[test]
    fn full_toml_and_roundtrip() {
        let src = r#"
kind = "command"
log_path = "logs/judge.jsonl"

[command]
program = "/opt/judge/run"
args = ["--model", "small"]
timeout_ms = 2500
name = "local-small"

[thresholds]
promote_without_script = 0.97
escalate_below = 0.6

[heuristic]
stuck_repeat = 4

[shadow]
kind = "local"
log_path = ""
"#;
        let c = JudgeConfig::from_toml_str(src).unwrap();
        assert_eq!(c.kind, JudgeKind::Command);
        let cmd = c.command.as_ref().unwrap();
        assert_eq!(cmd.args, ["--model", "small"]);
        assert_eq!(cmd.timeout_ms, 2500);
        assert_eq!(c.thresholds.promote_without_script, 0.97);
        assert_eq!(c.thresholds.revert_min, Thresholds::default().revert_min);
        assert_eq!(c.heuristic.stuck_repeat, 4);
        assert_eq!(c.shadow.as_ref().unwrap().kind, JudgeKind::Heuristic);
        assert_eq!(c.judge_name(), "local-small");
        let back = JudgeConfig::from_toml_str(&c.to_toml_string().unwrap()).unwrap();
        assert_eq!(back, c);
    }

    #[test]
    fn invalid_configs() {
        assert!(JudgeConfig::from_toml_str("kind = \"command\"").is_err());
        assert!(JudgeConfig::from_toml_str("kind = \"jev\"").is_err());
        assert!(JudgeConfig::from_toml_str("knd = \"off\"").is_err());
        assert!(JudgeConfig::from_toml_str("[thresholds]\nrevert_min = 2.0").is_err());
        assert!(JudgeConfig::from_toml_str("kind = \"command\"\n[command]\nprogram = \"x\"\ntimeout_ms = 0").is_err());
        assert!(JudgeConfig::from_toml_str("[shadow]\n[shadow.shadow]").is_err());
    }

    #[test]
    fn apply_use_specs() {
        let mut c = JudgeConfig::default();
        c.apply_use("cmd:/opt/j/run --model 'small model'").unwrap();
        assert_eq!(c.kind, JudgeKind::Command);
        let cmd = c.command.clone().unwrap();
        assert_eq!(cmd.program, "/opt/j/run");
        assert_eq!(cmd.args, ["--model", "small model"]);
        assert_eq!(c.judge_name(), "cmd:run");
        c.apply_use("off").unwrap();
        assert_eq!(c.kind, JudgeKind::Off);
        c.apply_use("local").unwrap();
        assert_eq!(c.kind, JudgeKind::Heuristic);
        assert!(c.apply_use("jev").is_err());
        assert!(c.apply_use("cmd:").is_err());
        assert!(c.apply_use("cmd:'unclosed").is_err());
    }

    #[test]
    fn split_words() {
        assert_eq!(
            split_command_line(r#"a "b c" d\ e '' f"#).unwrap(),
            ["a", "b c", "d e", "", "f"]
        );
        assert!(split_command_line("a\\").is_err());
    }

    #[test]
    fn save_load_and_resolve_for_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(JudgeConfig::load_for_root(root).unwrap().log_path, root.join(DEFAULT_LOG_PATH));
        let mut c = JudgeConfig::default();
        c.apply_use("off").unwrap();
        c.save(&JudgeConfig::default_path(root)).unwrap();
        let loaded = JudgeConfig::load_for_root(root).unwrap();
        assert_eq!(loaded.kind, JudgeKind::Off);
        assert!(loaded.log_path.is_absolute());
    }

    #[test]
    fn build_logs_primary_and_shadow_to_one_file() {
        let dir = tempfile::tempdir().unwrap();
        let src = "kind = \"off\"\nlog_path = \"j.jsonl\"\n[shadow]\nkind = \"heuristic\"\nlog_path = \"\"\n";
        let mut c = JudgeConfig::from_toml_str(src).unwrap();
        c.resolve_paths(dir.path());
        let j = build_judge(&c).unwrap();
        assert_eq!(j.name(), "off");
        let v = j.judge(&Question::new(QuestionKind::Stuck, "?")).unwrap();
        assert!(v.answer.is_unknown());
        let recs = read_log(&dir.path().join("j.jsonl")).unwrap();
        let names: Vec<&str> = recs.iter().map(|r| r.judge.as_str()).collect();
        assert_eq!(names, ["off", "heuristic"]);
    }

    #[test]
    fn build_without_log() {
        let mut c = JudgeConfig::default();
        c.log_path = PathBuf::new();
        let j = build_judge(&c).unwrap();
        assert_eq!(j.name(), "heuristic");
    }

    #[test]
    fn shadow_errors_do_not_affect_primary() {
        let shadow = MockJudge::new([]);
        shadow.push_error("down");
        let s = ShadowJudge::new(Box::new(MockJudge::new([Answer::yes(0.8)])), Box::new(shadow));
        assert_eq!(s.judge(&Question::default()).unwrap().answer, Answer::yes(0.8));
    }
}

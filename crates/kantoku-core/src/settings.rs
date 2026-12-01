//! Persistent application settings (stored as one JSON document in the
//! SQLite `settings` table).
//!
//! * Overseer brain provider: `cli` (default, local `claude` / `codex` /
//!   `agy`), `anthropic_api`, `openai_api` or `deterministic` (offline).
//! * Worker CLI binaries / model / effort, Daihon binary path and the
//!   orchestration limits.
//!
//! API keys are optional; when not stored they fall back to the
//! `ANTHROPIC_API_KEY` / `OPENAI_API_KEY` environment variables. Keys are
//! never returned to the UI in clear text (see [`SettingsView`]).

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::memory::{MemoryError, MemoryStore};
use crate::workers::WorkerKind;

pub const SETTINGS_KEY: &str = "kantoku.settings";
pub const ANTHROPIC_KEY_ENV: &str = "ANTHROPIC_API_KEY";
pub const OPENAI_KEY_ENV: &str = "OPENAI_API_KEY";
pub const DAIHON_NTFY_TOPIC_ENV: &str = "DAIHON_NTFY_TOPIC";
pub const KANTOKU_NTFY_TOKEN_ENV: &str = "KANTOKU_NTFY_TOKEN";
const MASK: &str = "********";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    #[default]
    Cli,
    AnthropicApi,
    OpenaiApi,
    Deterministic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CliKind {
    #[default]
    Claude,
    Codex,
    Agy,
    /// `cli_binary` + `cli_extra_args` only; the prompt goes to stdin.
    Custom,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrainSettings {
    pub provider: ProviderKind,
    pub cli_kind: CliKind,
    pub cli_binary: String,
    pub cli_model: String,
    pub cli_effort: String,
    pub cli_permission_mode: String,
    pub cli_extra_args: Vec<String>,
    pub cli_timeout_secs: u64,
    pub anthropic_api_key: Option<String>,
    pub anthropic_model: String,
    pub anthropic_base_url: String,
    pub openai_api_key: Option<String>,
    pub openai_model: String,
    pub openai_base_url: String,
    pub api_effort: String,
    pub api_timeout_secs: u64,
    /// Fall back to the offline deterministic brain when the provider fails.
    pub fallback_to_deterministic: bool,
    /// Optional model override for stuck-card diagnosis (defaults to overseer Claude Opus).
    pub diagnosis_model: Option<String>,
    /// Optional model override for parallel-race diff judging (defaults to overseer Claude Opus).
    pub judge_model: Option<String>,
}

impl Default for BrainSettings {
    fn default() -> Self {
        Self {
            provider: ProviderKind::Cli,
            cli_kind: CliKind::Claude,
            cli_binary: "claude".into(),
            cli_model: "claude-opus-5-5".into(),
            cli_effort: "high".into(),
            cli_permission_mode: "plan".into(),
            cli_extra_args: Vec::new(),
            cli_timeout_secs: 600,
            anthropic_api_key: None,
            anthropic_model: "claude-opus-5-5".into(),
            anthropic_base_url: "https://api.anthropic.com".into(),
            openai_api_key: None,
            openai_model: "gpt-6.1-sol".into(),
            openai_base_url: "https://api.openai.com".into(),
            api_effort: "high".into(),
            api_timeout_secs: 600,
            fallback_to_deterministic: true,
            diagnosis_model: None,
            judge_model: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkerSettings {
    pub claude_binary: String,
    pub claude_model: String,
    pub claude_effort: String,
    pub codex_binary: String,
    pub codex_model: Option<String>,
    pub codex_effort: Option<String>,
    pub agy_binary: String,
    pub agy_model: Option<String>,
    pub agy_effort: Option<String>,
    /// Default implementation worker when routing general/implementation tasks
    /// (default: `agy` = Gemini, while overseer/diagnosis/judge default to Claude Opus).
    pub default_implementer: WorkerKind,
    pub enabled: Vec<WorkerKind>,
    pub timeout_secs: u64,
}

impl Default for WorkerSettings {
    fn default() -> Self {
        Self {
            claude_binary: "claude".into(),
            claude_model: "claude-opus-5-5".into(),
            claude_effort: "high".into(),
            codex_binary: "codex".into(),
            codex_model: None,
            codex_effort: None,
            agy_binary: "agy".into(),
            agy_model: None,
            agy_effort: None,
            default_implementer: WorkerKind::Agy,
            enabled: vec![WorkerKind::Claude, WorkerKind::Codex, WorkerKind::Agy],
            timeout_secs: 1800,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionMode {
    /// Run autonomous loops inside the desktop app process (stops on app exit).
    #[default]
    InApp,
    /// Delegate autonomous runs to the background `kantoku --daemon` service so
    /// runs survive closing or restarting the desktop window.
    Daemon,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotifySettings {
    /// Enable smartphone push notifications & two-way replies via `ntfy`.
    pub enabled: bool,
    /// `ntfy` server base URL (default: `https://ntfy.sh`; self-hosted supported).
    pub ntfy_url: String,
    /// Outbound (and default reply) topic name. Falls back to `DAIHON_NTFY_TOPIC`.
    pub topic: Option<String>,
    /// Optional separate reply topic. When `None` / blank, uses the same topic
    /// with echo-tag filtering so mobile setup only needs one subscription.
    pub reply_topic: Option<String>,
    /// Optional Bearer access token for private/self-hosted `ntfy` topics (masked in UI).
    pub token: Option<String>,
    /// Notify when the overseer asks pre-plan questions or a worker hits a blocker.
    pub on_question: bool,
    /// Notify when a parallel part finishes unit tests and awaits user review.
    pub on_part_review: bool,
    /// Notify when Kantoku's own watch turns a scenario to `passed`.
    pub on_daihon_pass: bool,
}

impl Default for NotifySettings {
    fn default() -> Self {
        Self {
            enabled: false,
            ntfy_url: "https://ntfy.sh".into(),
            topic: None,
            reply_topic: None,
            token: None,
            on_question: true,
            on_part_review: true,
            on_daihon_pass: true,
        }
    }
}

impl NotifySettings {
    pub fn resolve_topic(&self, env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
        resolve_api_key(&self.topic, DAIHON_NTFY_TOPIC_ENV, env)
    }

    pub fn resolve_reply_topic(&self, env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
        self.reply_topic
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| self.resolve_topic(env))
    }

    pub fn resolve_token(&self, env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
        resolve_api_key(&self.token, KANTOKU_NTFY_TOKEN_ENV, env)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KantokuSettings {
    pub brain: BrainSettings,
    pub workers: WorkerSettings,
    /// Where autonomous plan runs execute (`in_app` vs `daemon`).
    pub execution_mode: ExecutionMode,
    /// Run Kantoku's own watch (the daihon-core runner) after all steps
    /// finish. (Settings saved by older versions may still carry a
    /// `daihon_binary` key; it is ignored — Kantoku no longer runs `daihon`.)
    pub daihon_watch_after_plan: bool,
    /// On plan approval, initialise Daihon if needed and register the plan as
    /// a scenario / togaki automatically (v1 scripts only; never the `daihon` command).
    pub daihon_auto_sync: bool,
    pub max_course_corrections: u32,
    pub verify_timeout_secs: u64,
    /// Experimental: decompose scenarios into parts and develop independent
    /// parts in parallel isolated git worktrees before running scenario tests.
    pub parallel_parts_mode: bool,
    /// Maximum number of worker agents running concurrently in parallel-parts
    /// mode (1..=16). The total number of parts itself has no upper limit.
    pub max_parallel_workers: usize,
    /// Default for pausing each part in `review_pending` after its unit tests
    /// pass so the user can inspect and approve or request revisions before merge.
    pub require_part_approval: bool,
    /// Ask high-leverage clarification questions before generating a plan when
    /// important requirements or design forks are undecided (no cap on count).
    pub clarify_before_plan: bool,
    /// Unified Daihon & Kantoku smartphone notification settings (`ntfy`).
    pub notify: NotifySettings,
    pub current_project_id: Option<String>,
}

impl Default for KantokuSettings {
    fn default() -> Self {
        Self {
            brain: BrainSettings::default(),
            workers: WorkerSettings::default(),
            execution_mode: ExecutionMode::InApp,
            daihon_watch_after_plan: false,
            daihon_auto_sync: true,
            max_course_corrections: 2,
            verify_timeout_secs: 600,
            parallel_parts_mode: true,
            max_parallel_workers: 3,
            require_part_approval: false,
            clarify_before_plan: true,
            notify: NotifySettings::default(),
            current_project_id: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeySource {
    Settings,
    Env,
    #[default]
    None,
}

/// Settings as shown to the UI: API keys & notify token masked, with their source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsView {
    pub settings: KantokuSettings,
    pub anthropic_key_source: KeySource,
    pub openai_key_source: KeySource,
    #[serde(default)]
    pub notify_topic_source: KeySource,
    #[serde(default)]
    pub notify_token_source: KeySource,
}

impl KantokuSettings {
    pub fn load(store: &MemoryStore) -> Result<Self, MemoryError> {
        match store.get_setting(SETTINGS_KEY)? {
            Some(json) => serde_json::from_str(&json)
                .map_err(|e| MemoryError::Invalid(format!("corrupt settings: {e}"))),
            None => Ok(Self::default()),
        }
    }

    pub fn save(&self, store: &MemoryStore) -> Result<(), MemoryError> {
        let json = serde_json::to_string(self).map_err(|e| MemoryError::Invalid(e.to_string()))?;
        store.set_setting(SETTINGS_KEY, &json)
    }

    /// Deep-merge a partial JSON document into these settings. Masked API
    /// keys (as returned by [`Self::view`]) are ignored; `null` clears a key.
    pub fn apply_patch(&self, patch: &Value) -> Result<Self, MemoryError> {
        let mut base = serde_json::to_value(self).map_err(|e| MemoryError::Invalid(e.to_string()))?;
        let mut patch = patch.clone();
        if let Some(brain) = patch.get_mut("brain").and_then(Value::as_object_mut) {
            for key in ["anthropic_api_key", "openai_api_key"] {
                if brain.get(key).and_then(Value::as_str) == Some(MASK) {
                    brain.remove(key);
                }
            }
        }
        if let Some(notify) = patch.get_mut("notify").and_then(Value::as_object_mut) {
            if notify.get("token").and_then(Value::as_str) == Some(MASK) {
                notify.remove("token");
            }
        }
        merge(&mut base, &patch);
        serde_json::from_value(base).map_err(|e| MemoryError::Invalid(format!("invalid settings: {e}")))
    }

    pub fn view_with_env(&self, env: &dyn Fn(&str) -> Option<String>) -> SettingsView {
        let mut s = self.clone();
        let anthropic_key_source = key_source(&s.brain.anthropic_api_key, ANTHROPIC_KEY_ENV, env);
        let openai_key_source = key_source(&s.brain.openai_api_key, OPENAI_KEY_ENV, env);
        let notify_topic_source = key_source(&s.notify.topic, DAIHON_NTFY_TOPIC_ENV, env);
        let notify_token_source = key_source(&s.notify.token, KANTOKU_NTFY_TOKEN_ENV, env);
        if s.brain.anthropic_api_key.is_some() {
            s.brain.anthropic_api_key = Some(MASK.into());
        }
        if s.brain.openai_api_key.is_some() {
            s.brain.openai_api_key = Some(MASK.into());
        }
        if s.notify.token.is_some() {
            s.notify.token = Some(MASK.into());
        }
        SettingsView {
            settings: s,
            anthropic_key_source,
            openai_key_source,
            notify_topic_source,
            notify_token_source,
        }
    }

    pub fn view(&self) -> SettingsView {
        self.view_with_env(&system_env)
    }

    pub fn worker_enabled(&self, kind: WorkerKind) -> bool {
        self.workers.enabled.contains(&kind)
    }
}

pub fn system_env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// Stored key first, then the environment variable; blank values are ignored.
pub fn resolve_api_key(
    stored: &Option<String>,
    env_name: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    stored
        .clone()
        .filter(|k| !k.trim().is_empty())
        .or_else(|| env(env_name).filter(|k| !k.trim().is_empty()))
}

fn key_source(stored: &Option<String>, env_name: &str, env: &dyn Fn(&str) -> Option<String>) -> KeySource {
    if stored.as_deref().is_some_and(|k| !k.trim().is_empty()) {
        KeySource::Settings
    } else if env(env_name).is_some_and(|k| !k.trim().is_empty()) {
        KeySource::Env
    } else {
        KeySource::None
    }
}

fn merge(base: &mut Value, patch: &Value) {
    match (base, patch) {
        (Value::Object(b), Value::Object(p)) => {
            for (k, v) in p {
                match b.get_mut(k) {
                    Some(existing) if existing.is_object() && v.is_object() => merge(existing, v),
                    _ => {
                        b.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (b, p) => *b = p.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn defaults_match_spec() {
        let s = KantokuSettings::default();
        assert_eq!(s.brain.provider, ProviderKind::Cli);
        assert_eq!(
            (s.brain.cli_binary.as_str(), s.brain.cli_model.as_str(), s.brain.cli_effort.as_str()),
            ("claude", "claude-opus-5-5", "high")
        );
        assert_eq!(s.brain.cli_permission_mode, "plan");
        assert!(s.daihon_auto_sync, "auto-sync to Daihon is on by default");
    }

    #[test]
    fn daihon_auto_sync_patch_and_legacy_documents() {
        let off = KantokuSettings::default()
            .apply_patch(&json!({"daihon_auto_sync": false}))
            .unwrap();
        assert!(!off.daihon_auto_sync);
        // Settings saved before the field existed default to on.
        let legacy: KantokuSettings = serde_json::from_str(r#"{"daihon_binary":"daihon"}"#).unwrap();
        assert!(legacy.daihon_auto_sync);
        let cfg = crate::orchestrator::OrchestratorConfig::from_settings(&off, "/tmp/k");
        assert!(!cfg.daihon_auto_sync);
        let cfg = crate::orchestrator::OrchestratorConfig::from_settings(&KantokuSettings::default(), "/tmp/k");
        assert!(cfg.daihon_auto_sync);
        assert!(!crate::orchestrator::OrchestratorConfig::new("/tmp/k").daihon_auto_sync);
    }

    #[test]
    fn persist_patch_and_reload() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("k.db");
        {
            let store = MemoryStore::open(&db).unwrap();
            let s = KantokuSettings::load(&store).unwrap();
            let s = s
                .apply_patch(&json!({
                    "brain": {"provider": "anthropic_api", "anthropic_api_key": "sk-test", "cli_kind": "agy"},
                    "daihon_binary": "/opt/daihon",
                    "max_course_corrections": 5
                }))
                .unwrap();
            s.save(&store).unwrap();
        }
        let store = MemoryStore::open(&db).unwrap();
        let s = KantokuSettings::load(&store).unwrap();
        assert_eq!(s.brain.provider, ProviderKind::AnthropicApi);
        assert_eq!(s.brain.cli_kind, CliKind::Agy);
        assert_eq!(s.brain.anthropic_api_key.as_deref(), Some("sk-test"));
        assert_eq!(s.brain.cli_model, "claude-opus-5-5", "untouched fields survive");
        assert_eq!(s.max_course_corrections, 5);
        assert!(
            !serde_json::to_string(&s).unwrap().contains("daihon_binary"),
            "the old daihon_binary key is accepted but no longer kept"
        );

        // The masked value from the UI does not overwrite the real key.
        let view = s.view_with_env(&|_| None);
        assert_eq!(view.settings.brain.anthropic_api_key.as_deref(), Some(MASK));
        assert_eq!(view.anthropic_key_source, KeySource::Settings);
        let round = s
            .apply_patch(&serde_json::to_value(&view.settings).unwrap())
            .unwrap();
        assert_eq!(round.brain.anthropic_api_key.as_deref(), Some("sk-test"));
        // null clears.
        let cleared = s.apply_patch(&json!({"brain": {"anthropic_api_key": null}})).unwrap();
        assert_eq!(cleared.brain.anthropic_api_key, None);
    }

    #[test]
    fn api_key_falls_back_to_env() {
        let env = |k: &str| (k == OPENAI_KEY_ENV).then(|| "sk-env".to_string());
        assert_eq!(resolve_api_key(&None, OPENAI_KEY_ENV, &env).as_deref(), Some("sk-env"));
        assert_eq!(
            resolve_api_key(&Some("sk-set".into()), OPENAI_KEY_ENV, &env).as_deref(),
            Some("sk-set")
        );
        assert_eq!(resolve_api_key(&Some(" ".into()), ANTHROPIC_KEY_ENV, &env), None);
        let view = KantokuSettings::default().view_with_env(&env);
        assert_eq!(view.openai_key_source, KeySource::Env);
        assert_eq!(view.anthropic_key_source, KeySource::None);
    }

    #[test]
    fn invalid_patch_is_rejected() {
        assert!(KantokuSettings::default()
            .apply_patch(&json!({"brain": {"provider": "nope"}}))
            .is_err());
    }

    #[test]
    fn worker_model_and_effort_patch_and_legacy_defaults() {
        let legacy: WorkerSettings = serde_json::from_str(
            r#"{"claude_binary":"claude","claude_model":"sonnet","claude_effort":"medium","codex_binary":"codex","codex_model":"gpt-5.4","agy_binary":"agy"}"#,
        )
        .unwrap();
        assert_eq!(legacy.codex_model.as_deref(), Some("gpt-5.4"));
        assert_eq!(legacy.codex_effort, None);
        assert_eq!(legacy.agy_effort, None);

        let patched = KantokuSettings::default()
            .apply_patch(&json!({
                "workers": {
                    "claude_model": "sonnet",
                    "claude_effort": "medium",
                    "codex_model": "gpt-5.4",
                    "codex_effort": "high",
                    "agy_model": "gemini-3-pro",
                    "agy_effort": "xhigh",
                    "timeout_secs": 900
                }
            }))
            .unwrap();
        assert_eq!(patched.workers.claude_model, "sonnet");
        assert_eq!(patched.workers.claude_effort, "medium");
        assert_eq!(patched.workers.codex_model.as_deref(), Some("gpt-5.4"));
        assert_eq!(patched.workers.codex_effort.as_deref(), Some("high"));
        assert_eq!(patched.workers.agy_model.as_deref(), Some("gemini-3-pro"));
        assert_eq!(patched.workers.agy_effort.as_deref(), Some("xhigh"));
        assert_eq!(patched.workers.timeout_secs, 900);

        let cleared = patched
            .apply_patch(&json!({"workers": {"codex_effort": null, "agy_model": null}}))
            .unwrap();
        assert_eq!(cleared.workers.codex_effort, None);
        assert_eq!(cleared.workers.agy_model, None);
        assert_eq!(cleared.workers.agy_effort.as_deref(), Some("xhigh"));
    }

    #[test]
    fn execution_mode_defaults_to_in_app_and_patches_to_daemon() {
        assert_eq!(KantokuSettings::default().execution_mode, ExecutionMode::InApp);
        let legacy: KantokuSettings = serde_json::from_str(r#"{"daihon_binary":"daihon"}"#).unwrap();
        assert_eq!(legacy.execution_mode, ExecutionMode::InApp);
        let daemon = KantokuSettings::default()
            .apply_patch(&json!({"execution_mode": "daemon"}))
            .unwrap();
        assert_eq!(daemon.execution_mode, ExecutionMode::Daemon);
    }

    #[test]
    fn default_settings_use_opus_for_overseer_and_gemini_for_implementer() {
        let s = KantokuSettings::default();
        // Overseer / diagnosis / judge default to Claude Opus.
        assert_eq!(s.brain.cli_kind, CliKind::Claude);
        assert_eq!(s.brain.cli_model, "claude-opus-5-5");
        assert_eq!(s.brain.diagnosis_model, None);
        assert_eq!(s.brain.judge_model, None);
        // Implementation worker defaults to Gemini (`agy`).
        assert_eq!(s.workers.default_implementer, WorkerKind::Agy);

        // OrchestratorConfig propagates default_implementer and WorkerRouter selects Agy for Implement.
        let cfg = crate::orchestrator::OrchestratorConfig::from_settings(&s, "/tmp/k");
        assert_eq!(cfg.default_implementer, Some(WorkerKind::Agy));
        let router = crate::workers::WorkerRouter::default()
            .with_default_implementer(s.workers.default_implementer);
        let paths = vec!["src/feature.ts".to_string()];
        let routed = router.route(&crate::workers::RoutingInput {
            title: "新機能を実装する",
            kind: Some(crate::workers::TaskKind::Implement),
            instructions: "コンポーネントを実装する",
            expected_paths: &paths,
            previous: None,
        });
        assert_eq!(routed.worker, WorkerKind::Agy);

        // Role models and default implementer can be patched cleanly.
        let patched = s
            .apply_patch(&json!({
                "brain": {
                    "diagnosis_model": "claude-opus-5-5",
                    "judge_model": "claude-opus-5-5"
                },
                "workers": {
                    "default_implementer": "claude"
                }
            }))
            .unwrap();
        assert_eq!(patched.brain.diagnosis_model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(patched.brain.judge_model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(patched.workers.default_implementer, WorkerKind::Claude);
    }
}

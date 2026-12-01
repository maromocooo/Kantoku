//! The overseer agent's brain.
//!
//! [`OverseerBrain`] is the single interface the orchestrator uses for every
//! judgement call: planning, interpreting worker results, answering memory
//! questions, writing the final report and free chat.
//!
//! Providers:
//! * [`CliOverseerBrain`] (default) — a local CLI (`claude -p --model opus
//!   --effort high --permission-mode plan`, or `codex` / `agy` / custom) run
//!   as a clean session in an empty directory. Only the summary, approved
//!   plan, minimal memory snippets and Daihon state are injected.
//! * [`ApiOverseerBrain`] — Anthropic Messages API or OpenAI Chat Completions
//!   via `ureq`, when an API key is configured.
//! * [`DeterministicBrain`] — rule-based, offline and reproducible; used for
//!   tests and as a fallback when the configured provider is unavailable.
//!
//! LLM-backed brains share prompt construction and JSON parsing in
//! [`LlmBrain`], so swapping providers changes only the transport.

mod api;
mod cli;
mod deterministic;
mod llm_brain;
pub mod stream;
pub mod types;

pub use api::{ApiCompleter, ApiFlavor, ApiOverseerBrain};
pub use cli::{CliCompleter, CliOverseerBrain};
pub use deterministic::{compose_correction as deterministic_correction, render_grounded_answer, render_not_found_answer, DeterministicBrain, MockOverseerBrain};
pub use llm_brain::{extract_json_object, LlmBrain, TextCompleter};
pub use types::*;

use std::sync::{Arc, Mutex};

use crate::runtime_log::RuntimeLogger;
use crate::settings::{
    resolve_api_key, KantokuSettings, ProviderKind, ANTHROPIC_KEY_ENV, OPENAI_KEY_ENV,
};

#[derive(Debug, thiserror::Error)]
pub enum BrainError {
    #[error("brain transport failed: {0}")]
    Transport(String),
    #[error("brain returned an unusable response: {0}")]
    BadResponse(String),
    #[error("brain is not configured: {0}")]
    NotConfigured(String),
}

pub type BrainResult<T> = std::result::Result<T, BrainError>;

pub trait OverseerBrain: Send + Sync {
    /// Provider label for logs (`cli:claude`, `anthropic_api`, `deterministic`, ...).
    fn name(&self) -> String;

    /// Optionally ask high-impact clarification questions before drafting a plan.
    /// Default implementation returns no questions (proceed directly to planning).
    fn clarify(&self, _req: &PlanRequest) -> BrainResult<ClarifyDraft> {
        Ok(ClarifyDraft::default())
    }

    /// Turn a request into an implementation plan (no implementation yet).
    fn plan(&self, req: &PlanRequest) -> BrainResult<PlanDraft>;

    /// Interpret a finished worker run and decide what happens next.
    fn review_and_decide_next(&self, req: &ReviewRequest) -> BrainResult<ReviewDecision>;

    /// Compose an answer grounded *only* in the given memory hits.
    fn answer_cross_project_qa(&self, req: &QaRequest) -> BrainResult<QaDraft>;

    /// Overview and usage steps for the final completion report.
    fn compose_final_report(&self, req: &ReportRequest) -> BrainResult<ReportDraft>;

    /// Free conversation with the user.
    fn chat(&self, req: &ChatRequest) -> BrainResult<String>;

    /// Free conversation with incremental streaming text deltas delivered via
    /// `on_delta` as soon as the underlying CLI / API produces output.
    fn chat_streaming(
        &self,
        req: &ChatRequest,
        on_delta: &mut dyn FnMut(&str),
    ) -> BrainResult<String> {
        let reply = self.chat(req)?;
        if !reply.is_empty() {
            on_delta(&reply);
        }
        Ok(reply)
    }

    /// Notices accumulated since the last call (e.g. provider fallbacks).
    fn take_notices(&self) -> Vec<String> {
        Vec::new()
    }

    /// Generate concrete, copy-pasteable human verification steps and commands
    /// for a `[manual]` capability check.
    fn generate_manual_guide(&self, req: &ManualGuideRequest) -> BrainResult<ManualGuideDraft> {
        let mut steps = Vec::new();
        if !req.usage_commands.is_empty() {
            steps.push("下のコマンドを実行して最新の成果物を起動またはインストールしてください。".into());
        }
        let docs: Vec<&String> = req
            .changed_files
            .iter()
            .filter(|f| f.starts_with("docs/") || f.ends_with(".md"))
            .take(3)
            .collect();
        if !docs.is_empty() {
            steps.push(format!(
                "記録・手順ドキュメント（{}）を開いて内容を確認してください。",
                docs.iter().map(|s| format!("`{s}`")).collect::<Vec<_>>().join("、")
            ));
        }
        steps.push(format!(
            "実機で操作し、「{}」が意図どおりに動くことを目視で確認してください。",
            req.check_title
        ));
        steps.push("問題なければ「確認OK（通ったにする）」、不具合があれば「ダメだった」に状況を記入してください。".into());
        Ok(ManualGuideDraft {
            steps,
            commands: req.usage_commands.clone(),
        })
    }
}

/// Uses `primary`, and the deterministic brain whenever `primary` fails, so
/// that the app keeps working without a CLI login or API key. Every fallback
/// is reported through [`OverseerBrain::take_notices`].
pub struct FallbackBrain {
    primary: Arc<dyn OverseerBrain>,
    fallback: DeterministicBrain,
    notices: Mutex<Vec<String>>,
    logger: RuntimeLogger,
}

impl FallbackBrain {
    pub fn new(primary: Arc<dyn OverseerBrain>) -> Self {
        Self {
            primary,
            fallback: DeterministicBrain::new(),
            notices: Mutex::new(Vec::new()),
            logger: RuntimeLogger::disabled(),
        }
    }

    pub fn with_logger(mut self, logger: RuntimeLogger) -> Self {
        self.logger = logger;
        self
    }

    fn attempt<T>(
        &self,
        what: &str,
        p: impl FnOnce(&dyn OverseerBrain) -> BrainResult<T>,
        f: impl FnOnce(&DeterministicBrain) -> BrainResult<T>,
    ) -> BrainResult<T> {
        match p(self.primary.as_ref()) {
            Ok(v) => Ok(v),
            Err(e) => {
                self.logger.warn(
                    "overseer",
                    format!("{}の{what}に失敗 → 決定論的ロジックで代替: {e}", self.primary.name()),
                );
                if let Ok(mut n) = self.notices.lock() {
                    n.push(format!(
                        "俯瞰エージェント（{}）の{what}に失敗したため、オフラインの決定論的ロジックで代替しました: {e}",
                        self.primary.name()
                    ));
                }
                f(&self.fallback)
            }
        }
    }
}

impl OverseerBrain for FallbackBrain {
    fn name(&self) -> String {
        format!("{}+fallback", self.primary.name())
    }
    fn clarify(&self, req: &PlanRequest) -> BrainResult<ClarifyDraft> {
        self.attempt("設計前の確認質問", |b| b.clarify(req), |b| b.clarify(req))
    }
    fn plan(&self, req: &PlanRequest) -> BrainResult<PlanDraft> {
        self.attempt("プランニング", |b| b.plan(req), |b| b.plan(req))
    }
    fn review_and_decide_next(&self, req: &ReviewRequest) -> BrainResult<ReviewDecision> {
        self.attempt(
            "結果レビュー",
            |b| b.review_and_decide_next(req),
            |b| b.review_and_decide_next(req),
        )
    }
    fn answer_cross_project_qa(&self, req: &QaRequest) -> BrainResult<QaDraft> {
        self.attempt(
            "回答生成",
            |b| b.answer_cross_project_qa(req),
            |b| b.answer_cross_project_qa(req),
        )
    }
    fn compose_final_report(&self, req: &ReportRequest) -> BrainResult<ReportDraft> {
        self.attempt(
            "完了レポート作成",
            |b| b.compose_final_report(req),
            |b| b.compose_final_report(req),
        )
    }
    fn chat(&self, req: &ChatRequest) -> BrainResult<String> {
        self.attempt("応答", |b| b.chat(req), |b| b.chat(req))
    }
    fn generate_manual_guide(&self, req: &ManualGuideRequest) -> BrainResult<ManualGuideDraft> {
        self.attempt(
            "手動確認手順の生成",
            |b| b.generate_manual_guide(req),
            |b| b.generate_manual_guide(req),
        )
    }
    fn chat_streaming(
        &self,
        req: &ChatRequest,
        on_delta: &mut dyn FnMut(&str),
    ) -> BrainResult<String> {
        match self.primary.chat_streaming(req, on_delta) {
            Ok(v) => Ok(v),
            Err(e) => {
                self.logger.warn(
                    "overseer",
                    format!("{}の応答に失敗 → 決定論的ロジックで代替: {e}", self.primary.name()),
                );
                if let Ok(mut n) = self.notices.lock() {
                    n.push(format!(
                        "俯瞰エージェント（{}）の応答に失敗したため、オフラインの決定論的ロジックで代替しました: {e}",
                        self.primary.name()
                    ));
                }
                self.fallback.chat(req)
            }
        }
    }
    fn take_notices(&self) -> Vec<String> {
        let mut own = self.notices.lock().map(|mut n| std::mem::take(&mut *n)).unwrap_or_default();
        own.extend(self.primary.take_notices());
        own
    }
}

/// Build the brain described by `settings` (API keys fall back to `env`).
pub fn build_brain(
    settings: &KantokuSettings,
    env: &dyn Fn(&str) -> Option<String>,
) -> BrainResult<Arc<dyn OverseerBrain>> {
    build_brain_with_logger(settings, env, RuntimeLogger::disabled())
}

/// [`build_brain`] whose transports report launches, heartbeats, stderr and
/// exits to `logger` (the app's behind-the-scenes runtime log).
pub fn build_brain_with_logger(
    settings: &KantokuSettings,
    env: &dyn Fn(&str) -> Option<String>,
    logger: RuntimeLogger,
) -> BrainResult<Arc<dyn OverseerBrain>> {
    let b = &settings.brain;
    let primary: Arc<dyn OverseerBrain> = match b.provider {
        ProviderKind::Deterministic => return Ok(Arc::new(DeterministicBrain::new())),
        ProviderKind::Cli => Arc::new(CliOverseerBrain::new(
            CliCompleter::from_settings(b).with_logger(logger.clone()),
        )),
        ProviderKind::AnthropicApi => {
            let key = resolve_api_key(&b.anthropic_api_key, ANTHROPIC_KEY_ENV, env).ok_or_else(|| {
                BrainError::NotConfigured(format!("Anthropic API キーが未設定です（設定画面または {ANTHROPIC_KEY_ENV}）"))
            });
            match key {
                Ok(key) => Arc::new(ApiOverseerBrain::new(ApiCompleter::anthropic(b, key).with_logger(logger.clone()))),
                Err(e) if b.fallback_to_deterministic => return Ok(Arc::new(NoticeBrain::new(e.to_string()))),
                Err(e) => return Err(e),
            }
        }
        ProviderKind::OpenaiApi => {
            let key = resolve_api_key(&b.openai_api_key, OPENAI_KEY_ENV, env).ok_or_else(|| {
                BrainError::NotConfigured(format!("OpenAI API キーが未設定です（設定画面または {OPENAI_KEY_ENV}）"))
            });
            match key {
                Ok(key) => Arc::new(ApiOverseerBrain::new(ApiCompleter::openai(b, key).with_logger(logger.clone()))),
                Err(e) if b.fallback_to_deterministic => return Ok(Arc::new(NoticeBrain::new(e.to_string()))),
                Err(e) => return Err(e),
            }
        }
    };
    Ok(if b.fallback_to_deterministic {
        Arc::new(FallbackBrain::new(primary).with_logger(logger))
    } else {
        primary
    })
}

/// Deterministic brain that reports, once per call, why it is being used.
struct NoticeBrain {
    inner: DeterministicBrain,
    reason: String,
}

impl NoticeBrain {
    fn new(reason: String) -> Self {
        Self {
            inner: DeterministicBrain::new(),
            reason,
        }
    }
}

impl OverseerBrain for NoticeBrain {
    fn name(&self) -> String {
        "deterministic(unconfigured)".into()
    }
    fn plan(&self, req: &PlanRequest) -> BrainResult<PlanDraft> {
        self.inner.plan(req)
    }
    fn review_and_decide_next(&self, req: &ReviewRequest) -> BrainResult<ReviewDecision> {
        self.inner.review_and_decide_next(req)
    }
    fn answer_cross_project_qa(&self, req: &QaRequest) -> BrainResult<QaDraft> {
        self.inner.answer_cross_project_qa(req)
    }
    fn compose_final_report(&self, req: &ReportRequest) -> BrainResult<ReportDraft> {
        self.inner.compose_final_report(req)
    }
    fn chat(&self, req: &ChatRequest) -> BrainResult<String> {
        self.inner.chat(req)
    }
    fn take_notices(&self) -> Vec<String> {
        vec![format!("{}。オフラインの決定論的ロジックで応答しています。", self.reason)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::KantokuSettings;

    struct Failing;
    impl OverseerBrain for Failing {
        fn name(&self) -> String {
            "failing".into()
        }
        fn plan(&self, _: &PlanRequest) -> BrainResult<PlanDraft> {
            Err(BrainError::Transport("down".into()))
        }
        fn review_and_decide_next(&self, _: &ReviewRequest) -> BrainResult<ReviewDecision> {
            Err(BrainError::Transport("down".into()))
        }
        fn answer_cross_project_qa(&self, _: &QaRequest) -> BrainResult<QaDraft> {
            Err(BrainError::Transport("down".into()))
        }
        fn compose_final_report(&self, _: &ReportRequest) -> BrainResult<ReportDraft> {
            Err(BrainError::Transport("down".into()))
        }
        fn chat(&self, _: &ChatRequest) -> BrainResult<String> {
            Err(BrainError::Transport("down".into()))
        }
    }

    #[test]
    fn fallback_brain_uses_deterministic_and_reports_notice() {
        let b = FallbackBrain::new(Arc::new(Failing));
        let plan = b
            .plan(&PlanRequest {
                project_name: "p".into(),
                project_root: None,
                request: "TODO 管理 CLI が欲しい".into(),
                conversation: vec![],
                memories: vec![],
                daihon: None,
                existing_capabilities: vec![],
                parallel_parts_mode: false,
            })
            .unwrap();
        assert!(!plan.steps.is_empty());
        let notices = b.take_notices();
        assert_eq!(notices.len(), 1);
        assert!(notices[0].contains("failing"));
        assert!(b.take_notices().is_empty());
    }

    #[test]
    fn fallback_brain_writes_a_warning_to_the_runtime_log() {
        use crate::runtime_log::{LogLevel, RuntimeLogBuffer};
        let buffer = Arc::new(RuntimeLogBuffer::default());
        let b = FallbackBrain::new(Arc::new(Failing)).with_logger(RuntimeLogger::new(buffer.clone()));
        let _ = b.chat(&ChatRequest {
            project_name: "p".into(),
            project_root: None,
            message: "hi".into(),
            conversation: vec![],
            memories: vec![],
            daihon: None,
            active_plan: None,
            active_agents: vec![],
        });
        let l = buffer.list();
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].level, LogLevel::Warn);
        assert!(l[0].message.contains("failingの応答に失敗"));
    }

    #[test]
    fn build_brain_respects_provider_and_keys() {
        let mut s = KantokuSettings::default();
        let no_env = |_: &str| None;
        assert!(build_brain(&s, &no_env).unwrap().name().starts_with("cli:claude"));
        s.brain.provider = ProviderKind::AnthropicApi;
        // No key: falls back with a notice instead of failing.
        let b = build_brain(&s, &no_env).unwrap();
        assert!(b.take_notices()[0].contains("ANTHROPIC_API_KEY"));
        s.brain.fallback_to_deterministic = false;
        assert!(build_brain(&s, &no_env).is_err());
        let env = |k: &str| (k == ANTHROPIC_KEY_ENV).then(|| "sk-x".to_string());
        assert_eq!(build_brain(&s, &env).unwrap().name(), "anthropic_api");
        s.brain.provider = ProviderKind::OpenaiApi;
        s.brain.openai_api_key = Some("sk-o".into());
        assert_eq!(build_brain(&s, &no_env).unwrap().name(), "openai_api");
        s.brain.provider = ProviderKind::Deterministic;
        assert_eq!(build_brain(&s, &no_env).unwrap().name(), "deterministic");
    }
}

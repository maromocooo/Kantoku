//! HTTP transport: Anthropic Messages API or OpenAI Chat Completions (ureq).

use std::time::Duration;

use serde_json::{json, Value};

use super::llm_brain::{LlmBrain, TextCompleter};
use super::{BrainError, BrainResult};
use crate::runtime_log::{secs, LogLevel, RuntimeLogger};
use crate::settings::BrainSettings;

pub type ApiOverseerBrain = LlmBrain<ApiCompleter>;

pub const ANTHROPIC_VERSION: &str = "2026-10-21";
/// Server-side refusal fallback (routes declined requests to a fallback model).
pub const ANTHROPIC_FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiFlavor {
    Anthropic,
    OpenAi,
}

#[derive(Debug, Clone)]
pub struct ApiCompleter {
    pub flavor: ApiFlavor,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub effort: String,
    pub max_tokens: u32,
    pub timeout: Duration,
    pub logger: RuntimeLogger,
    pub heartbeat: Duration,
}

impl ApiCompleter {
    pub fn anthropic(b: &BrainSettings, api_key: String) -> Self {
        Self {
            flavor: ApiFlavor::Anthropic,
            base_url: b.anthropic_base_url.trim_end_matches('/').to_string(),
            api_key,
            model: b.anthropic_model.clone(),
            effort: b.api_effort.clone(),
            max_tokens: 16_000,
            timeout: Duration::from_secs(b.api_timeout_secs.max(1)),
            logger: RuntimeLogger::disabled(),
            heartbeat: super::cli::CLI_HEARTBEAT,
        }
    }

    pub fn openai(b: &BrainSettings, api_key: String) -> Self {
        Self {
            flavor: ApiFlavor::OpenAi,
            base_url: b.openai_base_url.trim_end_matches('/').to_string(),
            api_key,
            model: b.openai_model.clone(),
            effort: b.api_effort.clone(),
            max_tokens: 16_000,
            timeout: Duration::from_secs(b.api_timeout_secs.max(1)),
            logger: RuntimeLogger::disabled(),
            heartbeat: super::cli::CLI_HEARTBEAT,
        }
    }

    pub fn with_logger(mut self, logger: RuntimeLogger) -> Self {
        self.logger = logger;
        self
    }

    fn supports_server_fallback(&self) -> bool {
        ["claude-opus-5", "claude-fable-5", "claude-sonnet-5-5"]
            .iter()
            .any(|p| self.model.starts_with(p))
    }

    /// Request URL, headers and JSON body (exposed for tests).
    pub fn request(&self, system: &str, user: &str) -> (String, Vec<(String, String)>, Value) {
        let extracted = crate::attachments::extract_existing_attachments(user);
        let mut user_text = user.to_string();
        let mut images: Vec<(String, String)> = Vec::new();
        for att in &extracted {
            if att.is_image {
                if let Some(pair) = crate::attachments::read_image_base64(&att.path, &att.mime_type) {
                    images.push(pair);
                }
            } else if let Some(excerpt) = crate::attachments::read_text_excerpt(&att.path, &att.mime_type) {
                user_text.push_str(&format!("\n\n### 添付ファイル内容: {}\n```\n{}\n```", att.name, excerpt));
            }
        }
        match self.flavor {
            ApiFlavor::Anthropic => {
                let mut headers = vec![
                    ("x-api-key".to_string(), self.api_key.clone()),
                    ("anthropic-version".to_string(), ANTHROPIC_VERSION.to_string()),
                    ("content-type".to_string(), "application/json".to_string()),
                ];
                let user_content = if images.is_empty() {
                    json!(user_text)
                } else {
                    let mut blocks: Vec<Value> = images
                        .iter()
                        .map(|(mime, data)| {
                            json!({
                                "type": "image",
                                "source": {
                                    "type": "base64",
                                    "media_type": mime,
                                    "data": data,
                                }
                            })
                        })
                        .collect();
                    blocks.push(json!({ "type": "text", "text": user_text }));
                    Value::Array(blocks)
                };
                let mut body = json!({
                    "model": self.model,
                    "max_tokens": self.max_tokens,
                    "system": system,
                    "messages": [{"role": "user", "content": user_content}],
                    "thinking": {"type": "adaptive"},
                });
                if !self.effort.trim().is_empty() {
                    body["output_config"] = json!({"effort": self.effort});
                }
                if self.supports_server_fallback() {
                    headers.push(("anthropic-beta".to_string(), ANTHROPIC_FALLBACK_BETA.to_string()));
                    body["fallbacks"] = json!("default");
                }
                (format!("{}/v1/messages", self.base_url), headers, body)
            }
            ApiFlavor::OpenAi => {
                let headers = vec![
                    ("authorization".to_string(), format!("Bearer {}", self.api_key)),
                    ("content-type".to_string(), "application/json".to_string()),
                ];
                let user_content = if images.is_empty() {
                    json!(user_text)
                } else {
                    let mut blocks = vec![json!({ "type": "text", "text": user_text })];
                    for (mime, data) in &images {
                        blocks.push(json!({
                            "type": "image_url",
                            "image_url": { "url": format!("data:{mime};base64,{data}") }
                        }));
                    }
                    Value::Array(blocks)
                };
                let mut body = json!({
                    "model": self.model,
                    "messages": [
                        {"role": "system", "content": system},
                        {"role": "user", "content": user_content}
                    ],
                });
                if !self.effort.trim().is_empty() && (self.model.starts_with("gpt-5") || self.model.starts_with('o')) {
                    body["reasoning_effort"] = json!(self.effort);
                }
                (format!("{}/v1/chat/completions", self.base_url), headers, body)
            }
        }
    }

    /// Extract the text from a provider response.
    pub fn parse_response(&self, v: &Value) -> BrainResult<String> {
        match self.flavor {
            ApiFlavor::Anthropic => {
                if v["stop_reason"] == "refusal" {
                    return Err(BrainError::BadResponse(format!(
                        "request declined (refusal): {}",
                        v["stop_details"]
                    )));
                }
                let text: String = v["content"]
                    .as_array()
                    .map(|blocks| {
                        blocks
                            .iter()
                            .filter(|b| b["type"] == "text")
                            .filter_map(|b| b["text"].as_str())
                            .collect::<Vec<_>>()
                            .join("")
                    })
                    .unwrap_or_default();
                if text.trim().is_empty() {
                    return Err(BrainError::BadResponse(format!("no text content: {v}")));
                }
                Ok(text)
            }
            ApiFlavor::OpenAi => v["choices"][0]["message"]["content"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string)
                .ok_or_else(|| BrainError::BadResponse(format!("no message content: {v}"))),
        }
    }
}

impl TextCompleter for ApiCompleter {
    fn label(&self) -> String {
        match self.flavor {
            ApiFlavor::Anthropic => "anthropic_api".into(),
            ApiFlavor::OpenAi => "openai_api".into(),
        }
    }

    fn complete(&self, system: &str, user: &str) -> BrainResult<String> {
        let source = format!("overseer/{}", self.label());
        let log = &self.logger;
        let (url, headers, body) = self.request(system, user);
        log.info(
            &source,
            format!(
                "API 呼び出し: POST {url}（モデル: {} / タイムアウト: {}s）",
                self.model,
                self.timeout.as_secs()
            ),
        );
        let started = std::time::Instant::now();
        let timeout = self.timeout;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(send_request(&url, &headers, body, timeout));
        });
        let result = loop {
            match rx.recv_timeout(self.heartbeat.max(Duration::from_millis(10))) {
                Ok(r) => break r,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    let elapsed = started.elapsed();
                    log.log(
                        LogLevel::Info,
                        &source,
                        format!("API 応答待ち… ({}s 経過)", elapsed.as_secs()),
                        Some(elapsed),
                    );
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    break Err(BrainError::Transport("request thread ended unexpectedly".into()))
                }
            }
        };
        let took = started.elapsed();
        let text = result.and_then(|v| self.parse_response(&v));
        match &text {
            Ok(t) => log.log(
                LogLevel::Info,
                &source,
                format!("API 完了（{}・出力 {} 文字）", secs(took), t.chars().count()),
                Some(took),
            ),
            Err(e) => log.log(LogLevel::Error, &source, format!("API エラー（{}）: {e}", secs(took)), Some(took)),
        };
        text
    }
}

fn send_request(url: &str, headers: &[(String, String)], body: Value, timeout: Duration) -> BrainResult<Value> {
    let agent = ureq::AgentBuilder::new().timeout(timeout).build();
    let mut req = agent.post(url);
    for (k, v) in headers {
        req = req.set(k, v);
    }
    let resp = match req.send_json(body) {
        Ok(r) => r,
        Err(ureq::Error::Status(code, r)) => {
            let detail = r.into_string().unwrap_or_default();
            return Err(BrainError::Transport(format!(
                "HTTP {code}: {}",
                detail.chars().take(500).collect::<String>()
            )));
        }
        Err(e) => return Err(BrainError::Transport(e.to_string())),
    };
    resp.into_json()
        .map_err(|e| BrainError::BadResponse(format!("invalid JSON body: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anthropic_request_shape() {
        let c = ApiCompleter::anthropic(&BrainSettings::default(), "sk".into());
        let (url, headers, body) = c.request("sys", "hi");
        assert_eq!(url, "https://api.anthropic.com/v1/messages");
        assert!(headers.contains(&("anthropic-version".into(), ANTHROPIC_VERSION.into())));
        assert!(headers.contains(&("x-api-key".into(), "sk".into())));
        assert_eq!(body["model"], "claude-opus-5-5");
        assert_eq!(body["output_config"]["effort"], "high");
        assert_eq!(body["thinking"]["type"], "adaptive");
        assert_eq!(body["fallbacks"], "default");
        assert_eq!(body["messages"][0]["content"], "hi");
    }

    #[test]
    fn parses_text_blocks_and_refusal() {
        let c = ApiCompleter::anthropic(&BrainSettings::default(), "sk".into());
        let ok = json!({"stop_reason": "end_turn", "content": [
            {"type": "thinking", "thinking": ""}, {"type": "text", "text": "a"}, {"type": "text", "text": "b"}]});
        assert_eq!(c.parse_response(&ok).unwrap(), "ab");
        let refused = json!({"stop_reason": "refusal", "content": [], "stop_details": {"category": "cyber"}});
        assert!(c.parse_response(&refused).is_err());
        let o = ApiCompleter::openai(&BrainSettings::default(), "sk".into());
        assert_eq!(
            o.parse_response(&json!({"choices": [{"message": {"content": "x"}}]})).unwrap(),
            "x"
        );
        let (url, headers, body) = o.request("s", "u");
        assert!(url.ends_with("/v1/chat/completions"));
        assert!(headers.contains(&("authorization".into(), "Bearer sk".into())));
        assert_eq!(body["messages"][0]["role"], "system");
    }

    #[test]
    fn unreachable_api_logs_start_and_error() {
        use crate::runtime_log::RuntimeLogBuffer;
        use std::sync::Arc;
        let buffer = Arc::new(RuntimeLogBuffer::default());
        let b = BrainSettings {
            anthropic_base_url: "http://127.0.0.1:9".into(),
            api_timeout_secs: 2,
            ..Default::default()
        };
        let c = ApiCompleter::anthropic(&b, "sk".into()).with_logger(RuntimeLogger::new(buffer.clone()));
        assert!(c.complete("s", "u").is_err());
        let l = buffer.list();
        assert!(l[0].message.starts_with("API 呼び出し: POST http://127.0.0.1:9/v1/messages"));
        assert_eq!(l.last().unwrap().level, LogLevel::Error);
        assert!(l.last().unwrap().message.starts_with("API エラー"));
    }

    #[test]
    fn multimodal_request_embeds_image_blocks_and_text_excerpts() {
        let dir = tempfile::tempdir().unwrap();
        let png: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        let img = crate::attachments::save_attachment_bytes(dir.path(), "p1", "ui.png", Some("image/png"), png).unwrap();
        let log = crate::attachments::save_attachment_bytes(
            dir.path(),
            "p1",
            "err.log",
            Some("text/plain"),
            b"ERROR: keyboard event dropped\n",
        )
        .unwrap();
        let user = crate::attachments::append_attachments_to_message("確認して", &[img, log]);

        let anthropic = ApiCompleter::anthropic(&BrainSettings::default(), "sk".into());
        let (_, _, abody) = anthropic.request("sys", &user);
        let ablocks = abody["messages"][0]["content"].as_array().unwrap();
        assert_eq!(ablocks[0]["type"], "image");
        assert_eq!(ablocks[0]["source"]["media_type"], "image/png");
        assert!(ablocks[1]["text"].as_str().unwrap().contains("ERROR: keyboard event dropped"));

        let openai = ApiCompleter::openai(&BrainSettings::default(), "sk".into());
        let (_, _, obody) = openai.request("sys", &user);
        let oblocks = obody["messages"][1]["content"].as_array().unwrap();
        assert_eq!(oblocks[0]["type"], "text");
        assert!(oblocks[0]["text"].as_str().unwrap().contains("ERROR: keyboard event dropped"));
        assert_eq!(oblocks[1]["type"], "image_url");
        assert!(oblocks[1]["image_url"]["url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,"));
    }
}

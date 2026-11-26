//! HTTP transport: Anthropic Messages API or OpenAI Chat Completions (ureq).

use std::time::Duration;

use serde_json::{json, Value};

use super::llm_brain::{LlmBrain, TextCompleter};
use super::{BrainError, BrainResult};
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
        }
    }

    fn supports_server_fallback(&self) -> bool {
        ["claude-opus-5", "claude-fable-5", "claude-sonnet-5-5"]
            .iter()
            .any(|p| self.model.starts_with(p))
    }

    /// Request URL, headers and JSON body (exposed for tests).
    pub fn request(&self, system: &str, user: &str) -> (String, Vec<(String, String)>, Value) {
        match self.flavor {
            ApiFlavor::Anthropic => {
                let mut headers = vec![
                    ("x-api-key".to_string(), self.api_key.clone()),
                    ("anthropic-version".to_string(), ANTHROPIC_VERSION.to_string()),
                    ("content-type".to_string(), "application/json".to_string()),
                ];
                let mut body = json!({
                    "model": self.model,
                    "max_tokens": self.max_tokens,
                    "system": system,
                    "messages": [{"role": "user", "content": user}],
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
                let mut body = json!({
                    "model": self.model,
                    "messages": [
                        {"role": "system", "content": system},
                        {"role": "user", "content": user}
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
        let (url, headers, body) = self.request(system, user);
        let agent = ureq::AgentBuilder::new().timeout(self.timeout).build();
        let mut req = agent.post(&url);
        for (k, v) in &headers {
            req = req.set(k, v);
        }
        let resp = match req.send_json(body) {
            Ok(r) => r,
            Err(ureq::Error::Status(code, r)) => {
                let detail = r.into_string().unwrap_or_default();
                return Err(BrainError::Transport(format!("HTTP {code}: {}", detail.chars().take(500).collect::<String>())));
            }
            Err(e) => return Err(BrainError::Transport(e.to_string())),
        };
        let v: Value = resp
            .into_json()
            .map_err(|e| BrainError::BadResponse(format!("invalid JSON body: {e}")))?;
        self.parse_response(&v)
    }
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
}

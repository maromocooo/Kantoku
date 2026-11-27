//! Two-way smartphone notifications via `ntfy` (compatible with Daihon's
//! `DAIHON_NTFY_TOPIC` and `https://ntfy.sh` or self-hosted `ntfy` servers).
//!
//! * Outbound messages use ntfy's JSON publish endpoint (`POST <base_url>`),
//!   which handles full UTF-8 Japanese titles, body text, `kantoku-out` echo
//!   tags, and interactive HTTP Action Buttons (`actions`).
//! * Inbound replies poll `GET <base_url>/<reply_topic>/json?poll=1&since=<ts>`
//!   over standard outbound HTTPS (no public server or port forwarding needed)
//!   and skip any message tagged `kantoku-out` or `daihon` so single-topic
//!   mobile setups work cleanly without echo loops.

use std::collections::HashSet;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::settings::{system_env, NotifySettings};

pub const OUTBOUND_TAG: &str = "kantoku-out";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NtfyAction {
    pub label: String,
    pub url: String,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NtfyMessage {
    pub id: String,
    pub time: i64,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub tags: Vec<String>,
}

/// Parsed user reply received from `ntfy` (either from a quick-tap action
/// button or free-form text typed inside the `ntfy` app).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NtfyReplyCommand {
    /// Answer a specific pending question with recommended choices.
    QuestionRecommended { question_id: Option<String> },
    /// Skip a pending pre-plan clarification and generate a plan right away.
    QuestionSkip { question_id: Option<String> },
    /// Answer a specific (or latest open) pending question with text / option numbers.
    QuestionAnswer { question_id: Option<String>, answer: String },
    /// Approve a part waiting in `review_pending`.
    PartApprove { plan_prefix: Option<String>, part_key: Option<String> },
    /// Request revisions on a `review_pending` / `failed` part.
    PartRevise { plan_prefix: String, part_key: String, feedback: String },
}

#[derive(Debug, Clone)]
pub struct NtfyClient {
    pub base_url: String,
    pub topic: String,
    pub reply_topic: String,
    pub token: Option<String>,
    timeout: Duration,
}

impl NtfyClient {
    pub fn from_settings(settings: &NotifySettings) -> Option<Self> {
        Self::from_settings_with_env(settings, &system_env)
    }

    pub fn from_settings_with_env(
        settings: &NotifySettings,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> Option<Self> {
        if !settings.enabled {
            return None;
        }
        Self::configured_with_env(settings, env)
    }

    /// Build a client even when `enabled == false` (used by the Settings "テスト通知" button).
    pub fn configured_with_env(
        settings: &NotifySettings,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> Option<Self> {
        let topic = settings.resolve_topic(env)?;
        let reply_topic = settings.resolve_reply_topic(env).unwrap_or_else(|| topic.clone());
        let base_url = settings.ntfy_url.trim().trim_end_matches('/').to_string();
        if base_url.is_empty() {
            return None;
        }
        Some(Self {
            base_url,
            topic,
            reply_topic,
            token: settings.resolve_token(env),
            timeout: Duration::from_secs(12),
        })
    }

    pub fn reply_endpoint_url(&self) -> String {
        format!("{}/{}", self.base_url, self.reply_topic)
    }

    fn agent(&self) -> ureq::Agent {
        ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(5))
            .timeout_read(self.timeout)
            .timeout_write(self.timeout)
            .build()
    }

    /// Publish one push notification via ntfy's JSON publish endpoint (full UTF-8).
    pub fn send(
        &self,
        title: &str,
        message: &str,
        extra_tags: &[&str],
        actions: &[NtfyAction],
    ) -> Result<(), String> {
        let mut tags: Vec<String> = vec![OUTBOUND_TAG.into()];
        for t in extra_tags {
            if !tags.iter().any(|x| x == t) {
                tags.push((*t).to_string());
            }
        }
        let action_json: Vec<serde_json::Value> = actions
            .iter()
            .take(3) // ntfy supports up to 3 interactive action buttons per notification
            .map(|a| {
                let mut obj = json!({
                    "action": "http",
                    "label": clip_chars(&a.label, 32),
                    "url": a.url,
                    "method": "POST",
                    "body": a.body,
                    "clear": true,
                });
                if let Some(tok) = &self.token {
                    obj["headers"] = json!({"Authorization": format!("Bearer {tok}")});
                }
                obj
            })
            .collect();

        let mut payload = json!({
            "topic": self.topic,
            "title": clip_chars(title, 120),
            "message": clip_chars(message, 3200),
            "tags": tags,
        });
        if !action_json.is_empty() {
            payload["actions"] = serde_json::Value::Array(action_json);
        }

        let mut req = self
            .agent()
            .post(&format!("{}/", self.base_url))
            .set("Content-Type", "application/json");
        if let Some(tok) = &self.token {
            req = req.set("Authorization", &format!("Bearer {tok}"));
        }
        req.send_json(payload)
            .map_err(|e| format!("ntfy 通知の送信に失敗しました ({}): {e}", self.base_url))?;
        Ok(())
    }

    /// Send a test notification from the Settings view.
    pub fn send_test(&self) -> Result<String, String> {
        let same = self.topic == self.reply_topic;
        let body = if same {
            format!(
                "Kantoku からのテスト通知です。\nこのトピック（{}）に返信すると、質問への回答やパーツ承認もスマホから行えます。",
                self.topic
            )
        } else {
            format!(
                "Kantoku からのテスト通知です。\n送信トピック: {} / 返信トピック: {}",
                self.topic, self.reply_topic
            )
        };
        self.send("[Kantoku] テスト通知", &body, &["white_check_mark"], &[])?;
        Ok(format!(
            "テスト通知を送信しました（{}/{}）",
            self.base_url, self.topic
        ))
    }

    /// Poll new human reply messages published to `reply_topic` since `since_unix`
    /// (seconds since epoch), skipping Kantoku's own `kantoku-out` and `daihon` tags.
    pub fn poll_replies(
        &self,
        since_unix: i64,
        seen_ids: &mut HashSet<String>,
    ) -> Result<Vec<NtfyMessage>, String> {
        let url = format!(
            "{}/{}/json?poll=1&since={}",
            self.base_url,
            self.reply_topic,
            since_unix.max(0)
        );
        let mut req = self.agent().get(&url);
        if let Some(tok) = &self.token {
            req = req.set("Authorization", &format!("Bearer {tok}"));
        }
        let resp = req
            .call()
            .map_err(|e| format!("ntfy 返信の取得に失敗しました: {e}"))?;
        let text = resp
            .into_string()
            .map_err(|e| format!("ntfy 応答の読み取りに失敗しました: {e}"))?;

        let mut replies = Vec::new();
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) else {
                continue;
            };
            if v.get("event").and_then(|e| e.as_str()) != Some("message") {
                continue;
            }
            let Ok(msg) = serde_json::from_value::<NtfyMessage>(v) else {
                continue;
            };
            if msg.id.is_empty() || !seen_ids.insert(msg.id.clone()) {
                continue;
            }
            if msg
                .tags
                .iter()
                .any(|t| t == OUTBOUND_TAG || t.eq_ignore_ascii_case("daihon"))
            {
                continue;
            }
            if msg.message.trim().is_empty() {
                continue;
            }
            replies.push(msg);
        }
        Ok(replies)
    }
}

/// Interpret an inbound `ntfy` message (from an interactive button or typed text).
pub fn parse_ntfy_reply(raw: &str) -> Option<NtfyReplyCommand> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    // 1. Structured action button payloads
    if let Some(rest) = trimmed.strip_prefix("KANTOKU_REPLY ") {
        let mut parts = rest.trim().splitn(2, char::is_whitespace);
        let qid = parts.next().map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string);
        let payload = parts.next().map(str::trim).unwrap_or("");
        return match payload.to_ascii_lowercase().as_str() {
            "recommended" | "rec" => Some(NtfyReplyCommand::QuestionRecommended { question_id: qid }),
            "skip" | "omit" => Some(NtfyReplyCommand::QuestionSkip { question_id: qid }),
            "" => None,
            _ => Some(NtfyReplyCommand::QuestionAnswer {
                question_id: qid,
                answer: payload.to_string(),
            }),
        };
    }

    if let Some(rest) = trimmed.strip_prefix("KANTOKU_PART_OK ") {
        let mut parts = rest.trim().splitn(2, char::is_whitespace);
        let plan_prefix = parts.next().map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string);
        let part_key = parts.next().map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string);
        return Some(NtfyReplyCommand::PartApprove { plan_prefix, part_key });
    }

    if let Some(rest) = trimmed.strip_prefix("KANTOKU_PART_FIX ") {
        let mut parts = rest.trim().splitn(3, char::is_whitespace);
        let plan_prefix = parts.next().map(str::trim).unwrap_or("").to_string();
        let part_key = parts.next().map(str::trim).unwrap_or("").to_string();
        let feedback = parts.next().map(str::trim).unwrap_or("").to_string();
        if !plan_prefix.is_empty() && !part_key.is_empty() && !feedback.is_empty() {
            return Some(NtfyReplyCommand::PartRevise {
                plan_prefix,
                part_key,
                feedback,
            });
        }
    }

    // 2. Natural human phone replies
    let lower = trimmed.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "おすすめ" | "おすすめで" | "おすすめで進めて" | "recommended" | "rec"
    ) {
        return Some(NtfyReplyCommand::QuestionRecommended { question_id: None });
    }
    if matches!(
        lower.as_str(),
        "スキップ" | "お任せ" | "おまかせ" | "skip" | "質問スキップ"
    ) {
        return Some(NtfyReplyCommand::QuestionSkip { question_id: None });
    }
    if matches!(lower.as_str(), "ok" | "okay" | "承認" | "lgtm" | "統合ok" | "パーツok") {
        return Some(NtfyReplyCommand::PartApprove {
            plan_prefix: None,
            part_key: None,
        });
    }

    Some(NtfyReplyCommand::QuestionAnswer {
        question_id: None,
        answer: trimmed.to_string(),
    })
}

fn clip_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let head: String = s.chars().take(max.saturating_sub(1)).collect();
    format!("{head}…")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;

    fn serve_ntfy(responses: Vec<(String, String)>) -> (String, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for (content_type, body) in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut head = String::new();
                let mut content_length = 0usize;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        content_length = v.trim().parse().unwrap_or(0);
                    }
                    head.push_str(&line);
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                }
                let mut buf = vec![0u8; content_length];
                if content_length > 0 {
                    let _ = reader.read_exact(&mut buf);
                }
                let _ = tx.send(format!("{head}{}", String::from_utf8_lossy(&buf)));
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        (addr, rx)
    }

    #[test]
    fn send_json_and_poll_replies_filter_out_own_messages() {
        let ndjson = concat!(
            "{\"id\":\"m1\",\"time\":1700000010,\"event\":\"message\",\"topic\":\"k-demo\",\"message\":\"自分の質問\",\"tags\":[\"kantoku-out\",\"question\"]}\n",
            "{\"id\":\"m2\",\"time\":1700000011,\"event\":\"message\",\"topic\":\"k-demo\",\"message\":\"Daihon通知\",\"tags\":[\"daihon\"]}\n",
            "{\"id\":\"m3\",\"time\":1700000012,\"event\":\"message\",\"topic\":\"k-demo\",\"message\":\"KANTOKU_REPLY q-1 1\",\"tags\":[]}\n"
        );
        let (base_url, rx) = serve_ntfy(vec![
            ("application/json".into(), r#"{"id":"sent1"}"#.into()),
            ("application/x-ndjson".into(), ndjson.into()),
        ]);
        let settings = NotifySettings {
            enabled: true,
            ntfy_url: base_url.clone(),
            topic: Some("k-demo".into()),
            reply_topic: None,
            token: Some("tk_secret".into()),
            ..Default::default()
        };
        let client = NtfyClient::from_settings_with_env(&settings, &|_| None).unwrap();
        client
            .send(
                "[Kantoku] 確認したいことがあります",
                "Q1: 対象 OS は？",
                &["question"],
                &[NtfyAction {
                    label: "1: macOS のみ".into(),
                    url: client.reply_endpoint_url(),
                    body: "KANTOKU_REPLY q-1 1".into(),
                }],
            )
            .unwrap();

        let post_raw = rx.recv().unwrap();
        assert!(post_raw.starts_with("POST / HTTP/1.1"), "{post_raw}");
        assert!(post_raw.to_ascii_lowercase().contains("authorization: bearer tk_secret"));
        let post_body: serde_json::Value =
            serde_json::from_str(post_raw.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!(post_body["topic"], "k-demo");
        assert_eq!(post_body["title"], "[Kantoku] 確認したいことがあります");
        assert!(post_body["tags"].as_array().unwrap().contains(&json!(OUTBOUND_TAG)));
        assert_eq!(post_body["actions"][0]["body"], "KANTOKU_REPLY q-1 1");

        let mut seen = HashSet::new();
        let replies = client.poll_replies(1700000000, &mut seen).unwrap();
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0].id, "m3");
        assert_eq!(
            parse_ntfy_reply(&replies[0].message),
            Some(NtfyReplyCommand::QuestionAnswer {
                question_id: Some("q-1".into()),
                answer: "1".into(),
            })
        );
    }

    #[test]
    fn parses_structured_and_natural_replies() {
        assert_eq!(
            parse_ntfy_reply("KANTOKU_REPLY q-abc recommended"),
            Some(NtfyReplyCommand::QuestionRecommended {
                question_id: Some("q-abc".into())
            })
        );
        assert_eq!(
            parse_ntfy_reply("おすすめで進めて"),
            Some(NtfyReplyCommand::QuestionRecommended { question_id: None })
        );
        assert_eq!(
            parse_ntfy_reply("お任せ"),
            Some(NtfyReplyCommand::QuestionSkip { question_id: None })
        );
        assert_eq!(
            parse_ntfy_reply("KANTOKU_PART_OK p1234567 core-impl"),
            Some(NtfyReplyCommand::PartApprove {
                plan_prefix: Some("p1234567".into()),
                part_key: Some("core-impl".into()),
            })
        );
        assert_eq!(
            parse_ntfy_reply("OK"),
            Some(NtfyReplyCommand::PartApprove {
                plan_prefix: None,
                part_key: None,
            })
        );
        assert_eq!(
            parse_ntfy_reply("macOS のみで CLI 優先にして"),
            Some(NtfyReplyCommand::QuestionAnswer {
                question_id: None,
                answer: "macOS のみで CLI 優先にして".into(),
            })
        );
    }
}

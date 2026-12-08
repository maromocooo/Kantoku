//! Live NDJSON stream parser for `claude --output-format stream-json`,
//! `agy --output-format stream-json`, and `codex exec --json`, with lossless
//! plain-text fallback for custom CLIs and test mocks.
//!
//! Converts raw CLI stdout lines into:
//! - [`StreamEvent::LogLine`]: concise, human-readable raw activity lines
//!   (tool invocations, file reads, shell commands, thinking snippets, plain
//!   stdout) streamed directly to the Runtime Log Drawer.
//! - [`StreamEvent::TextDelta`]: incremental assistant text chunks streamed
//!   directly to the chat UI bubble as the overseer writes its reply.
//! - Final extracted response text via [`CliStreamParser::finalize`].

use serde_json::Value;

use crate::settings::CliKind;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEvent {
    /// Human-readable live activity line for the Runtime Log.
    LogLine(String),
    /// Incremental assistant reply text chunk for live chat streaming.
    TextDelta(String),
}

pub struct CliStreamParser {
    kind: CliKind,
    seen_json: bool,
    accumulated_text: String,
    final_result: Option<String>,
    thinking_buf: String,
    plain_text_lines: Vec<String>,
    /// Tracks whether Claude already emitted `text_delta` chunks in the current turn
    /// so the subsequent full `assistant` message block isn't duplicated.
    claude_saw_text_delta: bool,
    /// Tracks the latest `codex` agent_message text so multiple messages combine cleanly.
    codex_messages: Vec<String>,
    /// CLI がエラーとして出した文（Claude Code の `is_error` の `result`、Codex の `error`・`turn.failed`）。
    /// 返事の文（[`Self::finalize`]）とは別に、出た順に持つ。
    error_lines: Vec<String>,
}

impl CliStreamParser {
    pub fn new(kind: CliKind) -> Self {
        Self {
            kind,
            seen_json: false,
            accumulated_text: String::new(),
            final_result: None,
            thinking_buf: String::new(),
            plain_text_lines: Vec::new(),
            claude_saw_text_delta: false,
            codex_messages: Vec::new(),
            error_lines: Vec::new(),
        }
    }

    /// CLI がエラーとして出した文（1 行に 1 つ。無ければ空の文字列）。
    /// Claude Code と Codex のときだけ集める（ほかの CLI では空）。
    pub fn error_text(&self) -> String {
        self.error_lines.join("\n")
    }

    fn push_error(&mut self, text: &str) {
        let t = text.trim();
        if t.is_empty() || self.error_lines.last().is_some_and(|l| l == t) {
            return;
        }
        self.error_lines.push(t.to_string());
    }

    /// Feed one line from stdout (without trailing newline) and return any live
    /// events to surface immediately.
    pub fn feed_line(&mut self, line: &str) -> Vec<StreamEvent> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        if !trimmed.starts_with('{') || self.kind == CliKind::Custom {
            self.plain_text_lines.push(line.to_string());
            let mut out = vec![StreamEvent::LogLine(format!("stdout: {}", clip_one_line(trimmed, 180)))];
            if !self.seen_json {
                // Plain-text CLI (or test mock): stream line as text too.
                let chunk = if self.accumulated_text.is_empty() {
                    line.to_string()
                } else {
                    format!("\n{line}")
                };
                self.accumulated_text.push_str(&chunk);
                out.push(StreamEvent::TextDelta(chunk));
            }
            return out;
        }

        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            self.plain_text_lines.push(line.to_string());
            return vec![StreamEvent::LogLine(format!("stdout: {}", clip_one_line(trimmed, 180)))];
        };

        // Distinguish CLI streaming envelopes from plain JSON payloads (e.g. a mock script
        // printing a plan JSON `{"goal": "...", "steps": [...]}` directly on stdout!).
        let is_stream_envelope = match self.kind {
            CliKind::Claude => matches!(
                v.get("type").and_then(Value::as_str),
                Some("system" | "stream_event" | "assistant" | "user" | "result" | "rate_limit_event")
            ),
            CliKind::Agy => matches!(
                v.get("event").and_then(Value::as_str),
                Some("init" | "step_update" | "result" | "error")
            ),
            CliKind::Codex => matches!(
                v.get("type").and_then(Value::as_str),
                Some(
                    "thread.started"
                        | "turn.started"
                        | "turn.completed"
                        | "turn.failed"
                        | "item.started"
                        | "item.updated"
                        | "item.completed"
                        | "error"
                )
            ),
            CliKind::Custom => false,
        };

        if !is_stream_envelope {
            self.plain_text_lines.push(line.to_string());
            let mut out = vec![StreamEvent::LogLine(format!("stdout: {}", clip_one_line(trimmed, 180)))];
            if !self.seen_json {
                let chunk = if self.accumulated_text.is_empty() {
                    line.to_string()
                } else {
                    format!("\n{line}")
                };
                self.accumulated_text.push_str(&chunk);
                out.push(StreamEvent::TextDelta(chunk));
            }
            return out;
        }

        self.seen_json = true;
        match self.kind {
            CliKind::Claude => self.handle_claude(&v),
            CliKind::Agy => self.handle_agy(&v),
            CliKind::Codex => self.handle_codex(&v),
            CliKind::Custom => Vec::new(),
        }
    }

    /// Flush any buffered thinking line and return the final clean response text.
    pub fn finalize(mut self, raw_stdout: &str) -> (String, Vec<StreamEvent>) {
        let mut trailing = Vec::new();
        self.flush_thinking(&mut trailing, true);

        if !self.seen_json {
            return (raw_stdout.to_string(), trailing);
        }
        let text = self
            .final_result
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                if !self.accumulated_text.trim().is_empty() {
                    Some(self.accumulated_text)
                } else if !self.codex_messages.is_empty() {
                    Some(self.codex_messages.join("\n"))
                } else {
                    None
                }
            })
            .unwrap_or_else(|| raw_stdout.to_string());
        (text, trailing)
    }

    fn flush_thinking(&mut self, out: &mut Vec<StreamEvent>, force: bool) {
        if self.thinking_buf.is_empty() {
            return;
        }
        if force {
            let line = clip_one_line(&self.thinking_buf, 160);
            self.thinking_buf.clear();
            if !line.is_empty() {
                out.push(StreamEvent::LogLine(format!("💭 {line}")));
            }
            return;
        }
        while let Some(pos) = self.thinking_buf.find('\n') {
            let head = self.thinking_buf[..pos].trim().to_string();
            self.thinking_buf.drain(..=pos);
            if !head.is_empty() {
                out.push(StreamEvent::LogLine(format!("💭 {}", clip_one_line(&head, 160))));
            }
        }
        if self.thinking_buf.chars().count() >= 140 {
            let line = clip_one_line(&self.thinking_buf, 160);
            self.thinking_buf.clear();
            if !line.is_empty() {
                out.push(StreamEvent::LogLine(format!("💭 {line}")));
            }
        }
    }

    fn handle_claude(&mut self, v: &Value) -> Vec<StreamEvent> {
        let mut out = Vec::new();
        match v.get("type").and_then(Value::as_str).unwrap_or("") {
            "system" => {
                match v.get("subtype").and_then(Value::as_str).unwrap_or("") {
                    "init" => {
                        let model = v.get("model").and_then(Value::as_str).unwrap_or("claude");
                        out.push(StreamEvent::LogLine(format!("▶ セッション準備完了 ({model})")));
                    }
                    "status" => {
                        if let Some(st) = v.get("status").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                            out.push(StreamEvent::LogLine(format!("▶ 状態: {st}")));
                        }
                    }
                    // Skip verbose hook_started / hook_response dumps.
                    _ => {}
                }
            }
            "stream_event" => {
                let Some(ev) = v.get("event") else {
                    return out;
                };
                match ev.get("type").and_then(Value::as_str).unwrap_or("") {
                    "message_start" => {
                        self.claude_saw_text_delta = false;
                    }
                    "content_block_start" => {
                        if let Some(cb) = ev.get("content_block") {
                            match cb.get("type").and_then(Value::as_str).unwrap_or("") {
                                "thinking" => {
                                    out.push(StreamEvent::LogLine("💭 思考中…".into()));
                                }
                                "tool_use" => {
                                    self.flush_thinking(&mut out, true);
                                    let name = cb.get("name").and_then(Value::as_str).unwrap_or("tool");
                                    out.push(StreamEvent::LogLine(format!("🔧 ツール準備: {name}")));
                                }
                                "text" => {
                                    self.flush_thinking(&mut out, true);
                                }
                                _ => {}
                            }
                        }
                    }
                    "content_block_delta" => {
                        if let Some(delta) = ev.get("delta") {
                            match delta.get("type").and_then(Value::as_str).unwrap_or("") {
                                "text_delta" => {
                                    if let Some(text) = delta.get("text").and_then(Value::as_str) {
                                        if !text.is_empty() {
                                            self.claude_saw_text_delta = true;
                                            self.accumulated_text.push_str(text);
                                            out.push(StreamEvent::TextDelta(text.to_string()));
                                        }
                                    }
                                }
                                "thinking_delta" => {
                                    if let Some(th) = delta.get("thinking").and_then(Value::as_str) {
                                        self.thinking_buf.push_str(th);
                                        self.flush_thinking(&mut out, false);
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    "content_block_stop" => {
                        self.flush_thinking(&mut out, true);
                    }
                    _ => {}
                }
            }
            "assistant" => {
                self.flush_thinking(&mut out, true);
                if let Some(blocks) = v.pointer("/message/content").and_then(Value::as_array) {
                    for b in blocks {
                        match b.get("type").and_then(Value::as_str).unwrap_or("") {
                            "tool_use" => {
                                let name = b.get("name").and_then(Value::as_str).unwrap_or("tool");
                                let summary = format_tool_call(name, b.get("input"));
                                out.push(StreamEvent::LogLine(summary));
                            }
                            "text" => {
                                if let Some(text) = b.get("text").and_then(Value::as_str) {
                                    if !self.claude_saw_text_delta && !text.is_empty() {
                                        self.accumulated_text.push_str(text);
                                        out.push(StreamEvent::TextDelta(text.to_string()));
                                    }
                                    let first = clip_one_line(text, 140);
                                    if !first.is_empty() {
                                        out.push(StreamEvent::LogLine(format!("💬 {first}")));
                                    }
                                }
                            }
                            "thinking" => {
                                if let Some(th) = b.get("thinking").and_then(Value::as_str) {
                                    let preview = clip_one_line(th, 140);
                                    if !preview.is_empty() {
                                        out.push(StreamEvent::LogLine(format!("💭 {preview}")));
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            "user" => {
                if let Some(blocks) = v.pointer("/message/content").and_then(Value::as_array) {
                    for b in blocks {
                        if b.get("type").and_then(Value::as_str) == Some("tool_result") {
                            let is_err = b.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                            let content_str = b
                                .get("content")
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            if is_err {
                                out.push(StreamEvent::LogLine(format!(
                                    "⚠️ ツールエラー: {}",
                                    clip_one_line(content_str, 140)
                                )));
                            } else {
                                let lines = content_str.lines().count();
                                if lines > 0 {
                                    out.push(StreamEvent::LogLine(format!("↳ ツール結果取得（{lines} 行）")));
                                }
                            }
                        }
                    }
                }
            }
            "result" => {
                self.flush_thinking(&mut out, true);
                if let Some(res) = v.get("result").and_then(Value::as_str) {
                    self.final_result = Some(res.to_string());
                }
                if v.get("is_error").and_then(Value::as_bool) == Some(true) {
                    if let Some(res) = v.get("result").and_then(Value::as_str) {
                        self.push_error(res);
                    }
                    for key in ["api_error", "api_error_status"] {
                        match v.get(key) {
                            None | Some(Value::Null) => {}
                            Some(Value::String(x)) => self.push_error(&format!("{key}: {x}")),
                            Some(other) => self.push_error(&format!("{key}: {other}")),
                        }
                    }
                }
                let turns = v.get("num_turns").and_then(Value::as_u64);
                let dur_ms = v.get("duration_ms").and_then(Value::as_u64);
                let mut meta = Vec::new();
                if let Some(t) = turns {
                    meta.push(format!("{t} ターン"));
                }
                if let Some(ms) = dur_ms {
                    meta.push(format!("{:.1}s", ms as f64 / 1000.0));
                }
                if !meta.is_empty() {
                    out.push(StreamEvent::LogLine(format!("✅ 応答生成完了（{}）", meta.join(" / "))));
                }
            }
            _ => {}
        }
        out
    }

    fn handle_agy(&mut self, v: &Value) -> Vec<StreamEvent> {
        let mut out = Vec::new();
        match v.get("event").and_then(Value::as_str).unwrap_or("") {
            "init" => {
                out.push(StreamEvent::LogLine("▶ agy セッション準備完了".into()));
            }
            "step_update" => {
                let Some(su) = v.get("step_update") else {
                    return out;
                };
                let step_type = su.get("step_type").and_then(Value::as_str).unwrap_or("");
                let state = su.get("state").and_then(Value::as_str).unwrap_or("");
                if let Some(td) = su.get("thought_delta").and_then(Value::as_str) {
                    self.thinking_buf.push_str(td);
                    self.flush_thinking(&mut out, false);
                }
                if let Some(delta) = su.get("text_delta").and_then(Value::as_str) {
                    if !delta.is_empty() {
                        self.flush_thinking(&mut out, true);
                        self.accumulated_text.push_str(delta);
                        out.push(StreamEvent::TextDelta(delta.to_string()));
                    }
                }
                if let Some(calls) = su.get("tool_calls").and_then(Value::as_array) {
                    for c in calls {
                        let name = c.get("name").and_then(Value::as_str).unwrap_or("tool");
                        out.push(StreamEvent::LogLine(format_tool_call(name, c.get("args"))));
                    }
                } else if !step_type.is_empty()
                    && !matches!(step_type, "user_input" | "agent_response")
                    && matches!(state, "ACTIVE" | "RUNNING" | "DONE" | "ERROR")
                {
                    let detail = su
                        .get("tool_name")
                        .or_else(|| su.get("command"))
                        .or_else(|| su.get("path"))
                        .or_else(|| su.get("error"))
                        .and_then(Value::as_str)
                        .map(|s| format!(" {}", clip_one_line(s, 120)))
                        .unwrap_or_default();
                    let icon = if state == "ERROR" { "⚠️" } else { "🔧" };
                    out.push(StreamEvent::LogLine(format!("{icon} {step_type} [{state}]{detail}")));
                }
            }
            "result" => {
                self.flush_thinking(&mut out, true);
                if let Some(resp) = v.pointer("/result/response").and_then(Value::as_str) {
                    self.final_result = Some(resp.to_string());
                }
                if let Some(turns) = v.pointer("/result/num_turns").and_then(Value::as_u64) {
                    out.push(StreamEvent::LogLine(format!("✅ agy 応答完了（{turns} ターン）")));
                }
            }
            "error" => {
                let msg = v
                    .get("message")
                    .or_else(|| v.pointer("/error/message"))
                    .and_then(Value::as_str)
                    .unwrap_or("unknown error");
                out.push(StreamEvent::LogLine(format!("⚠️ agy エラー: {}", clip_one_line(msg, 160))));
            }
            _ => {}
        }
        out
    }

    fn handle_codex(&mut self, v: &Value) -> Vec<StreamEvent> {
        let mut out = Vec::new();
        match v.get("type").and_then(Value::as_str).unwrap_or("") {
            "thread.started" => {
                out.push(StreamEvent::LogLine("▶ Codex セッション準備完了".into()));
            }
            "turn.started" => {
                out.push(StreamEvent::LogLine("▶ Codex 思考開始".into()));
            }
            "item.started" => {
                if let Some(item) = v.get("item") {
                    match item.get("type").and_then(Value::as_str).unwrap_or("") {
                        "command_execution" => {
                            let cmd = item.get("command").and_then(Value::as_str).unwrap_or("");
                            out.push(StreamEvent::LogLine(format!("🔧 実行: {}", clip_one_line(cmd, 150))));
                        }
                        "file_change" => {
                            out.push(StreamEvent::LogLine("✏️ ファイル変更を適用中…".into()));
                        }
                        other if !other.is_empty() => {
                            out.push(StreamEvent::LogLine(format!("▶ {other}")));
                        }
                        _ => {}
                    }
                }
            }
            "item.completed" => {
                if let Some(item) = v.get("item") {
                    match item.get("type").and_then(Value::as_str).unwrap_or("") {
                        "agent_message" => {
                            if let Some(text) = item.get("text").and_then(Value::as_str) {
                                if !text.is_empty() {
                                    let chunk = if self.accumulated_text.is_empty() {
                                        text.to_string()
                                    } else {
                                        format!("\n\n{text}")
                                    };
                                    self.accumulated_text.push_str(&chunk);
                                    self.codex_messages.push(text.to_string());
                                    out.push(StreamEvent::TextDelta(chunk));
                                    out.push(StreamEvent::LogLine(format!("💬 {}", clip_one_line(text, 140))));
                                }
                            }
                        }
                        "reasoning" => {
                            if let Some(text) = item.get("text").and_then(Value::as_str) {
                                let p = clip_one_line(text, 160);
                                if !p.is_empty() {
                                    out.push(StreamEvent::LogLine(format!("💭 {p}")));
                                }
                            }
                        }
                        "command_execution" => {
                            let cmd = item.get("command").and_then(Value::as_str).unwrap_or("");
                            let code = item.get("exit_code").and_then(Value::as_i64);
                            let code_str = code.map(|c| format!("exit {c}")).unwrap_or_else(|| "done".into());
                            out.push(StreamEvent::LogLine(format!(
                                "↳ {code_str}: {}",
                                clip_one_line(cmd, 120)
                            )));
                        }
                        "file_change" => {
                            if let Some(changes) = item.get("changes").and_then(Value::as_array) {
                                let paths: Vec<&str> = changes
                                    .iter()
                                    .filter_map(|c| c.get("path").and_then(Value::as_str))
                                    .take(4)
                                    .collect();
                                if !paths.is_empty() {
                                    out.push(StreamEvent::LogLine(format!("✏️ 変更: {}", paths.join(", "))));
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            "turn.completed" => {
                if let Some(tok) = v.pointer("/usage/output_tokens").and_then(Value::as_u64) {
                    out.push(StreamEvent::LogLine(format!("✅ Codex ターン完了（出力 {tok} tok）")));
                }
            }
            "error" | "turn.failed" => {
                let found = v.get("message").or_else(|| v.pointer("/error/message")).and_then(Value::as_str);
                if let Some(m) = found {
                    self.push_error(m);
                }
                let msg = found.unwrap_or("error");
                out.push(StreamEvent::LogLine(format!("⚠️ Codex エラー: {}", clip_one_line(msg, 160))));
            }
            _ => {}
        }
        out
    }
}

fn format_tool_call(name: &str, input: Option<&Value>) -> String {
    let target = input.and_then(|v| {
        for key in ["file_path", "Path", "path", "pattern", "command", "CommandLine", "query", "url"] {
            if let Some(s) = v.get(key).and_then(Value::as_str) {
                let cleaned = s.trim().trim_matches('"');
                if !cleaned.is_empty() {
                    return Some(clip_one_line(cleaned, 120));
                }
            }
        }
        None
    });
    match target {
        Some(t) => format!("🔧 {name}: {t}"),
        None => format!("🔧 {name}"),
    }
}

fn clip_one_line(s: &str, max_chars: usize) -> String {
    let single: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let clipped: String = single.chars().take(max_chars).collect();
    if single.chars().count() > max_chars {
        format!("{clipped}…")
    } else {
        clipped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_claude_stream_json_tools_thinking_deltas_and_result() {
        let mut p = CliStreamParser::new(CliKind::Claude);
        let e1 = p.feed_line(r#"{"type":"system","subtype":"init","model":"claude-opus-5-5"}"#);
        assert!(matches!(&e1[0], StreamEvent::LogLine(s) if s.contains("claude-opus-5-5")));

        let e2 = p.feed_line(
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Read","input":{"file_path":"/tmp/eddy/src/main.rs"}}]}}"#,
        );
        assert!(matches!(&e2[0], StreamEvent::LogLine(s) if s.contains("Read") && s.contains("main.rs")));

        let e3 = p.feed_line(
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"原因は"}}}"#,
        );
        assert_eq!(e3, vec![StreamEvent::TextDelta("原因は".into())]);
        let e4 = p.feed_line(
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"ここです。"}}}"#,
        );
        assert_eq!(e4, vec![StreamEvent::TextDelta("ここです。".into())]);

        let _ = p.feed_line(r#"{"type":"result","result":"原因はここです。","num_turns":2,"duration_ms":1500}"#);
        let (final_text, _) = p.finalize("raw");
        assert_eq!(final_text, "原因はここです。");
    }

    #[test]
    fn parses_agy_and_codex_stream_json() {
        let mut agy = CliStreamParser::new(CliKind::Agy);
        let evs = agy.feed_line(
            r#"{"event":"step_update","step_update":{"state":"ACTIVE","step_type":"agent_response","text_delta":"hello "}}"#,
        );
        assert_eq!(evs, vec![StreamEvent::TextDelta("hello ".into())]);
        let _ = agy.feed_line(r#"{"event":"result","result":{"response":"hello world","num_turns":1}}"#);
        assert_eq!(agy.finalize("raw").0, "hello world");

        let mut codex = CliStreamParser::new(CliKind::Codex);
        let evs = codex.feed_line(
            r#"{"type":"item.started","item":{"type":"command_execution","command":"cargo test"}}"#,
        );
        assert!(matches!(&evs[0], StreamEvent::LogLine(s) if s.contains("cargo test")));
        let evs2 = codex.feed_line(
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"テスト通りました"}}"#,
        );
        assert!(evs2.iter().any(|e| matches!(e, StreamEvent::TextDelta(t) if t == "テスト通りました")));
        assert_eq!(codex.finalize("raw").0, "テスト通りました");
    }

    #[test]
    fn claude_error_result_is_kept_apart_from_reply() {
        let mut p = CliStreamParser::new(CliKind::Claude);
        let _ = p.feed_line(r#"{"type":"assistant","message":{"content":[{"type":"text","text":"始めます"}]}}"#);
        let _ = p.feed_line(
            r#"{"type":"result","subtype":"success","is_error":true,"api_error_status":429,"api_error":"usage_limit_reached","result":"hit your session limit"}"#,
        );
        let err = p.error_text();
        assert_eq!(err, "hit your session limit\napi_error: usage_limit_reached\napi_error_status: 429");
        assert_eq!(p.finalize("raw").0, "hit your session limit", "返事の文の作り方は変えない");

        let mut ok = CliStreamParser::new(CliKind::Claude);
        let _ = ok.feed_line(r#"{"type":"result","is_error":false,"result":"hit your session limit の話を書いた"}"#);
        assert_eq!(ok.error_text(), "");
    }

    #[test]
    fn codex_error_lines_are_kept_in_order_without_repeats() {
        let mut p = CliStreamParser::new(CliKind::Codex);
        let _ = p.feed_line(r#"{"type":"item.completed","item":{"id":"i1","type":"agent_message","text":"途中まで直した"}}"#);
        let _ = p.feed_line(r#"{"type":"error","message":"hit your usage limit."}"#);
        let _ = p.feed_line(r#"{"type":"turn.failed","error":{"message":"hit your usage limit."}}"#);
        let _ = p.feed_line(r#"{"type":"error","message":"reconnecting"}"#);
        assert_eq!(p.error_text(), "hit your usage limit.\nreconnecting");
        assert_eq!(p.finalize("raw").0, "途中まで直した");

        let mut agy = CliStreamParser::new(CliKind::Agy);
        let _ = agy.feed_line(r#"{"event":"error","message":"boom"}"#);
        assert_eq!(agy.error_text(), "", "Claude Code と Codex 以外は空");
    }

    #[test]
    fn plain_text_and_raw_plan_json_fall_back_losslessly() {
        let mut p = CliStreamParser::new(CliKind::Claude);
        let plan_json = r#"{"goal":"test","steps":[{"title":"s1"}]}"#;
        let evs = p.feed_line(plan_json);
        assert!(evs.iter().any(|e| matches!(e, StreamEvent::LogLine(s) if s.contains("stdout:"))));
        let (final_text, _) = p.finalize(plan_json);
        assert_eq!(final_text, plan_json);
    }
}

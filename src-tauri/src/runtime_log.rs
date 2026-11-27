//! Behind-the-scenes runtime log: a small ring buffer of what the overseer
//! brain, the workers and `daihon` are doing right now (process launches,
//! heartbeats while waiting, stderr lines, exits, errors).
//!
//! The chat UI shows the latest line under the "thinking" card and keeps the
//! full log in a drawer that is closed by default. Entries are also pushed to
//! the webview in real time through an optional listener
//! ([`crate::orchestrator::OrchestratorEvent::RuntimeLog`]).

use std::collections::VecDeque;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use serde::{Deserialize, Serialize};

/// How many entries the app keeps (oldest are dropped first).
pub const RUNTIME_LOG_CAPACITY: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuntimeLogEntry {
    pub id: u64,
    /// RFC 3339 (UTC).
    pub timestamp: String,
    pub level: LogLevel,
    /// Who produced the line: `overseer/cli:claude`, `worker:codex`, `daihon`, ...
    pub source: String,
    pub message: String,
    /// Seconds since the operation the line belongs to started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elapsed_secs: Option<f64>,
}

/// Bounded, thread-safe log storage.
pub struct RuntimeLogBuffer {
    entries: Mutex<VecDeque<RuntimeLogEntry>>,
    next_id: AtomicU64,
    capacity: usize,
}

impl Default for RuntimeLogBuffer {
    fn default() -> Self {
        Self::new(RUNTIME_LOG_CAPACITY)
    }
}

impl RuntimeLogBuffer {
    pub fn new(capacity: usize) -> Self {
        Self {
            entries: Mutex::new(VecDeque::with_capacity(capacity.min(1024))),
            next_id: AtomicU64::new(1),
            capacity: capacity.max(1),
        }
    }

    pub fn push(
        &self,
        level: LogLevel,
        source: &str,
        message: &str,
        elapsed: Option<Duration>,
    ) -> RuntimeLogEntry {
        let entry = RuntimeLogEntry {
            id: self.next_id.fetch_add(1, Ordering::Relaxed),
            timestamp: Utc::now().to_rfc3339(),
            level,
            source: source.to_string(),
            message: message.to_string(),
            elapsed_secs: elapsed.map(|d| (d.as_secs_f64() * 10.0).round() / 10.0),
        };
        if let Ok(mut q) = self.entries.lock() {
            while q.len() >= self.capacity {
                q.pop_front();
            }
            q.push_back(entry.clone());
        }
        entry
    }

    /// Oldest first.
    pub fn list(&self) -> Vec<RuntimeLogEntry> {
        self.entries.lock().map(|q| q.iter().cloned().collect()).unwrap_or_default()
    }

    pub fn clear(&self) {
        if let Ok(mut q) = self.entries.lock() {
            q.clear();
        }
    }

    pub fn len(&self) -> usize {
        self.entries.lock().map(|q| q.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

pub type LogListener = Arc<dyn Fn(&RuntimeLogEntry) + Send + Sync>;

/// Cheap, cloneable handle used by brains, the orchestrator and runners.
/// A [`RuntimeLogger::disabled`] logger drops every line.
#[derive(Clone, Default)]
pub struct RuntimeLogger {
    buffer: Option<Arc<RuntimeLogBuffer>>,
    listener: Option<LogListener>,
}

impl fmt::Debug for RuntimeLogger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RuntimeLogger")
            .field("enabled", &self.is_enabled())
            .field("listener", &self.listener.is_some())
            .finish()
    }
}

impl RuntimeLogger {
    pub fn disabled() -> Self {
        Self::default()
    }

    pub fn new(buffer: Arc<RuntimeLogBuffer>) -> Self {
        Self {
            buffer: Some(buffer),
            listener: None,
        }
    }

    /// Also call `listener` for every new entry (real-time UI events).
    pub fn with_listener(mut self, listener: LogListener) -> Self {
        self.listener = Some(listener);
        self
    }

    pub fn is_enabled(&self) -> bool {
        self.buffer.is_some()
    }

    pub fn log(
        &self,
        level: LogLevel,
        source: &str,
        message: impl AsRef<str>,
        elapsed: Option<Duration>,
    ) -> Option<RuntimeLogEntry> {
        let buffer = self.buffer.as_ref()?;
        let entry = buffer.push(level, source, message.as_ref(), elapsed);
        if let Some(l) = &self.listener {
            l(&entry);
        }
        Some(entry)
    }

    pub fn info(&self, source: &str, message: impl AsRef<str>) {
        self.log(LogLevel::Info, source, message, None);
    }

    pub fn warn(&self, source: &str, message: impl AsRef<str>) {
        self.log(LogLevel::Warn, source, message, None);
    }

    pub fn error(&self, source: &str, message: impl AsRef<str>) {
        self.log(LogLevel::Error, source, message, None);
    }
}

/// `12.3s` style rendering for messages.
pub fn secs(d: Duration) -> String {
    format!("{:.1}s", d.as_secs_f64())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_buffer_keeps_latest_entries_with_increasing_ids() {
        let b = RuntimeLogBuffer::new(3);
        for i in 0..5 {
            b.push(LogLevel::Info, "t", &format!("m{i}"), None);
        }
        let l = b.list();
        assert_eq!(l.len(), 3);
        assert_eq!(l.iter().map(|e| e.message.as_str()).collect::<Vec<_>>(), ["m2", "m3", "m4"]);
        assert!(l.windows(2).all(|w| w[0].id < w[1].id));
        b.clear();
        assert!(b.is_empty());
    }

    #[test]
    fn default_capacity_is_200() {
        let b = RuntimeLogBuffer::default();
        for i in 0..250 {
            b.push(LogLevel::Info, "t", &i.to_string(), None);
        }
        assert_eq!(b.len(), RUNTIME_LOG_CAPACITY);
        assert_eq!(b.list()[0].message, "50");
    }

    #[test]
    fn logger_notifies_listener_and_serialises_lowercase_levels() {
        let buffer = Arc::new(RuntimeLogBuffer::default());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        let logger = RuntimeLogger::new(buffer.clone())
            .with_listener(Arc::new(move |e: &RuntimeLogEntry| seen2.lock().unwrap().push(e.clone())));
        logger.log(LogLevel::Warn, "overseer/cli:claude", "stderr: x", Some(Duration::from_millis(1540)));
        logger.error("daihon", "boom");
        assert_eq!(seen.lock().unwrap().len(), 2);
        let v = serde_json::to_value(&buffer.list()[0]).unwrap();
        assert_eq!(v["level"], "warn");
        assert_eq!(v["source"], "overseer/cli:claude");
        assert_eq!(v["elapsed_secs"], 1.5);
        let v = serde_json::to_value(&buffer.list()[1]).unwrap();
        assert_eq!(v["level"], "error");
        assert!(v.get("elapsed_secs").is_none());
    }

    #[test]
    fn disabled_logger_is_a_no_op() {
        let l = RuntimeLogger::disabled();
        assert!(!l.is_enabled());
        assert!(l.log(LogLevel::Info, "x", "y", None).is_none());
    }
}

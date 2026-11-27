//! Live registry of agents and sub-processes currently running under Kantoku.
//!
//! Every real execution (overseer thinking, worker step, background
//! investigation subagent, artifact verification, `daihon watch`) acquires an
//! [`ActiveAgentGuard`] for the exact duration of the operation. Dropping the
//! guard automatically unregisters the entry (even on error or panic), so the
//! UI and the overseer always see the ground truth of what is running right now.

use std::sync::{Arc, Mutex};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentRole {
    Overseer,
    Worker,
    Subagent,
    Verify,
    Daihon,
}

impl AgentRole {
    pub fn label_ja(self) -> &'static str {
        match self {
            AgentRole::Overseer => "俯瞰",
            AgentRole::Worker => "作業",
            AgentRole::Subagent => "裏調査",
            AgentRole::Verify => "検証",
            AgentRole::Daihon => "Daihon",
        }
    }
}

/// One live agent / tool execution currently running under Kantoku.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveAgent {
    pub id: String,
    pub role: AgentRole,
    /// Agent / tool identifier (`claude`, `codex`, `agy`, `verify`, `daihon`, `overseer`).
    pub agent: String,
    /// Matching `RuntimeLogEntry.source` key (e.g. `worker:claude`, `subagent:agy`, `verify`).
    pub log_source: String,
    pub project_id: Option<String>,
    pub project_name: Option<String>,
    /// Concise Japanese description of what this agent is currently doing.
    pub task: String,
    /// `"in_app"` or `"daemon"`.
    pub runner_mode: String,
    /// RFC 3339 start time so the UI can show a live ticking timer.
    pub started_at: String,
}

impl ActiveAgent {
    /// One-line factual description injected into overseer chat prompts so the
    /// overseer never hallucinates running or idle agents.
    pub fn prompt_line(&self) -> String {
        let proj = self.project_name.as_deref().unwrap_or("-");
        let mode = if self.runner_mode == "daemon" {
            "デーモン"
        } else {
            "アプリ内"
        };
        format!(
            "- [{} / {} / {mode}] {proj}: {}（開始: {}）",
            self.role.label_ja(),
            self.agent,
            self.task,
            self.started_at
        )
    }
}

pub struct ActiveAgentSpec {
    pub role: AgentRole,
    pub agent: String,
    pub log_source: String,
    pub project_id: Option<String>,
    pub project_name: Option<String>,
    pub task: String,
}

pub type ActiveAgentsListener = Arc<dyn Fn(&[ActiveAgent]) + Send + Sync>;

/// Thread-safe registry of currently active agents inside one process (either
/// the desktop app or `kantoku --daemon`).
pub struct ActiveAgentRegistry {
    runner_mode: String,
    entries: Mutex<Vec<ActiveAgent>>,
    listeners: Mutex<Vec<ActiveAgentsListener>>,
}

impl ActiveAgentRegistry {
    pub fn new(runner_mode: impl Into<String>) -> Self {
        Self {
            runner_mode: runner_mode.into(),
            entries: Mutex::new(Vec::new()),
            listeners: Mutex::new(Vec::new()),
        }
    }

    pub fn add_listener(&self, listener: ActiveAgentsListener) {
        if let Ok(mut ls) = self.listeners.lock() {
            ls.push(listener);
        }
    }

    pub fn list(&self) -> Vec<ActiveAgent> {
        self.entries.lock().map(|e| e.clone()).unwrap_or_default()
    }

    pub fn register(self: &Arc<Self>, spec: ActiveAgentSpec) -> ActiveAgentGuard {
        let entry = ActiveAgent {
            id: Uuid::new_v4().to_string(),
            role: spec.role,
            agent: spec.agent,
            log_source: spec.log_source,
            project_id: spec.project_id,
            project_name: spec.project_name,
            task: spec.task,
            runner_mode: self.runner_mode.clone(),
            started_at: Utc::now().to_rfc3339(),
        };
        let id = entry.id.clone();
        let snapshot = {
            let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            g.push(entry);
            g.clone()
        };
        self.notify(&snapshot);
        ActiveAgentGuard {
            registry: Arc::clone(self),
            id,
        }
    }

    /// Update the live task description for an existing active agent entry.
    pub fn update_task(&self, id: &str, task: impl Into<String>) {
        let snapshot = {
            let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = g.iter_mut().find(|e| e.id == id) {
                entry.task = task.into();
                Some(g.clone())
            } else {
                None
            }
        };
        if let Some(snap) = snapshot {
            self.notify(&snap);
        }
    }

    fn remove(&self, id: &str) {
        let snapshot = {
            let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            let before = g.len();
            g.retain(|e| e.id != id);
            (g.len() != before).then(|| g.clone())
        };
        if let Some(snap) = snapshot {
            self.notify(&snap);
        }
    }

    fn notify(&self, snapshot: &[ActiveAgent]) {
        let listeners: Vec<ActiveAgentsListener> = self
            .listeners
            .lock()
            .map(|ls| ls.clone())
            .unwrap_or_default();
        for l in listeners {
            l(snapshot);
        }
    }
}

/// RAII handle that removes the active agent entry when dropped.
pub struct ActiveAgentGuard {
    registry: Arc<ActiveAgentRegistry>,
    id: String,
}

impl ActiveAgentGuard {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn update_task(&self, task: impl Into<String>) {
        self.registry.update_task(&self.id, task);
    }
}

impl Drop for ActiveAgentGuard {
    fn drop(&mut self) {
        self.registry.remove(&self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn guard_registers_updates_and_unregisters_on_drop() {
        let reg = Arc::new(ActiveAgentRegistry::new("in_app"));
        let notifications = Arc::new(AtomicUsize::new(0));
        let n = notifications.clone();
        reg.add_listener(Arc::new(move |_| {
            n.fetch_add(1, Ordering::SeqCst);
        }));

        assert!(reg.list().is_empty());
        {
            let guard = reg.register(ActiveAgentSpec {
                role: AgentRole::Worker,
                agent: "claude".into(),
                log_source: "worker:claude".into(),
                project_id: Some("p1".into()),
                project_name: Some("veilvoice".into()),
                task: "Step 1/4「設計」".into(),
            });
            let list = reg.list();
            assert_eq!(list.len(), 1);
            assert_eq!(list[0].agent, "claude");
            assert_eq!(list[0].runner_mode, "in_app");
            assert!(list[0].prompt_line().contains("作業 / claude"));

            guard.update_task("Step 1/4「設計」（再試行 2）");
            assert_eq!(reg.list()[0].task, "Step 1/4「設計」（再試行 2）");
        }
        assert!(reg.list().is_empty());
        assert_eq!(notifications.load(Ordering::SeqCst), 3);
    }
}

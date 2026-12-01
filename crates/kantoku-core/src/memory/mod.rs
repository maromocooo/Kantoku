//! SQLite-backed persistent context store for the overseer agent.
//!
//! Every record (session, message, decision, glossary term, plan, worker run)
//! is scoped by `project_id`, and session-scoped records are additionally
//! checked against the session's owning project so that memories from one
//! project can never be written into, or overwrite, another project.

mod extract;
mod orchestration;
mod schema;
mod search;

pub use extract::{extract_from_text, DecisionDraft, Extracted, TermDraft};
pub use orchestration::{
    ChangedFile, EventRecord, FileChange, NewEvent, NewPlan, NewPlanStep, NewWorkerRun, StepUpdate,
    WorkerRunCompletion, MESSAGE_KINDS,
};
pub use search::{
    contains_word, group_by_project, normalize_text, parse_query, ContextBundle, HitKind, ParsedQuery,
    ProjectHits, SearchHit,
};

use std::path::Path;

use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub enum MemoryError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("{kind} not found: {id}")]
    NotFound { kind: &'static str, id: String },
    #[error("session {session_id} belongs to project {actual}, not {expected}")]
    ProjectMismatch {
        session_id: String,
        expected: String,
        actual: String,
    },
    #[error("invalid input: {0}")]
    Invalid(String),
}

pub type Result<T> = std::result::Result<T, MemoryError>;

pub(crate) fn now() -> String {
    Utc::now().to_rfc3339()
}

pub(crate) fn new_id() -> String {
    Uuid::new_v4().to_string()
}

pub(crate) fn require_non_empty(field: &str, value: &str) -> Result<()> {
    if value.trim().is_empty() {
        return Err(MemoryError::Invalid(format!("{field} must not be empty")));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Records
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub root_path: Option<String>,
    pub description: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub project_id: String,
    pub title: Option<String>,
    pub started_at: String,
    pub ended_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub project_id: String,
    pub session_id: String,
    pub role: String,
    /// `chat`, `qa`, `plan`, `progress`, `course_correction` or `report`.
    /// Q&A messages are excluded from the work context handed to workers.
    #[serde(default = "default_message_kind")]
    pub kind: String,
    pub content: String,
    pub created_at: String,
}

fn default_message_kind() -> String {
    "chat".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decision {
    pub id: String,
    pub project_id: String,
    pub session_id: Option<String>,
    pub title: String,
    pub conclusion: String,
    pub rationale: Option<String>,
    pub tradeoffs: Option<String>,
    pub source_ref: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewDecision {
    pub project_id: String,
    pub session_id: Option<String>,
    pub title: String,
    pub conclusion: String,
    pub rationale: Option<String>,
    pub tradeoffs: Option<String>,
    pub source_ref: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlossaryTerm {
    pub id: String,
    pub project_id: String,
    pub session_id: Option<String>,
    pub term: String,
    pub meaning: String,
    pub context: Option<String>,
    pub source_ref: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewTerm {
    pub project_id: String,
    pub session_id: Option<String>,
    pub term: String,
    pub meaning: String,
    pub context: Option<String>,
    pub source_ref: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    pub id: String,
    pub project_id: String,
    pub session_id: Option<String>,
    pub goal: String,
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
    /// The user's original request, verbatim.
    #[serde(default)]
    pub request: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub approach: Option<String>,
    /// Orchestrator-owned JSON (related memories, verification commands, ...).
    #[serde(default)]
    pub details_json: Option<String>,
    pub steps: Vec<PlanStep>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanStep {
    pub id: String,
    pub plan_id: String,
    pub position: i64,
    pub title: String,
    pub status: String,
    pub assigned_agent: Option<String>,
    pub updated_at: String,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub instructions: Option<String>,
    /// Path globs this step is expected to touch (empty = unrestricted).
    #[serde(default)]
    pub expected_paths: Vec<String>,
    #[serde(default)]
    pub routing_reason: Option<String>,
    #[serde(default)]
    pub result_summary: Option<String>,
    #[serde(default)]
    pub attempts: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerRun {
    pub id: String,
    pub project_id: String,
    pub plan_step_id: Option<String>,
    pub agent: String,
    pub prompt: String,
    pub status: String,
    pub exit_code: Option<i64>,
    pub output_summary: Option<String>,
    pub started_at: String,
    pub finished_at: Option<String>,
    #[serde(default)]
    pub workdir: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub stdout: Option<String>,
    #[serde(default)]
    pub stderr: Option<String>,
    #[serde(default)]
    pub changed_files: Vec<ChangedFile>,
    #[serde(default)]
    pub duration_ms: Option<i64>,
    #[serde(default)]
    pub routing_reason: Option<String>,
    #[serde(default = "default_attempt")]
    pub attempt: i64,
}

fn default_attempt() -> i64 {
    1
}

/// Explicit relation between two context-graph nodes (see `graph` module for
/// the node id format, e.g. `decision:<id>` / `term:<id>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphLink {
    pub id: String,
    pub project_id: Option<String>,
    pub from_node: String,
    pub to_node: String,
    pub relation: String,
    pub note: Option<String>,
    pub created_at: String,
}

/// Result of [`MemoryStore::ingest_message`]: the stored message plus any
/// decisions / terms that were extracted from it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestOutcome {
    pub message: Message,
    pub decisions: Vec<Decision>,
    pub terms: Vec<GlossaryTerm>,
}

pub const GRAPH_LINK_RELATIONS: &[&str] =
    &["belongs_to", "parent_of", "references", "informed_by", "derived_from"];

// ---------------------------------------------------------------------------
// Store
// ---------------------------------------------------------------------------

pub struct MemoryStore {
    conn: Connection,
}

impl MemoryStore {
    /// Open (and migrate) a database file, creating parent directories.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| MemoryError::Invalid(format!("cannot create db dir: {e}")))?;
            }
        }
        Self::from_connection(Connection::open(path)?)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::from_connection(Connection::open_in_memory()?)
    }

    fn from_connection(conn: Connection) -> Result<Self> {
        schema::migrate(&conn)?;
        Ok(Self { conn })
    }

    pub fn schema_version(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))?)
    }

    pub(crate) fn conn(&self) -> &Connection {
        &self.conn
    }

    // -- projects -----------------------------------------------------------

    /// Create a project, or update root path / description of an existing
    /// project with the same name (names are unique, case-insensitively).
    pub fn upsert_project(
        &self,
        name: &str,
        root_path: Option<&str>,
        description: Option<&str>,
    ) -> Result<Project> {
        let name = name.trim();
        require_non_empty("project name", name)?;
        let ts = now();
        if let Some(existing) = self.find_project_by_name(name)? {
            self.conn.execute(
                "UPDATE projects SET root_path = COALESCE(?1, root_path),
                        description = COALESCE(?2, description), updated_at = ?3
                 WHERE id = ?4",
                params![root_path, description, ts, existing.id],
            )?;
            return self.get_project(&existing.id);
        }
        let id = new_id();
        self.conn.execute(
            "INSERT INTO projects (id, name, root_path, description, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
            params![id, name, root_path, description, ts],
        )?;
        self.get_project(&id)
    }

    pub fn get_project(&self, id: &str) -> Result<Project> {
        self.conn
            .query_row(
                "SELECT id, name, root_path, description, created_at, updated_at
                 FROM projects WHERE id = ?1",
                [id],
                project_from_row,
            )
            .optional()?
            .ok_or_else(|| MemoryError::NotFound {
                kind: "project",
                id: id.to_string(),
            })
    }

    pub fn find_project_by_name(&self, name: &str) -> Result<Option<Project>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, name, root_path, description, created_at, updated_at
                 FROM projects WHERE name = ?1 COLLATE NOCASE",
                [name.trim()],
                project_from_row,
            )
            .optional()?)
    }

    pub fn list_projects(&self) -> Result<Vec<Project>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, root_path, description, created_at, updated_at
             FROM projects ORDER BY name COLLATE NOCASE, id",
        )?;
        let rows = stmt.query_map([], project_from_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    // -- sessions -----------------------------------------------------------

    pub fn start_session(&self, project_id: &str, title: Option<&str>) -> Result<Session> {
        self.get_project(project_id)?;
        let id = new_id();
        self.conn.execute(
            "INSERT INTO sessions (id, project_id, title, started_at) VALUES (?1, ?2, ?3, ?4)",
            params![id, project_id, title, now()],
        )?;
        self.get_session(&id)
    }

    pub fn end_session(&self, session_id: &str) -> Result<Session> {
        let changed = self.conn.execute(
            "UPDATE sessions SET ended_at = ?1 WHERE id = ?2 AND ended_at IS NULL",
            params![now(), session_id],
        )?;
        let session = self.get_session(session_id)?;
        if changed == 0 && session.ended_at.is_none() {
            return Err(MemoryError::Invalid(format!(
                "session {session_id} could not be ended"
            )));
        }
        Ok(session)
    }

    pub fn get_session(&self, id: &str) -> Result<Session> {
        self.conn
            .query_row(
                "SELECT id, project_id, title, started_at, ended_at FROM sessions WHERE id = ?1",
                [id],
                session_from_row,
            )
            .optional()?
            .ok_or_else(|| MemoryError::NotFound {
                kind: "session",
                id: id.to_string(),
            })
    }

    pub fn list_sessions(&self, project_id: &str) -> Result<Vec<Session>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, project_id, title, started_at, ended_at FROM sessions
             WHERE project_id = ?1 ORDER BY started_at, rowid",
        )?;
        let rows = stmt.query_map([project_id], session_from_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Ensure `session_id` (if any) belongs to `project_id`.
    pub(crate) fn check_session_project(&self, project_id: &str, session_id: Option<&str>) -> Result<()> {
        self.get_project(project_id)?;
        if let Some(sid) = session_id {
            let session = self.get_session(sid)?;
            if session.project_id != project_id {
                return Err(MemoryError::ProjectMismatch {
                    session_id: sid.to_string(),
                    expected: project_id.to_string(),
                    actual: session.project_id,
                });
            }
        }
        Ok(())
    }

    // -- messages -----------------------------------------------------------

    /// Append a message; the project is always derived from the session.
    pub fn append_message(&self, session_id: &str, role: &str, content: &str) -> Result<Message> {
        self.append_message_kind(session_id, role, "chat", content)
    }

    /// Append a message with an explicit kind (see [`MESSAGE_KINDS`]).
    pub fn append_message_kind(
        &self,
        session_id: &str,
        role: &str,
        kind: &str,
        content: &str,
    ) -> Result<Message> {
        require_non_empty("role", role)?;
        if !MESSAGE_KINDS.contains(&kind) {
            return Err(MemoryError::Invalid(format!("unknown message kind {kind:?}")));
        }
        let session = self.get_session(session_id)?;
        let id = new_id();
        self.conn.execute(
            "INSERT INTO messages (id, project_id, session_id, role, kind, content, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![id, session.project_id, session_id, role, kind, content, now()],
        )?;
        self.get_message(&id)
    }

    pub fn get_message(&self, id: &str) -> Result<Message> {
        self.conn
            .query_row(
                "SELECT id, project_id, session_id, role, kind, content, created_at
                 FROM messages WHERE id = ?1",
                [id],
                message_from_row,
            )
            .optional()?
            .ok_or_else(|| MemoryError::NotFound {
                kind: "message",
                id: id.to_string(),
            })
    }

    pub fn list_messages(&self, session_id: &str) -> Result<Vec<Message>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, project_id, session_id, role, kind, content, created_at
             FROM messages WHERE session_id = ?1 ORDER BY seq",
        )?;
        let rows = stmt.query_map([session_id], message_from_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn list_project_messages(&self, project_id: &str) -> Result<Vec<Message>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, project_id, session_id, role, kind, content, created_at
             FROM messages WHERE project_id = ?1 ORDER BY seq",
        )?;
        let rows = stmt.query_map([project_id], message_from_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    // -- decisions ----------------------------------------------------------

    pub fn record_decision(&self, input: NewDecision) -> Result<Decision> {
        require_non_empty("decision title", &input.title)?;
        require_non_empty("decision conclusion", &input.conclusion)?;
        self.check_session_project(&input.project_id, input.session_id.as_deref())?;
        let id = new_id();
        self.conn.execute(
            "INSERT INTO decisions (id, project_id, session_id, title, conclusion, rationale,
                                    tradeoffs, source_ref, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                id,
                input.project_id,
                input.session_id,
                input.title.trim(),
                input.conclusion.trim(),
                input.rationale,
                input.tradeoffs,
                input.source_ref,
                now()
            ],
        )?;
        self.get_decision(&id)
    }

    pub fn get_decision(&self, id: &str) -> Result<Decision> {
        self.conn
            .query_row(
                &format!("SELECT {DECISION_COLS} FROM decisions WHERE id = ?1"),
                [id],
                decision_from_row,
            )
            .optional()?
            .ok_or_else(|| MemoryError::NotFound {
                kind: "decision",
                id: id.to_string(),
            })
    }

    pub fn list_decisions(&self, project_id: &str) -> Result<Vec<Decision>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {DECISION_COLS} FROM decisions WHERE project_id = ?1 ORDER BY created_at, rowid"
        ))?;
        let rows = stmt.query_map([project_id], decision_from_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn list_all_decisions(&self) -> Result<Vec<Decision>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {DECISION_COLS} FROM decisions ORDER BY project_id, created_at, rowid"
        ))?;
        let rows = stmt.query_map([], decision_from_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    // -- glossary -----------------------------------------------------------

    /// Insert or update a term. Terms are unique per `(project_id, term)`
    /// (case-insensitive), so updating a term in one project never touches the
    /// same term in another project.
    pub fn upsert_term(&self, input: NewTerm) -> Result<GlossaryTerm> {
        let term = input.term.trim();
        require_non_empty("term", term)?;
        require_non_empty("term meaning", &input.meaning)?;
        self.check_session_project(&input.project_id, input.session_id.as_deref())?;
        let ts = now();
        let existing: Option<String> = self
            .conn
            .query_row(
                "SELECT id FROM glossary_terms WHERE project_id = ?1 AND term = ?2 COLLATE NOCASE",
                params![input.project_id, term],
                |r| r.get(0),
            )
            .optional()?;
        let id = match existing {
            Some(id) => {
                self.conn.execute(
                    "UPDATE glossary_terms SET meaning = ?1, context = COALESCE(?2, context),
                            session_id = COALESCE(?3, session_id),
                            source_ref = COALESCE(?4, source_ref), updated_at = ?5
                     WHERE id = ?6",
                    params![
                        input.meaning.trim(),
                        input.context,
                        input.session_id,
                        input.source_ref,
                        ts,
                        id
                    ],
                )?;
                id
            }
            None => {
                let id = new_id();
                self.conn.execute(
                    "INSERT INTO glossary_terms (id, project_id, session_id, term, meaning, context,
                                                 source_ref, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
                    params![
                        id,
                        input.project_id,
                        input.session_id,
                        term,
                        input.meaning.trim(),
                        input.context,
                        input.source_ref,
                        ts
                    ],
                )?;
                id
            }
        };
        self.get_term(&id)
    }

    pub fn get_term(&self, id: &str) -> Result<GlossaryTerm> {
        self.conn
            .query_row(
                &format!("SELECT {TERM_COLS} FROM glossary_terms WHERE id = ?1"),
                [id],
                term_from_row,
            )
            .optional()?
            .ok_or_else(|| MemoryError::NotFound {
                kind: "glossary term",
                id: id.to_string(),
            })
    }

    pub fn find_term(&self, project_id: &str, term: &str) -> Result<Option<GlossaryTerm>> {
        Ok(self
            .conn
            .query_row(
                &format!(
                    "SELECT {TERM_COLS} FROM glossary_terms
                     WHERE project_id = ?1 AND term = ?2 COLLATE NOCASE"
                ),
                params![project_id, term.trim()],
                term_from_row,
            )
            .optional()?)
    }

    pub fn list_terms(&self, project_id: &str) -> Result<Vec<GlossaryTerm>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {TERM_COLS} FROM glossary_terms WHERE project_id = ?1
             ORDER BY term COLLATE NOCASE, id"
        ))?;
        let rows = stmt.query_map([project_id], term_from_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn list_all_terms(&self) -> Result<Vec<GlossaryTerm>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {TERM_COLS} FROM glossary_terms ORDER BY project_id, term COLLATE NOCASE, id"
        ))?;
        let rows = stmt.query_map([], term_from_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    // -- extraction ---------------------------------------------------------

    /// Store a conversation message and persist any decisions / terms that
    /// the rule-based extractor finds in it. Extracted records carry the
    /// message's project, session and `message:<id>` as `source_ref`.
    pub fn ingest_message(
        &self,
        session_id: &str,
        role: &str,
        content: &str,
    ) -> Result<IngestOutcome> {
        let message = self.append_message(session_id, role, content)?;
        let extracted = extract_from_text(content);
        let source_ref = format!("message:{}", message.id);
        let mut decisions = Vec::new();
        for draft in extracted.decisions {
            decisions.push(self.record_decision(NewDecision {
                project_id: message.project_id.clone(),
                session_id: Some(session_id.to_string()),
                title: draft.title,
                conclusion: draft.conclusion,
                rationale: draft.rationale,
                tradeoffs: draft.tradeoffs,
                source_ref: Some(source_ref.clone()),
            })?);
        }
        let mut terms = Vec::new();
        for draft in extracted.terms {
            terms.push(self.upsert_term(NewTerm {
                project_id: message.project_id.clone(),
                session_id: Some(session_id.to_string()),
                term: draft.term,
                meaning: draft.meaning,
                context: draft.context,
                source_ref: Some(source_ref.clone()),
            })?);
        }
        Ok(IngestOutcome {
            message,
            decisions,
            terms,
        })
    }

    // -- plans --------------------------------------------------------------

    pub fn create_plan(
        &self,
        project_id: &str,
        session_id: Option<&str>,
        goal: &str,
        steps: &[&str],
    ) -> Result<Plan> {
        require_non_empty("plan goal", goal)?;
        self.check_session_project(project_id, session_id)?;
        let id = new_id();
        let ts = now();
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO plans (id, project_id, session_id, goal, status, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, 'draft', ?5, ?5)",
            params![id, project_id, session_id, goal, ts],
        )?;
        for (i, title) in steps.iter().enumerate() {
            tx.execute(
                "INSERT INTO plan_steps (id, plan_id, position, title, status, updated_at)
                 VALUES (?1, ?2, ?3, ?4, 'pending', ?5)",
                params![new_id(), id, i as i64 + 1, title, ts],
            )?;
        }
        tx.commit()?;
        self.get_plan(&id)
    }

    pub fn get_plan(&self, id: &str) -> Result<Plan> {
        let mut plan = self
            .conn
            .query_row(
                "SELECT id, project_id, session_id, goal, status, created_at, updated_at,
                        request, summary, approach, details_json
                 FROM plans WHERE id = ?1",
                [id],
                |r| {
                    Ok(Plan {
                        id: r.get(0)?,
                        project_id: r.get(1)?,
                        session_id: r.get(2)?,
                        goal: r.get(3)?,
                        status: r.get(4)?,
                        created_at: r.get(5)?,
                        updated_at: r.get(6)?,
                        request: r.get(7)?,
                        summary: r.get(8)?,
                        approach: r.get(9)?,
                        details_json: r.get(10)?,
                        steps: Vec::new(),
                    })
                },
            )
            .optional()?
            .ok_or_else(|| MemoryError::NotFound {
                kind: "plan",
                id: id.to_string(),
            })?;
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {PLAN_STEP_COLS} FROM plan_steps WHERE plan_id = ?1 ORDER BY position"
        ))?;
        plan.steps = stmt
            .query_map([id], plan_step_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(plan)
    }

    pub fn list_plans(&self, project_id: &str) -> Result<Vec<Plan>> {
        let ids: Vec<String> = {
            let mut stmt = self.conn.prepare(
                "SELECT id FROM plans WHERE project_id = ?1 ORDER BY created_at, rowid",
            )?;
            let rows = stmt.query_map([project_id], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        ids.iter().map(|id| self.get_plan(id)).collect()
    }

    pub fn set_plan_status(&self, plan_id: &str, status: &str) -> Result<Plan> {
        require_non_empty("plan status", status)?;
        let n = self.conn.execute(
            "UPDATE plans SET status = ?1, updated_at = ?2 WHERE id = ?3",
            params![status, now(), plan_id],
        )?;
        if n == 0 {
            return Err(MemoryError::NotFound {
                kind: "plan",
                id: plan_id.to_string(),
            });
        }
        self.get_plan(plan_id)
    }

    pub fn update_plan_step(
        &self,
        step_id: &str,
        status: &str,
        assigned_agent: Option<&str>,
    ) -> Result<PlanStep> {
        require_non_empty("plan step status", status)?;
        let n = self.conn.execute(
            "UPDATE plan_steps SET status = ?1, assigned_agent = COALESCE(?2, assigned_agent),
                    updated_at = ?3 WHERE id = ?4",
            params![status, assigned_agent, now(), step_id],
        )?;
        if n == 0 {
            return Err(MemoryError::NotFound {
                kind: "plan step",
                id: step_id.to_string(),
            });
        }
        self.get_plan_step(step_id)
    }

    // -- worker runs --------------------------------------------------------

    pub fn start_worker_run(
        &self,
        project_id: &str,
        plan_step_id: Option<&str>,
        agent: &str,
        prompt: &str,
    ) -> Result<WorkerRun> {
        require_non_empty("agent", agent)?;
        self.get_project(project_id)?;
        if let Some(step_id) = plan_step_id {
            let owner: Option<String> = self
                .conn
                .query_row(
                    "SELECT p.project_id FROM plan_steps s JOIN plans p ON p.id = s.plan_id
                     WHERE s.id = ?1",
                    [step_id],
                    |r| r.get(0),
                )
                .optional()?;
            match owner {
                None => {
                    return Err(MemoryError::NotFound {
                        kind: "plan step",
                        id: step_id.to_string(),
                    })
                }
                Some(owner) if owner != project_id => {
                    return Err(MemoryError::Invalid(format!(
                        "plan step {step_id} belongs to project {owner}, not {project_id}"
                    )))
                }
                Some(_) => {}
            }
        }
        let id = new_id();
        self.conn.execute(
            "INSERT INTO worker_runs (id, project_id, plan_step_id, agent, prompt, status, started_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 'running', ?6)",
            params![id, project_id, plan_step_id, agent, prompt, now()],
        )?;
        self.get_worker_run(&id)
    }

    pub fn finish_worker_run(
        &self,
        run_id: &str,
        status: &str,
        exit_code: Option<i64>,
        output_summary: Option<&str>,
    ) -> Result<WorkerRun> {
        let n = self.conn.execute(
            "UPDATE worker_runs SET status = ?1, exit_code = ?2, output_summary = ?3,
                    finished_at = ?4 WHERE id = ?5",
            params![status, exit_code, output_summary, now(), run_id],
        )?;
        if n == 0 {
            return Err(MemoryError::NotFound {
                kind: "worker run",
                id: run_id.to_string(),
            });
        }
        self.get_worker_run(run_id)
    }

    pub fn get_worker_run(&self, id: &str) -> Result<WorkerRun> {
        self.conn
            .query_row(
                &format!("SELECT {WORKER_RUN_COLS} FROM worker_runs WHERE id = ?1"),
                [id],
                worker_run_from_row,
            )
            .optional()?
            .ok_or_else(|| MemoryError::NotFound {
                kind: "worker run",
                id: id.to_string(),
            })
    }

    // -- graph links --------------------------------------------------------

    /// Record an explicit relation between two graph nodes. Duplicate links
    /// (same endpoints and relation) are ignored and the existing one returned.
    pub fn add_graph_link(
        &self,
        project_id: Option<&str>,
        from_node: &str,
        to_node: &str,
        relation: &str,
        note: Option<&str>,
    ) -> Result<GraphLink> {
        require_non_empty("from_node", from_node)?;
        require_non_empty("to_node", to_node)?;
        if !GRAPH_LINK_RELATIONS.contains(&relation) {
            return Err(MemoryError::Invalid(format!(
                "unknown relation {relation:?}; expected one of {GRAPH_LINK_RELATIONS:?}"
            )));
        }
        if from_node == to_node {
            return Err(MemoryError::Invalid("a node cannot link to itself".into()));
        }
        if let Some(pid) = project_id {
            self.get_project(pid)?;
        }
        self.conn.execute(
            "INSERT OR IGNORE INTO graph_links (id, project_id, from_node, to_node, relation, note,
                                                created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![new_id(), project_id, from_node, to_node, relation, note, now()],
        )?;
        Ok(self.conn.query_row(
            "SELECT id, project_id, from_node, to_node, relation, note, created_at
             FROM graph_links WHERE from_node = ?1 AND to_node = ?2 AND relation = ?3",
            params![from_node, to_node, relation],
            graph_link_from_row,
        )?)
    }

    pub fn list_graph_links(&self) -> Result<Vec<GraphLink>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, project_id, from_node, to_node, relation, note, created_at
             FROM graph_links ORDER BY from_node, to_node, relation",
        )?;
        let rows = stmt.query_map([], graph_link_from_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }
}

pub(crate) const PLAN_STEP_COLS: &str = "id, plan_id, position, title, status, assigned_agent, \
     updated_at, kind, instructions, expected_paths, routing_reason, result_summary, attempts";
pub(crate) const WORKER_RUN_COLS: &str = "id, project_id, plan_step_id, agent, prompt, status, \
     exit_code, output_summary, started_at, finished_at, workdir, command, stdout, stderr, \
     changed_files, duration_ms, routing_reason, attempt";

pub(crate) fn plan_step_from_row(r: &Row<'_>) -> rusqlite::Result<PlanStep> {
    let expected: Option<String> = r.get(9)?;
    Ok(PlanStep {
        id: r.get(0)?,
        plan_id: r.get(1)?,
        position: r.get(2)?,
        title: r.get(3)?,
        status: r.get(4)?,
        assigned_agent: r.get(5)?,
        updated_at: r.get(6)?,
        kind: r.get(7)?,
        instructions: r.get(8)?,
        expected_paths: expected
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default(),
        routing_reason: r.get(10)?,
        result_summary: r.get(11)?,
        attempts: r.get(12)?,
    })
}

pub(crate) fn worker_run_from_row(r: &Row<'_>) -> rusqlite::Result<WorkerRun> {
    let changed: Option<String> = r.get(14)?;
    Ok(WorkerRun {
        id: r.get(0)?,
        project_id: r.get(1)?,
        plan_step_id: r.get(2)?,
        agent: r.get(3)?,
        prompt: r.get(4)?,
        status: r.get(5)?,
        exit_code: r.get(6)?,
        output_summary: r.get(7)?,
        started_at: r.get(8)?,
        finished_at: r.get(9)?,
        workdir: r.get(10)?,
        command: r.get(11)?,
        stdout: r.get(12)?,
        stderr: r.get(13)?,
        changed_files: changed
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default(),
        duration_ms: r.get(15)?,
        routing_reason: r.get(16)?,
        attempt: r.get(17)?,
    })
}

const DECISION_COLS: &str =
    "id, project_id, session_id, title, conclusion, rationale, tradeoffs, source_ref, created_at";
const TERM_COLS: &str =
    "id, project_id, session_id, term, meaning, context, source_ref, created_at, updated_at";

fn project_from_row(r: &Row<'_>) -> rusqlite::Result<Project> {
    Ok(Project {
        id: r.get(0)?,
        name: r.get(1)?,
        root_path: r.get(2)?,
        description: r.get(3)?,
        created_at: r.get(4)?,
        updated_at: r.get(5)?,
    })
}

fn session_from_row(r: &Row<'_>) -> rusqlite::Result<Session> {
    Ok(Session {
        id: r.get(0)?,
        project_id: r.get(1)?,
        title: r.get(2)?,
        started_at: r.get(3)?,
        ended_at: r.get(4)?,
    })
}

fn message_from_row(r: &Row<'_>) -> rusqlite::Result<Message> {
    Ok(Message {
        id: r.get(0)?,
        project_id: r.get(1)?,
        session_id: r.get(2)?,
        role: r.get(3)?,
        kind: r.get(4)?,
        content: r.get(5)?,
        created_at: r.get(6)?,
    })
}

fn decision_from_row(r: &Row<'_>) -> rusqlite::Result<Decision> {
    Ok(Decision {
        id: r.get(0)?,
        project_id: r.get(1)?,
        session_id: r.get(2)?,
        title: r.get(3)?,
        conclusion: r.get(4)?,
        rationale: r.get(5)?,
        tradeoffs: r.get(6)?,
        source_ref: r.get(7)?,
        created_at: r.get(8)?,
    })
}

fn term_from_row(r: &Row<'_>) -> rusqlite::Result<GlossaryTerm> {
    Ok(GlossaryTerm {
        id: r.get(0)?,
        project_id: r.get(1)?,
        session_id: r.get(2)?,
        term: r.get(3)?,
        meaning: r.get(4)?,
        context: r.get(5)?,
        source_ref: r.get(6)?,
        created_at: r.get(7)?,
        updated_at: r.get(8)?,
    })
}

fn graph_link_from_row(r: &Row<'_>) -> rusqlite::Result<GraphLink> {
    Ok(GraphLink {
        id: r.get(0)?,
        project_id: r.get(1)?,
        from_node: r.get(2)?,
        to_node: r.get(3)?,
        relation: r.get(4)?,
        note: r.get(5)?,
        created_at: r.get(6)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store_with_project(name: &str) -> (MemoryStore, Project) {
        let store = MemoryStore::open_in_memory().unwrap();
        let p = store.upsert_project(name, None, None).unwrap();
        (store, p)
    }

    #[test]
    fn migration_sets_schema_version_and_is_idempotent() {
        let store = MemoryStore::open_in_memory().unwrap();
        assert_eq!(store.schema_version().unwrap(), schema::SCHEMA_VERSION);
        schema::migrate(store.conn()).unwrap();
        assert_eq!(store.schema_version().unwrap(), schema::SCHEMA_VERSION);
    }

    #[test]
    fn upsert_project_is_case_insensitive_and_keeps_id() {
        let (store, p) = store_with_project("Seguito");
        let again = store
            .upsert_project("seguito", Some("/tmp/seguito"), Some("desc"))
            .unwrap();
        assert_eq!(p.id, again.id);
        assert_eq!(again.root_path.as_deref(), Some("/tmp/seguito"));
        assert_eq!(store.list_projects().unwrap().len(), 1);
    }

    #[test]
    fn empty_names_are_rejected() {
        let store = MemoryStore::open_in_memory().unwrap();
        assert!(matches!(
            store.upsert_project("  ", None, None),
            Err(MemoryError::Invalid(_))
        ));
    }

    #[test]
    fn messages_keep_insertion_order_and_project_from_session() {
        let (store, p) = store_with_project("a");
        let s = store.start_session(&p.id, Some("s")).unwrap();
        for i in 0..5 {
            store.append_message(&s.id, "user", &format!("m{i}")).unwrap();
        }
        let msgs = store.list_messages(&s.id).unwrap();
        let contents: Vec<_> = msgs.iter().map(|m| m.content.as_str()).collect();
        assert_eq!(contents, ["m0", "m1", "m2", "m3", "m4"]);
        assert!(msgs.iter().all(|m| m.project_id == p.id));
    }

    #[test]
    fn decision_with_foreign_session_is_rejected() {
        let store = MemoryStore::open_in_memory().unwrap();
        let a = store.upsert_project("a", None, None).unwrap();
        let b = store.upsert_project("b", None, None).unwrap();
        let sb = store.start_session(&b.id, None).unwrap();
        let err = store
            .record_decision(NewDecision {
                project_id: a.id.clone(),
                session_id: Some(sb.id.clone()),
                title: "t".into(),
                conclusion: "c".into(),
                ..Default::default()
            })
            .unwrap_err();
        assert!(matches!(err, MemoryError::ProjectMismatch { .. }));
        assert!(store.list_decisions(&a.id).unwrap().is_empty());
    }

    #[test]
    fn upsert_term_updates_in_place_per_project() {
        let (store, p) = store_with_project("a");
        let t1 = store
            .upsert_term(NewTerm {
                project_id: p.id.clone(),
                term: "Togaki".into(),
                meaning: "old".into(),
                ..Default::default()
            })
            .unwrap();
        let t2 = store
            .upsert_term(NewTerm {
                project_id: p.id.clone(),
                term: "togaki".into(),
                meaning: "new".into(),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(t1.id, t2.id);
        assert_eq!(t2.meaning, "new");
        assert_eq!(t2.term, "Togaki");
        assert_eq!(store.list_terms(&p.id).unwrap().len(), 1);
    }

    #[test]
    fn plan_lifecycle_and_worker_runs() {
        let (store, p) = store_with_project("a");
        let plan = store
            .create_plan(&p.id, None, "build app", &["scaffold", "memory"])
            .unwrap();
        assert_eq!(plan.status, "draft");
        assert_eq!(plan.steps.len(), 2);
        assert_eq!(plan.steps[1].position, 2);
        let plan = store.set_plan_status(&plan.id, "approved").unwrap();
        assert_eq!(plan.status, "approved");
        let step = store
            .update_plan_step(&plan.steps[0].id, "running", Some("codex"))
            .unwrap();
        assert_eq!(step.assigned_agent.as_deref(), Some("codex"));
        let run = store
            .start_worker_run(&p.id, Some(&step.id), "codex", "do it")
            .unwrap();
        assert_eq!(run.status, "running");
        let run = store
            .finish_worker_run(&run.id, "succeeded", Some(0), Some("ok"))
            .unwrap();
        assert_eq!(run.exit_code, Some(0));
        assert!(run.finished_at.is_some());
        assert_eq!(store.list_plans(&p.id).unwrap().len(), 1);
    }

    #[test]
    fn worker_run_rejects_plan_step_of_other_project() {
        let store = MemoryStore::open_in_memory().unwrap();
        let a = store.upsert_project("a", None, None).unwrap();
        let b = store.upsert_project("b", None, None).unwrap();
        let plan = store.create_plan(&a.id, None, "g", &["s"]).unwrap();
        assert!(store
            .start_worker_run(&b.id, Some(&plan.steps[0].id), "claude", "x")
            .is_err());
    }

    #[test]
    fn graph_links_validate_relation_and_dedupe() {
        let (store, p) = store_with_project("a");
        let l1 = store
            .add_graph_link(Some(&p.id), "decision:1", "term:2", "references", None)
            .unwrap();
        let l2 = store
            .add_graph_link(Some(&p.id), "decision:1", "term:2", "references", Some("dup"))
            .unwrap();
        assert_eq!(l1.id, l2.id);
        assert!(store
            .add_graph_link(None, "a", "b", "likes", None)
            .is_err());
        assert!(store.add_graph_link(None, "a", "a", "references", None).is_err());
        assert_eq!(store.list_graph_links().unwrap().len(), 1);
    }

    #[test]
    fn ingest_message_extracts_and_tags_source() {
        let (store, p) = store_with_project("a");
        let s = store.start_session(&p.id, None).unwrap();
        let out = store
            .ingest_message(
                &s.id,
                "assistant",
                "決定: 永続化は SQLite を使う\n理由: 単一ファイルで配布が容易\n用語: 俯瞰エージェント = ユーザーとの唯一の対話窓口",
            )
            .unwrap();
        assert_eq!(out.decisions.len(), 1);
        assert_eq!(out.terms.len(), 1);
        let src = format!("message:{}", out.message.id);
        assert_eq!(out.decisions[0].source_ref.as_deref(), Some(src.as_str()));
        assert_eq!(out.terms[0].session_id.as_deref(), Some(s.id.as_str()));
    }
}

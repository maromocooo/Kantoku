//! Schema creation and migrations for the context store.

use rusqlite::Connection;

pub const SCHEMA_VERSION: i64 = 2;

const SCHEMA_V1: &str = r#"
CREATE TABLE IF NOT EXISTS projects (
    id          TEXT PRIMARY KEY,
    name        TEXT NOT NULL UNIQUE COLLATE NOCASE,
    root_path   TEXT,
    description TEXT,
    created_at  TEXT NOT NULL,
    updated_at  TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS sessions (
    id         TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    title      TEXT,
    started_at TEXT NOT NULL,
    ended_at   TEXT
);
CREATE INDEX IF NOT EXISTS idx_sessions_project ON sessions(project_id);

CREATE TABLE IF NOT EXISTS messages (
    seq        INTEGER PRIMARY KEY AUTOINCREMENT,
    id         TEXT NOT NULL UNIQUE,
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    role       TEXT NOT NULL,
    content    TEXT NOT NULL,
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_messages_session ON messages(session_id, seq);
CREATE INDEX IF NOT EXISTS idx_messages_project ON messages(project_id);

CREATE TABLE IF NOT EXISTS decisions (
    id         TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    session_id TEXT REFERENCES sessions(id) ON DELETE SET NULL,
    title      TEXT NOT NULL,
    conclusion TEXT NOT NULL,
    rationale  TEXT,
    tradeoffs  TEXT,
    source_ref TEXT,
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_decisions_project ON decisions(project_id);

CREATE TABLE IF NOT EXISTS glossary_terms (
    id         TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    session_id TEXT REFERENCES sessions(id) ON DELETE SET NULL,
    term       TEXT NOT NULL COLLATE NOCASE,
    meaning    TEXT NOT NULL,
    context    TEXT,
    source_ref TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (project_id, term)
);
CREATE INDEX IF NOT EXISTS idx_terms_project ON glossary_terms(project_id);

CREATE TABLE IF NOT EXISTS plans (
    id         TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    session_id TEXT REFERENCES sessions(id) ON DELETE SET NULL,
    goal       TEXT NOT NULL,
    status     TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_plans_project ON plans(project_id);

CREATE TABLE IF NOT EXISTS plan_steps (
    id             TEXT PRIMARY KEY,
    plan_id        TEXT NOT NULL REFERENCES plans(id) ON DELETE CASCADE,
    position       INTEGER NOT NULL,
    title          TEXT NOT NULL,
    status         TEXT NOT NULL,
    assigned_agent TEXT,
    updated_at     TEXT NOT NULL,
    UNIQUE (plan_id, position)
);

CREATE TABLE IF NOT EXISTS worker_runs (
    id             TEXT PRIMARY KEY,
    project_id     TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    plan_step_id   TEXT REFERENCES plan_steps(id) ON DELETE SET NULL,
    agent          TEXT NOT NULL,
    prompt         TEXT NOT NULL,
    status         TEXT NOT NULL,
    exit_code      INTEGER,
    output_summary TEXT,
    started_at     TEXT NOT NULL,
    finished_at    TEXT
);
CREATE INDEX IF NOT EXISTS idx_worker_runs_project ON worker_runs(project_id);

CREATE TABLE IF NOT EXISTS graph_links (
    id         TEXT PRIMARY KEY,
    project_id TEXT REFERENCES projects(id) ON DELETE CASCADE,
    from_node  TEXT NOT NULL,
    to_node    TEXT NOT NULL,
    relation   TEXT NOT NULL,
    note       TEXT,
    created_at TEXT NOT NULL,
    UNIQUE (from_node, to_node, relation)
);
"#;

/// Milestone 2: settings, orchestration detail on plans / steps / worker runs,
/// message kinds (so Q&A never leaks into the work context) and an
/// orchestration event log.
const SCHEMA_V2: &str = r#"
CREATE TABLE IF NOT EXISTS settings (
    key        TEXT PRIMARY KEY,
    value      TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

ALTER TABLE messages ADD COLUMN kind TEXT NOT NULL DEFAULT 'chat';

ALTER TABLE plans ADD COLUMN request TEXT;
ALTER TABLE plans ADD COLUMN summary TEXT;
ALTER TABLE plans ADD COLUMN approach TEXT;
ALTER TABLE plans ADD COLUMN details_json TEXT;

ALTER TABLE plan_steps ADD COLUMN kind TEXT;
ALTER TABLE plan_steps ADD COLUMN instructions TEXT;
ALTER TABLE plan_steps ADD COLUMN expected_paths TEXT;
ALTER TABLE plan_steps ADD COLUMN routing_reason TEXT;
ALTER TABLE plan_steps ADD COLUMN result_summary TEXT;
ALTER TABLE plan_steps ADD COLUMN attempts INTEGER NOT NULL DEFAULT 0;

ALTER TABLE worker_runs ADD COLUMN workdir TEXT;
ALTER TABLE worker_runs ADD COLUMN command TEXT;
ALTER TABLE worker_runs ADD COLUMN stdout TEXT;
ALTER TABLE worker_runs ADD COLUMN stderr TEXT;
ALTER TABLE worker_runs ADD COLUMN changed_files TEXT;
ALTER TABLE worker_runs ADD COLUMN duration_ms INTEGER;
ALTER TABLE worker_runs ADD COLUMN routing_reason TEXT;
ALTER TABLE worker_runs ADD COLUMN attempt INTEGER NOT NULL DEFAULT 1;
CREATE INDEX IF NOT EXISTS idx_worker_runs_step ON worker_runs(plan_step_id);

CREATE TABLE IF NOT EXISTS orchestration_events (
    seq        INTEGER PRIMARY KEY AUTOINCREMENT,
    id         TEXT NOT NULL UNIQUE,
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    plan_id    TEXT REFERENCES plans(id) ON DELETE CASCADE,
    step_id    TEXT,
    kind       TEXT NOT NULL,
    summary    TEXT NOT NULL,
    payload    TEXT,
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_events_plan ON orchestration_events(plan_id, seq);
"#;

pub fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;",
    )?;
    // WAL is unsupported for in-memory databases; ignore the returned mode.
    let _mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;

    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version < 1 {
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(SCHEMA_V1)?;
        tx.execute_batch("PRAGMA user_version = 1")?;
        tx.commit()?;
    }
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version < 2 {
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(SCHEMA_V2)?;
        tx.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION}"))?;
        tx.commit()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A milestone-1 database (schema v1) upgrades in place and keeps data.
    #[test]
    fn v1_database_upgrades_to_v2_without_data_loss() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA_V1).unwrap();
        conn.execute_batch(
            "PRAGMA user_version = 1;
             INSERT INTO projects VALUES ('p', 'old', NULL, NULL, 't', 't');
             INSERT INTO sessions VALUES ('s', 'p', NULL, 't', NULL);
             INSERT INTO messages (id, project_id, session_id, role, content, created_at)
                 VALUES ('m', 'p', 's', 'user', 'hello', 't');
             INSERT INTO plans VALUES ('pl', 'p', NULL, 'g', 'draft', 't', 't');",
        )
        .unwrap();
        migrate(&conn).unwrap();
        let v: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(v, SCHEMA_VERSION);
        let kind: String = conn
            .query_row("SELECT kind FROM messages WHERE id = 'm'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(kind, "chat");
        let request: Option<String> = conn
            .query_row("SELECT request FROM plans WHERE id = 'pl'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(request, None);
        migrate(&conn).unwrap(); // idempotent
    }
}

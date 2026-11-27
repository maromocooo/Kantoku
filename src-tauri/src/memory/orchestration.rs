//! Store APIs used by the orchestrator: settings, detailed plans, worker run
//! results and the orchestration event log.

use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

use super::{
    new_id, now, plan_step_from_row, require_non_empty, worker_run_from_row, MemoryError,
    MemoryStore, Plan, PlanStep, Result, WorkerRun, PLAN_STEP_COLS, WORKER_RUN_COLS,
};

/// Allowed values of `messages.kind`.
pub const MESSAGE_KINDS: &[&str] = &["chat", "qa", "clarification", "plan", "progress", "course_correction", "report"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileChange {
    Added,
    Modified,
    Deleted,
}

/// A file a worker run added, modified or deleted (relative to its workdir).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ChangedFile {
    pub path: String,
    pub change: FileChange,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewPlanStep {
    pub title: String,
    pub kind: Option<String>,
    pub instructions: Option<String>,
    pub expected_paths: Vec<String>,
    pub assigned_agent: Option<String>,
    pub routing_reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewPlan {
    pub project_id: String,
    pub session_id: Option<String>,
    pub goal: String,
    pub status: String,
    pub request: Option<String>,
    pub summary: Option<String>,
    pub approach: Option<String>,
    pub details_json: Option<String>,
    pub steps: Vec<NewPlanStep>,
}

/// Partial update of a plan step; `None` fields are left unchanged.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StepUpdate {
    pub status: Option<String>,
    pub assigned_agent: Option<String>,
    pub routing_reason: Option<String>,
    pub result_summary: Option<String>,
    pub attempts: Option<i64>,
    pub instructions: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewWorkerRun {
    pub project_id: String,
    pub plan_step_id: Option<String>,
    pub agent: String,
    pub prompt: String,
    pub workdir: Option<String>,
    pub routing_reason: Option<String>,
    pub attempt: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkerRunCompletion {
    pub status: String,
    pub exit_code: Option<i64>,
    pub output_summary: Option<String>,
    pub command: Option<String>,
    pub stdout: Option<String>,
    pub stderr: Option<String>,
    pub changed_files: Vec<ChangedFile>,
    pub duration_ms: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewEvent {
    pub project_id: String,
    pub plan_id: Option<String>,
    pub step_id: Option<String>,
    pub kind: String,
    pub summary: String,
    pub payload: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventRecord {
    pub id: String,
    pub project_id: String,
    pub plan_id: Option<String>,
    pub step_id: Option<String>,
    pub kind: String,
    pub summary: String,
    pub payload: Option<String>,
    pub created_at: String,
}

/// Keep stored process output bounded (the tail is what matters).
fn clip(s: Option<String>, max: usize) -> Option<String> {
    s.map(|s| {
        if s.len() <= max {
            return s;
        }
        let mut start = s.len() - max;
        while !s.is_char_boundary(start) {
            start += 1;
        }
        format!("…(truncated)…\n{}", &s[start..])
    })
}

const MAX_STORED_OUTPUT: usize = 64 * 1024;

impl MemoryStore {
    // -- settings -----------------------------------------------------------

    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn()
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| r.get(0))
            .optional()?)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        require_non_empty("setting key", key)?;
        self.conn().execute(
            "INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            params![key, value, now()],
        )?;
        Ok(())
    }

    pub fn delete_setting(&self, key: &str) -> Result<()> {
        self.conn().execute("DELETE FROM settings WHERE key = ?1", [key])?;
        Ok(())
    }

    // -- detailed plans -----------------------------------------------------

    pub fn create_detailed_plan(&self, input: NewPlan) -> Result<Plan> {
        require_non_empty("plan goal", &input.goal)?;
        require_non_empty("plan status", &input.status)?;
        self.check_session_project(&input.project_id, input.session_id.as_deref())?;
        let id = new_id();
        let ts = now();
        let tx = self.conn().unchecked_transaction()?;
        tx.execute(
            "INSERT INTO plans (id, project_id, session_id, goal, status, created_at, updated_at,
                                request, summary, approach, details_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7, ?8, ?9, ?10)",
            params![
                id,
                input.project_id,
                input.session_id,
                input.goal,
                input.status,
                ts,
                input.request,
                input.summary,
                input.approach,
                input.details_json
            ],
        )?;
        for (i, step) in input.steps.iter().enumerate() {
            insert_step(&tx, &id, i as i64 + 1, step, &ts)?;
        }
        tx.commit()?;
        self.get_plan(&id)
    }

    /// Append a step at the end of a plan (e.g. a verification fix-up).
    pub fn append_plan_step(&self, plan_id: &str, step: NewPlanStep) -> Result<PlanStep> {
        let plan = self.get_plan(plan_id)?;
        let position = plan.steps.iter().map(|s| s.position).max().unwrap_or(0) + 1;
        let id = insert_step(self.conn(), plan_id, position, &step, &now())?;
        self.get_plan_step(&id)
    }

    pub fn set_plan_details(&self, plan_id: &str, details_json: &str) -> Result<()> {
        let n = self.conn().execute(
            "UPDATE plans SET details_json = ?1, updated_at = ?2 WHERE id = ?3",
            params![details_json, now(), plan_id],
        )?;
        if n == 0 {
            return Err(MemoryError::NotFound {
                kind: "plan",
                id: plan_id.to_string(),
            });
        }
        Ok(())
    }

    pub fn get_plan_step(&self, step_id: &str) -> Result<PlanStep> {
        self.conn()
            .query_row(
                &format!("SELECT {PLAN_STEP_COLS} FROM plan_steps WHERE id = ?1"),
                [step_id],
                plan_step_from_row,
            )
            .optional()?
            .ok_or_else(|| MemoryError::NotFound {
                kind: "plan step",
                id: step_id.to_string(),
            })
    }

    pub fn update_step(&self, step_id: &str, u: StepUpdate) -> Result<PlanStep> {
        let n = self.conn().execute(
            "UPDATE plan_steps SET
                status = COALESCE(?1, status),
                assigned_agent = COALESCE(?2, assigned_agent),
                routing_reason = COALESCE(?3, routing_reason),
                result_summary = COALESCE(?4, result_summary),
                attempts = COALESCE(?5, attempts),
                instructions = COALESCE(?6, instructions),
                updated_at = ?7
             WHERE id = ?8",
            params![
                u.status,
                u.assigned_agent,
                u.routing_reason,
                u.result_summary,
                u.attempts,
                u.instructions,
                now(),
                step_id
            ],
        )?;
        if n == 0 {
            return Err(MemoryError::NotFound {
                kind: "plan step",
                id: step_id.to_string(),
            });
        }
        self.get_plan_step(step_id)
    }

    /// Most recently created plan of a project, if any.
    pub fn latest_plan(&self, project_id: &str) -> Result<Option<Plan>> {
        let id: Option<String> = self
            .conn()
            .query_row(
                "SELECT id FROM plans WHERE project_id = ?1 ORDER BY created_at DESC, rowid DESC LIMIT 1",
                [project_id],
                |r| r.get(0),
            )
            .optional()?;
        id.map(|id| self.get_plan(&id)).transpose()
    }

    // -- worker runs --------------------------------------------------------

    /// Insert a `running` worker run with its workdir, routing reason and attempt.
    pub fn start_worker_run_detailed(&self, n: NewWorkerRun) -> Result<WorkerRun> {
        let run = self.start_worker_run(&n.project_id, n.plan_step_id.as_deref(), &n.agent, &n.prompt)?;
        self.conn().execute(
            "UPDATE worker_runs SET workdir = ?1, routing_reason = ?2, attempt = ?3 WHERE id = ?4",
            params![n.workdir, n.routing_reason, n.attempt, run.id],
        )?;
        self.get_worker_run(&run.id)
    }

    pub fn complete_worker_run(&self, run_id: &str, c: WorkerRunCompletion) -> Result<WorkerRun> {
        let changed = serde_json::to_string(&c.changed_files)
            .map_err(|e| MemoryError::Invalid(e.to_string()))?;
        let n = self.conn().execute(
            "UPDATE worker_runs SET status = ?1, exit_code = ?2, output_summary = ?3,
                    command = ?4, stdout = ?5, stderr = ?6, changed_files = ?7,
                    duration_ms = ?8, finished_at = ?9
             WHERE id = ?10",
            params![
                c.status,
                c.exit_code,
                c.output_summary,
                c.command,
                clip(c.stdout, MAX_STORED_OUTPUT),
                clip(c.stderr, MAX_STORED_OUTPUT),
                changed,
                c.duration_ms,
                now(),
                run_id
            ],
        )?;
        if n == 0 {
            return Err(MemoryError::NotFound {
                kind: "worker run",
                id: run_id.to_string(),
            });
        }
        self.get_worker_run(run_id)
    }

    /// Worker runs of a project (optionally one plan), oldest first.
    pub fn list_worker_runs(&self, project_id: &str, plan_id: Option<&str>) -> Result<Vec<WorkerRun>> {
        let cols = WORKER_RUN_COLS
            .split(", ")
            .map(|c| format!("w.{}", c.trim()))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = match plan_id {
            Some(_) => format!(
                "SELECT {cols} FROM worker_runs w JOIN plan_steps s ON s.id = w.plan_step_id
                 WHERE w.project_id = ?1 AND s.plan_id = ?2 ORDER BY w.started_at, w.rowid"
            ),
            None => format!(
                "SELECT {cols} FROM worker_runs w WHERE w.project_id = ?1 ORDER BY w.started_at, w.rowid"
            ),
        };
        let mut stmt = self.conn().prepare(&sql)?;
        let rows = match plan_id {
            Some(pid) => stmt.query_map(params![project_id, pid], worker_run_from_row)?,
            None => stmt.query_map(params![project_id], worker_run_from_row)?,
        };
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    // -- events -------------------------------------------------------------

    pub fn append_event(&self, e: NewEvent) -> Result<EventRecord> {
        require_non_empty("event kind", &e.kind)?;
        let id = new_id();
        self.conn().execute(
            "INSERT INTO orchestration_events (id, project_id, plan_id, step_id, kind, summary,
                                               payload, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![id, e.project_id, e.plan_id, e.step_id, e.kind, e.summary, e.payload, now()],
        )?;
        Ok(self.conn().query_row(
            "SELECT id, project_id, plan_id, step_id, kind, summary, payload, created_at
             FROM orchestration_events WHERE id = ?1",
            [id],
            event_from_row,
        )?)
    }

    pub fn list_events(&self, plan_id: &str) -> Result<Vec<EventRecord>> {
        let mut stmt = self.conn().prepare(
            "SELECT id, project_id, plan_id, step_id, kind, summary, payload, created_at
             FROM orchestration_events WHERE plan_id = ?1 ORDER BY seq",
        )?;
        let rows = stmt.query_map([plan_id], event_from_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }
}

fn insert_step(
    conn: &rusqlite::Connection,
    plan_id: &str,
    position: i64,
    step: &NewPlanStep,
    ts: &str,
) -> Result<String> {
    require_non_empty("plan step title", &step.title)?;
    let id = new_id();
    let expected = serde_json::to_string(&step.expected_paths)
        .map_err(|e| MemoryError::Invalid(e.to_string()))?;
    conn.execute(
        "INSERT INTO plan_steps (id, plan_id, position, title, status, assigned_agent, updated_at,
                                 kind, instructions, expected_paths, routing_reason, attempts)
         VALUES (?1, ?2, ?3, ?4, 'pending', ?5, ?6, ?7, ?8, ?9, ?10, 0)",
        params![
            id,
            plan_id,
            position,
            step.title,
            step.assigned_agent,
            ts,
            step.kind,
            step.instructions,
            expected,
            step.routing_reason
        ],
    )?;
    Ok(id)
}

fn event_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<EventRecord> {
    Ok(EventRecord {
        id: r.get(0)?,
        project_id: r.get(1)?,
        plan_id: r.get(2)?,
        step_id: r.get(3)?,
        kind: r.get(4)?,
        summary: r.get(5)?,
        payload: r.get(6)?,
        created_at: r.get(7)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_and_overwrite() {
        let store = MemoryStore::open_in_memory().unwrap();
        assert_eq!(store.get_setting("k").unwrap(), None);
        store.set_setting("k", "1").unwrap();
        store.set_setting("k", "2").unwrap();
        assert_eq!(store.get_setting("k").unwrap().as_deref(), Some("2"));
        store.delete_setting("k").unwrap();
        assert_eq!(store.get_setting("k").unwrap(), None);
    }

    #[test]
    fn detailed_plan_steps_and_worker_runs_round_trip() {
        let store = MemoryStore::open_in_memory().unwrap();
        let p = store.upsert_project("p", None, None).unwrap();
        let plan = store
            .create_detailed_plan(NewPlan {
                project_id: p.id.clone(),
                goal: "g".into(),
                status: "planning".into(),
                request: Some("r".into()),
                steps: vec![NewPlanStep {
                    title: "s1".into(),
                    kind: Some("implement".into()),
                    expected_paths: vec!["src/**".into()],
                    assigned_agent: Some("claude".into()),
                    ..Default::default()
                }],
                ..Default::default()
            })
            .unwrap();
        assert_eq!(plan.request.as_deref(), Some("r"));
        assert_eq!(plan.steps[0].expected_paths, vec!["src/**"]);
        let extra = store
            .append_plan_step(&plan.id, NewPlanStep { title: "fix".into(), ..Default::default() })
            .unwrap();
        assert_eq!(extra.position, 2);

        let run = store
            .start_worker_run_detailed(NewWorkerRun {
                project_id: p.id.clone(),
                plan_step_id: Some(plan.steps[0].id.clone()),
                agent: "claude".into(),
                prompt: "x".into(),
                workdir: Some("/w".into()),
                routing_reason: Some("why".into()),
                attempt: 1,
            })
            .unwrap();
        let run = store
            .complete_worker_run(
                &run.id,
                WorkerRunCompletion {
                    status: "succeeded".into(),
                    exit_code: Some(0),
                    changed_files: vec![ChangedFile { path: "a".into(), change: FileChange::Added }],
                    duration_ms: Some(5),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(run.changed_files.len(), 1);
        assert_eq!(run.routing_reason.as_deref(), Some("why"));
        assert_eq!(store.list_worker_runs(&p.id, Some(&plan.id)).unwrap().len(), 1);
        assert_eq!(store.list_worker_runs(&p.id, None).unwrap().len(), 1);
    }

    #[test]
    fn clip_keeps_tail_on_char_boundary() {
        let s = "あいうえお".repeat(10);
        let c = clip(Some(s), 7).unwrap();
        assert!(c.ends_with('お'));
    }
}

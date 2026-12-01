//! Headless entry points used as launch-verification commands, e.g.
//!
//! ```text
//! kantoku-app --headless-chat --project demo --root /path/to/repo "挨拶 CLI が欲しい"
//! ```
//!
//! sends one message to the overseer through the same [`AppState`] used by
//! the IPC layer and prints the stored user message and the overseer's reply
//! as JSON. `--provider deterministic` (the default here) needs no CLI login.

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::json;

use crate::app_state::AppState;
use crate::memory::MemoryStore;
use crate::orchestrator::NullSink;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct HeadlessArgs {
    pub project: String,
    pub root: Option<String>,
    pub db: Option<PathBuf>,
    pub provider: String,
    pub message: String,
}

pub fn parse_args(args: &[String]) -> Result<Option<HeadlessArgs>, String> {
    if !args.iter().any(|a| a == "--headless-chat") {
        return Ok(None);
    }
    let mut out = HeadlessArgs {
        project: "kantoku-headless".into(),
        provider: "deterministic".into(),
        ..Default::default()
    };
    let mut it = args.iter().skip(1);
    let mut rest = Vec::new();
    while let Some(a) = it.next() {
        let mut value = |name: &str| it.next().cloned().ok_or(format!("{name} requires a value"));
        match a.as_str() {
            "--headless-chat" => {}
            "--project" => out.project = value("--project")?,
            "--root" => out.root = Some(value("--root")?),
            "--db" => out.db = Some(PathBuf::from(value("--db")?)),
            "--provider" => out.provider = value("--provider")?,
            other => rest.push(other.to_string()),
        }
    }
    out.message = rest.join(" ");
    if out.message.trim().is_empty() {
        return Err("usage: kantoku-app --headless-chat [--project NAME] [--root DIR] [--db PATH] [--provider deterministic|cli|anthropic_api|openai_api] <message>".into());
    }
    Ok(Some(out))
}

/// Returns `Some(exit code)` when the arguments requested headless mode.
pub fn run_from_args(args: &[String]) -> Option<i32> {
    let parsed = match parse_args(args) {
        Ok(None) => return None,
        Ok(Some(p)) => p,
        Err(e) => {
            eprintln!("{e}");
            return Some(2);
        }
    };
    match run(&parsed) {
        Ok(json) => {
            println!("{json}");
            Some(0)
        }
        Err(e) => {
            eprintln!("kantoku headless error: {e}");
            Some(1)
        }
    }
}

pub fn run(a: &HeadlessArgs) -> Result<String, String> {
    let tmp;
    let db = match &a.db {
        Some(p) => p.clone(),
        None => {
            tmp = std::env::temp_dir().join(format!("kantoku-headless-{}", std::process::id()));
            tmp.join("kantoku.db")
        }
    };
    let store = MemoryStore::open(&db).map_err(|e| e.to_string())?;
    let state_dir = db.parent().map(|p| p.join("state")).unwrap_or_else(|| PathBuf::from("state"));
    let state = AppState::new(store, state_dir);
    state.update_settings(&json!({"brain": {"provider": a.provider}}))?;
    let project = state.create_project(&a.project, a.root.as_deref(), None)?;
    let resp = state.send_message(&project.id, None, &a.message, Arc::new(NullSink))?;
    let out = json!({
        "project": project.name,
        "session_id": resp.session_id,
        "intent": resp.intent,
        "sent": resp.user_message.content,
        "reply": resp.reply.content,
        "reply_kind": resp.reply.kind,
        "plan_status": resp.plan.as_ref().map(|p| p.status.clone()),
        "plan_steps": resp.plan.as_ref().map(|p| p.steps.iter().map(|s| json!({"title": s.title, "agent": s.assigned_agent})).collect::<Vec<_>>()),
    });
    serde_json::to_string_pretty(&out).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn parses_headless_flags() {
        assert_eq!(parse_args(&s(&["kantoku"])).unwrap(), None);
        let a = parse_args(&s(&["kantoku", "--headless-chat", "--project", "p", "こんにちは"]))
            .unwrap()
            .unwrap();
        assert_eq!(a.project, "p");
        assert_eq!(a.message, "こんにちは");
        assert_eq!(a.provider, "deterministic");
        assert!(parse_args(&s(&["kantoku", "--headless-chat"])).is_err());
    }

    #[test]
    fn headless_chat_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let out = run(&HeadlessArgs {
            project: "demo".into(),
            root: None,
            db: Some(dir.path().join("k.db")),
            provider: "deterministic".into(),
            message: "挨拶 CLI が欲しい".into(),
        })
        .unwrap();
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["intent"], "dev_request");
        assert_eq!(v["plan_status"], "planning");
        assert!(v["reply"].as_str().unwrap().contains("プラン"));
    }
}

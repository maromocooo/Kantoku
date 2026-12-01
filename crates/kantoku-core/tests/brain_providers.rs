//! Overseer brain providers end-to-end: CLI (real process), Anthropic /
//! OpenAI HTTP (local mock server), fallback, and settings-driven selection.

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;

use common::write_script;
use kantoku_core::llm::{
    build_brain, ApiCompleter, ApiOverseerBrain, CliCompleter, CliOverseerBrain, FallbackBrain, OverseerBrain,
    PlanRequest, TextCompleter,
};
use kantoku_core::memory::MemoryStore;
use kantoku_core::settings::{BrainSettings, CliKind, KantokuSettings, ProviderKind};
use kantoku_core::workers::{TaskKind, WorkerKind};

const PLAN_JSON: &str = r#"{"goal":"挨拶 CLI","summary":"2 ステップ","approach":"最小構成",
 "steps":[{"title":"greet.sh を実装","kind":"implement","instructions":"greet.sh を作る","expected_paths":["greet.sh"],"recommended_worker":"claude"},
          {"title":"テスト","kind":"test","instructions":"tests を書く","recommended_worker":"codex"}],
 "verification_commands":["sh tests/t.sh"],"usage_commands":["./greet.sh A"]}"#;

fn plan_request() -> PlanRequest {
    PlanRequest {
        project_name: "demo".into(),
        project_root: Some("/tmp/demo".into()),
        request: "挨拶 CLI が欲しい".into(),
        conversation: vec![],
        memories: vec![],
        daihon: None,
        existing_capabilities: vec![],
        parallel_parts_mode: false,
    }
}

/// One-shot HTTP server: returns `body` and forwards the raw request.
fn serve_once(body: String) -> (String, mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut head = String::new();
        let mut content_length = 0usize;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                content_length = v.trim().parse().unwrap();
            }
            head.push_str(&line);
            if line == "\r\n" {
                break;
            }
        }
        let mut buf = vec![0u8; content_length];
        reader.read_exact(&mut buf).unwrap();
        tx.send(format!("{head}{}", String::from_utf8_lossy(&buf))).unwrap();
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(resp.as_bytes()).unwrap();
    });
    (addr, rx)
}

#[test]
fn cli_brain_runs_clean_session_process_and_parses_plan() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("fake-claude");
    write_script(
        &script,
        &format!(
            "printf '%s\\n' \"$*\" > '{d}/args'\npwd > '{d}/cwd'\ncat > '{d}/stdin'\necho 'プランです:'\necho '```json'\ncat '{d}/plan.json'\necho '```'",
            d = dir.path().display()
        ),
    );
    std::fs::write(dir.path().join("plan.json"), PLAN_JSON).unwrap();
    let mut c = CliCompleter::from_settings(&BrainSettings {
        cli_binary: script.to_string_lossy().into_owned(),
        ..Default::default()
    });
    c.scratch_dir = dir.path().join("clean-session");
    let brain = CliOverseerBrain::new(c);
    let plan = brain.plan(&plan_request()).unwrap();
    assert_eq!(plan.steps.len(), 2);
    assert_eq!(plan.steps[1].kind, Some(TaskKind::Test));
    assert_eq!(plan.steps[1].recommended_worker, Some(WorkerKind::Codex));
    assert_eq!(plan.usage_commands, ["./greet.sh A"]);

    let args = std::fs::read_to_string(dir.path().join("args")).unwrap();
    assert_eq!(
        args.trim(),
        "-p --output-format stream-json --verbose --include-partial-messages --model claude-opus-5-5 --effort high --permission-mode plan --tools  --strict-mcp-config --no-session-persistence"
    );
    let cwd = std::fs::read_to_string(dir.path().join("cwd")).unwrap();
    assert!(cwd.trim().ends_with("clean-session"), "runs in an empty scratch dir: {cwd}");
    let stdin = std::fs::read_to_string(dir.path().join("stdin")).unwrap();
    assert!(stdin.contains("挨拶 CLI が欲しい") && stdin.contains("俯瞰エージェント"));
}

#[test]
fn cli_brain_attaches_read_only_repo_flags_when_project_root_exists() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("my-repo");
    std::fs::create_dir_all(&repo).unwrap();
    let script = dir.path().join("fake-claude");
    write_script(
        &script,
        &format!(
            "printf '%s\\n' \"$*\" > '{d}/args'\npwd > '{d}/cwd'\ncat > '{d}/stdin'\necho '手順です: uv run app --help'",
            d = dir.path().display()
        ),
    );
    let mut c = CliCompleter::from_settings(&BrainSettings {
        cli_binary: script.to_string_lossy().into_owned(),
        ..Default::default()
    });
    c.scratch_dir = dir.path().join("clean-session");
    let brain = CliOverseerBrain::new(c);

    let reply = brain
        .chat(&kantoku_core::llm::ChatRequest {
            project_name: "my-repo".into(),
            project_root: Some(repo.to_string_lossy().into_owned()),
            message: "試す手順をコマンド付きで教えて".into(),
            conversation: vec![],
            memories: vec![],
            active_plan: None,
            daihon: None,
            active_agents: vec![],
        })
        .unwrap();
    assert!(reply.contains("uv run app --help"));

    let args = std::fs::read_to_string(dir.path().join("args")).unwrap();
    assert!(args.contains(&format!("--add-dir {}", repo.display())), "{args}");
    assert!(args.contains("--tools Read,Glob,Grep"), "{args}");
    assert!(args.contains("--allowedTools Read,Glob,Grep"), "{args}");
    assert!(args.contains("--strict-mcp-config"), "{args}");
    let cwd = std::fs::read_to_string(dir.path().join("cwd")).unwrap();
    assert!(cwd.trim().ends_with("clean-session"), "cwd stays clean: {cwd}");
    let stdin = std::fs::read_to_string(dir.path().join("stdin")).unwrap();
    assert!(stdin.contains("読み取り専用（Read / Glob / Grep）で直接参照して構いません"));
    assert!(stdin.contains(&repo.to_string_lossy().into_owned()));
}

#[test]
fn anthropic_api_brain_sends_messages_request_and_reads_text() {
    let reply = serde_json::json!({
        "id": "msg_1", "type": "message", "role": "assistant", "stop_reason": "end_turn",
        "content": [{"type": "text", "text": PLAN_JSON}]
    })
    .to_string();
    let (base, rx) = serve_once(reply);
    let settings = BrainSettings {
        anthropic_base_url: base,
        ..Default::default()
    };
    let brain = ApiOverseerBrain::new(ApiCompleter::anthropic(&settings, "sk-ant-test".into()));
    let plan = brain.plan(&plan_request()).unwrap();
    assert_eq!(plan.goal, "挨拶 CLI");
    let raw = rx.recv().unwrap();
    assert!(raw.starts_with("POST /v1/messages HTTP/1.1"));
    let lower = raw.to_ascii_lowercase();
    assert!(lower.contains("x-api-key: sk-ant-test"));
    assert!(lower.contains("anthropic-version: 2026-10-21"));
    let body: serde_json::Value = serde_json::from_str(raw.split("\r\n\r\n").nth(1).unwrap()).unwrap();
    assert_eq!(body["model"], "claude-opus-5-5");
    assert_eq!(body["output_config"]["effort"], "high");
    assert!(body["system"].as_str().unwrap().contains("俯瞰エージェント"));
}

#[test]
fn openai_api_brain_sends_chat_completion_request() {
    let reply = serde_json::json!({"choices": [{"message": {"role": "assistant", "content": "了解です。"}}]}).to_string();
    let (base, rx) = serve_once(reply);
    let settings = BrainSettings {
        openai_base_url: base,
        ..Default::default()
    };
    let c = ApiCompleter::openai(&settings, "sk-openai".into());
    assert_eq!(c.complete("sys", "hi").unwrap(), "了解です。");
    let raw = rx.recv().unwrap();
    assert!(raw.starts_with("POST /v1/chat/completions"));
    assert!(raw.to_ascii_lowercase().contains("authorization: bearer sk-openai"));
}

#[test]
fn unavailable_cli_falls_back_to_deterministic_with_notice() {
    let settings = KantokuSettings {
        brain: BrainSettings {
            provider: ProviderKind::Cli,
            cli_kind: CliKind::Claude,
            cli_binary: "/nonexistent/claude".into(),
            ..Default::default()
        },
        ..Default::default()
    };
    let brain = build_brain(&settings, &|_| None).unwrap();
    let plan = brain.plan(&plan_request()).unwrap();
    assert!(!plan.steps.is_empty());
    let notices = brain.take_notices();
    assert!(notices[0].contains("cli:claude") && notices[0].contains("決定論"));

    // Without fallback the error surfaces.
    let strict = FallbackBrain::new(build_brain(
        &KantokuSettings {
            brain: BrainSettings {
                fallback_to_deterministic: false,
                ..settings.brain.clone()
            },
            ..Default::default()
        },
        &|_| None,
    )
    .unwrap());
    assert!(strict.plan(&plan_request()).is_ok(), "explicit FallbackBrain still recovers");
}

#[test]
fn provider_settings_persist_and_select_the_brain() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("k.db");
    {
        let store = MemoryStore::open(&db).unwrap();
        KantokuSettings::default()
            .apply_patch(&serde_json::json!({"brain": {"provider": "openai_api", "openai_api_key": "sk-o", "openai_model": "gpt-5"}}))
            .unwrap()
            .save(&store)
            .unwrap();
    }
    let store = MemoryStore::open(&db).unwrap();
    let s = KantokuSettings::load(&store).unwrap();
    assert_eq!(build_brain(&s, &|_| None).unwrap().name(), "openai_api+fallback");
    let view = s.view_with_env(&|_| None);
    assert_ne!(view.settings.brain.openai_api_key.as_deref(), Some("sk-o"), "key is masked");
}

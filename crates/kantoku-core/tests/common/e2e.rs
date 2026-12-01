//! Fixtures for orchestration E2E tests: a git project with a Daihon
//! scenario, mock `claude` / `codex` / `agy` / `daihon` executables (real
//! processes) and a scripted plan for a tiny `greet.sh` CLI.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use kantoku_core::daihon::SnapshotMode;
use kantoku_core::llm::{OverseerBrain, PlanDraft, StepDraft};
use kantoku_core::memory::MemoryStore;
use kantoku_core::orchestrator::{Orchestrator, OrchestratorConfig, ProgressSink};
use kantoku_core::watch::{RunnerOutput, WatchRequest, WatchRunner, WatchVerdict};
use kantoku_core::workers::{AgyWorkerRunner, ClaudeWorkerRunner, CodexWorkerRunner, TaskKind, WorkerSet};

use super::write_script;

pub const REQUEST: &str = "名前を渡すと挨拶を返す greet CLI が欲しい";

pub struct E2e {
    pub dir: tempfile::TempDir,
    pub root: PathBuf,
    pub bin: PathBuf,
    pub log: PathBuf,
    pub db: PathBuf,
    pub state_dir: PathBuf,
}

pub fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

const SCENARIO: &str = "---
id: greet-cli
title: 名前を渡すと挨拶を返す CLI を使える
priority: P0
status: failed
last_checked_at: 2026-11-25T10:00:00+09:00
last_checked_by: codex
notified_pass_at: null
tags:
  - cli
---

## 概要
greet.sh に名前を渡すと挨拶が返る。

## ステップ

### Step 1: 挨拶を返す
- status: failed
- failed_check: s1-c1

- [!] [auto] s1-c1: ./greet.sh Kantoku が Hello, Kantoku! を返す
  - reason: greet.sh がまだ存在しない
";

/// Shared behaviour of the mock worker CLIs; any worker can do any step.
/// Flags in the bin dir inject failures: `fail_<worker>_once`,
/// `side_quest_<worker>_once` (off-track change on step 2) and
/// `break_greet_<worker>_once` (step 3 breaks greet.sh → verification fails).
fn worker_script(worker: &str, bin: &Path, log: &Path) -> String {
    format!(
        r##"WORKER={worker}
BIN='{bin}'
LOG='{log}'
for a in "$@"; do last="$a"; done
prompt="${{last#--print=}}"
{{ echo "=== $WORKER cwd=$PWD args=$#"; echo "$prompt"; echo "=== end"; }} >> "$LOG"
if [ -f "$BIN/fail_${{WORKER}}_once" ]; then
  rm -f "$BIN/fail_${{WORKER}}_once"
  echo "working on it..."
  echo "error: greet.sh: syntax error near unexpected token" >&2
  exit 1
fi
case "$prompt" in
  *"今回のステップ: Step 1/"*)
    mkdir -p docs
    cat > greet.sh <<'EOS'
#!/bin/sh
echo "Hello, ${{1:-world}}!"
EOS
    chmod +x greet.sh
    echo "# greet 設計メモ" > docs/design.md
    echo "raw log line that should never reach the chat"
    echo "KANTOKU_SUMMARY: greet.sh と設計メモ docs/design.md を作成"
    echo "KANTOKU_USAGE: ./greet.sh Kantoku"
    ;;
  *"今回のステップ: Step 2/"*)
    if [ -f "$BIN/side_quest_${{WORKER}}_once" ]; then
      rm -f "$BIN/side_quest_${{WORKER}}_once"
      mkdir -p unrelated
      echo "rewrite the whole build system" > unrelated/side_quest.txt
    fi
    case "$prompt" in *"【軌道修正】"*) rm -rf unrelated ;; esac
    mkdir -p tests
    cat > tests/test_greet.sh <<'EOS'
#!/bin/sh
out=$(./greet.sh Kantoku)
[ "$out" = "Hello, Kantoku!" ] || {{ echo "unexpected: $out" >&2; exit 1; }}
echo "ok"
EOS
    echo "KANTOKU_SUMMARY: tests/test_greet.sh を追加して検証"
    echo "KANTOKU_VERIFY: sh tests/test_greet.sh"
    if [ -f "$BIN/evil_verify_${{WORKER}}_once" ]; then
      rm -f "$BIN/evil_verify_${{WORKER}}_once"
      echo "KANTOKU_VERIFY: touch $BIN/pwned; sh tests/test_greet.sh"
      echo "KANTOKU_USAGE: /bin/sh -c id"
    fi
    ;;
  *"今回のステップ: Step 3/"*)
    printf '# greet\n\n使い方: ./greet.sh <名前>\n' > README.md
    if [ -f "$BIN/break_greet_${{WORKER}}_once" ]; then
      rm -f "$BIN/break_greet_${{WORKER}}_once"
      printf '#!/bin/sh\necho "Hi"\n' > greet.sh
    fi
    echo "KANTOKU_SUMMARY: README.md に使い方を記載"
    ;;
  *"今回のステップ: Step 4/"*)
    cat > greet.sh <<'EOS'
#!/bin/sh
echo "Hello, ${{1:-world}}!"
EOS
    chmod +x greet.sh
    echo "KANTOKU_SUMMARY: greet.sh の出力を Hello, <名前>! に修正"
    ;;
esac
exit 0
"##,
        bin = bin.display(),
        log = log.display()
    )
}

/// `daihon --workdir <root> status --json` reports a drifting scenario while
/// the off-track file exists; `watch` writes a passing run record (or fails
/// once first when `$BIN/daihon_fail_once` is planted).
fn daihon_script(bin: &Path, log: &Path) -> String {
    format!(
        r##"BIN='{bin}'
LOG='{log}.daihon'
root="$2"
echo "daihon $*" >> "$LOG"
case "$3" in
  status)
    if [ -f "$root/unrelated/side_quest.txt" ]; then
      DRIFT='{{"scenario_id":"greet-cli","is_drifting":true,"consecutive_same_stop":3,"code_changes_without_progress":2,"stopped_step":1,"stopped_check":"s1-c1","reason":"3 回連続で Step 1 (s1-c1) に停止しています"}}'
    else
      DRIFT=null
    fi
    if [ -f "$root/.daihon/runs/20991231-000000-000-greet-cli.json" ]; then
      cat <<EOF
[{{"id":"greet-cli","kind":"scenario","parent":null,"blocked_by_parent":null,"priority":"P0","status":"passed","title":"名前を渡すと挨拶を返す CLI を使える","passed_steps":1,"total_steps":1,"stopped_step":null,"failed_check":null,"drift":null,"last_checked_at":"2099-12-31T00:01:00+09:00","last_checked_by":"codex","path":"scenarios/01-greet.md"}}]
EOF
    else
      cat <<EOF
[{{"id":"greet-cli","kind":"scenario","parent":null,"blocked_by_parent":null,"priority":"P0","status":"failed","title":"名前を渡すと挨拶を返す CLI を使える","passed_steps":0,"total_steps":1,"stopped_step":1,"failed_check":"s1-c1","drift":$DRIFT,"last_checked_at":null,"last_checked_by":null,"path":"scenarios/01-greet.md"}}]
EOF
    fi
    ;;
  watch)
    mkdir -p "$root/.daihon/runs"
    if [ -f "$BIN/daihon_fail_once" ]; then
      rm -f "$BIN/daihon_fail_once"
      cat > "$root/.daihon/runs/20991230-000000-000-greet-cli.json" <<'EOF'
{{"run_id":"20991230-000000-000","scenario_id":"greet-cli","watcher_agent":"codex","started_at":"2099-12-30T00:00:00+09:00","finished_at":"2099-12-30T00:01:00+09:00","previous_status":"failed","new_status":"failed","stopped_step":1,"stopped_check":"s1-c1","stopped_reason":"greet.sh missing option","step_results":[],"drift":null}}
EOF
      echo "watch stopped at s1-c1"
    else
      cat > "$root/.daihon/runs/20991231-000000-000-greet-cli.json" <<'EOF'
{{"run_id":"20991231-000000-000","scenario_id":"greet-cli","watcher_agent":"codex","started_at":"2099-12-31T00:00:00+09:00","finished_at":"2099-12-31T00:01:00+09:00","previous_status":"failed","new_status":"passed","stopped_step":null,"stopped_check":null,"stopped_reason":null,"step_results":[],"drift":null}}
EOF
      echo "watch finished"
    fi
    ;;
esac
exit 0
"##,
        bin = bin.display(),
        log = log.display()
    )
}

/// Stands in for the daihon-core watch in orchestration tests: runs
/// `./greet.sh Kantoku` for `greet-cli/s1-c1` and records the result through
/// daihon-core (`by: script`). `$BIN/daihon_fail_once` makes it fail once.
/// Each run is logged to `<log>.watch` (`watch scenario=<id|all>`).
pub struct GreetWatchRunner {
    bin: PathBuf,
    log: PathBuf,
}

impl GreetWatchRunner {
    pub fn new(bin: &Path, log: &Path) -> Self {
        Self {
            bin: bin.to_path_buf(),
            log: PathBuf::from(format!("{}.watch", log.display())),
        }
    }
}

impl WatchRunner for GreetWatchRunner {
    fn name(&self) -> &str {
        "greet-mock"
    }

    fn run_once(&self, req: &WatchRequest<'_>) -> RunnerOutput {
        use kantoku_core::daihon::daihon_core::{By, CheckRecord, Evidence, Project, RecordState};
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&self.log) {
            let _ = writeln!(f, "watch scenario={}", req.scenario.unwrap_or("all"));
        }
        let fail_flag = self.bin.join("daihon_fail_once");
        let forced_fail = fail_flag.exists();
        let _ = std::fs::remove_file(&fail_flag);
        let out = Command::new("sh")
            .arg("-c")
            .arg("./greet.sh Kantoku")
            .current_dir(req.root)
            .output();
        let log = out
            .as_ref()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        let ok = !forced_fail && log == "Hello, Kantoku!";
        let mut evidence = Evidence {
            script: Some("greet.sh".into()),
            exit_code: Some(if ok { 0 } else { 1 }),
            log: Some(log),
            ..Default::default()
        };
        if !ok {
            evidence.summary = Some("greet.sh missing option".into());
        }
        let state = if ok { RecordState::Passed } else { RecordState::Failed };
        let recorded = Project::open(req.root).and_then(|mut p| {
            p.record_check("greet-cli", "s1-c1", CheckRecord::new(state, By::Script).evidence(evidence))
        });
        if let Err(e) = recorded {
            return RunnerOutput::new(WatchVerdict::Error, format!("record failed: {e}"));
        }
        RunnerOutput::new(
            if ok { WatchVerdict::Passed } else { WatchVerdict::Failed },
            if ok { "通った 1・落ちた 0" } else { "通った 0・落ちた 1" },
        )
    }
}

impl E2e {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("greet-project");
        let bin = dir.path().join("bin");
        let log = dir.path().join("workers.log");
        std::fs::create_dir_all(root.join("scenarios")).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(root.join("scenarios/01-greet.md"), SCENARIO).unwrap();
        std::fs::write(root.join("README.md"), "# demo\n").unwrap();
        git(&root, &["init", "-q"]);
        git(&root, &["config", "user.email", "test@example.com"]);
        git(&root, &["config", "user.name", "test"]);
        git(&root, &["add", "."]);
        git(&root, &["commit", "-qm", "init"]);
        for w in ["claude", "codex", "agy"] {
            write_script(&bin.join(w), &worker_script(w, &bin, &log));
        }
        write_script(&bin.join("daihon"), &daihon_script(&bin, &log));
        Self {
            db: dir.path().join("kantoku.db"),
            state_dir: dir.path().join("state"),
            root,
            bin,
            log,
            dir,
        }
    }

    pub fn flag(&self, name: &str) {
        std::fs::write(self.bin.join(name), "").unwrap();
    }

    pub fn worker_log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    /// The watch runner orchestration tests use (see [`GreetWatchRunner`]).
    pub fn watch_runner(&self) -> Arc<dyn WatchRunner> {
        Arc::new(GreetWatchRunner::new(&self.bin, &self.log))
    }

    /// One line per watch run of [`Self::watch_runner`].
    pub fn watch_log(&self) -> String {
        std::fs::read_to_string(format!("{}.watch", self.log.display())).unwrap_or_default()
    }

    pub fn daihon_log(&self) -> String {
        std::fs::read_to_string(format!("{}.daihon", self.log.display())).unwrap_or_default()
    }

    /// Prompts received by the mock workers, in order: (worker, prompt).
    pub fn worker_prompts(&self) -> Vec<(String, String)> {
        let log = self.worker_log();
        let mut out = Vec::new();
        let mut cur: Option<(String, String)> = None;
        for line in log.lines() {
            if let Some(rest) = line.strip_prefix("=== ") {
                if rest == "end" {
                    if let Some(c) = cur.take() {
                        out.push(c);
                    }
                } else {
                    let worker = rest.split_whitespace().next().unwrap_or("").to_string();
                    cur = Some((worker, String::new()));
                }
            } else if let Some((_, p)) = cur.as_mut() {
                p.push_str(line);
                p.push('\n');
            }
        }
        out
    }

    /// Real CLI runners pointed at the mock executables.
    pub fn cli_workers(&self) -> WorkerSet {
        let claude = ClaudeWorkerRunner::new(self.bin.join("claude").to_string_lossy());
        let codex = CodexWorkerRunner::new(self.bin.join("codex").to_string_lossy());
        let agy = AgyWorkerRunner::new(self.bin.join("agy").to_string_lossy());
        WorkerSet::new().with(claude).with(codex).with(agy)
    }

    pub fn config(&self) -> OrchestratorConfig {
        let mut c = OrchestratorConfig::new(&self.state_dir);
        c.daihon_binary = self.bin.join("daihon").to_string_lossy().into_owned();
        c.daihon_mode = SnapshotMode::Auto;
        c.worker_timeout = std::time::Duration::from_secs(30);
        c.verify_timeout = std::time::Duration::from_secs(30);
        c
    }

    pub fn open_store(&self) -> Arc<Mutex<MemoryStore>> {
        Arc::new(Mutex::new(MemoryStore::open(&self.db).unwrap()))
    }

    pub fn orchestrator(
        &self,
        store: Arc<Mutex<MemoryStore>>,
        brain: Arc<dyn OverseerBrain>,
        sink: Arc<dyn ProgressSink>,
    ) -> Orchestrator {
        Orchestrator::new(store, brain, self.cli_workers(), self.config())
            .with_sink(sink)
            .with_watch_runner(self.watch_runner())
    }

    pub fn project(&self, store: &Arc<Mutex<MemoryStore>>) -> kantoku_core::memory::Project {
        store
            .lock()
            .unwrap()
            .upsert_project("greet", Some(&self.root.to_string_lossy()), Some("挨拶 CLI"))
            .unwrap()
    }
}

/// The plan the scripted brain returns (kinds only — workers are routed).
pub fn greet_plan() -> PlanDraft {
    PlanDraft {
        goal: "名前を渡すと挨拶を返す greet CLI".into(),
        summary: "greet.sh を 3 ステップで作る".into(),
        approach: "シェルスクリプト 1 本の最小構成。実装→テスト→README の順。".into(),
        steps: vec![
            StepDraft {
                title: "greet CLI の設計と実装".into(),
                kind: Some(TaskKind::Implement),
                instructions: "greet.sh を実装し、設計メモを docs/ に残す".into(),
                expected_paths: vec!["greet.sh".into(), "docs/**".into()],
                recommended_worker: None,
                ..Default::default()
            },
            StepDraft {
                title: "greet.sh のテスト追加と検証".into(),
                kind: Some(TaskKind::Test),
                instructions: "tests/test_greet.sh を追加して実行する".into(),
                expected_paths: vec!["tests/**".into()],
                recommended_worker: None,
                ..Default::default()
            },
            StepDraft {
                title: "README に使い方を記載".into(),
                kind: Some(TaskKind::Docs),
                instructions: "README.md に使い方を書く".into(),
                expected_paths: vec!["README.md".into()],
                recommended_worker: None,
                ..Default::default()
            },
        ],
        verification_commands: vec![],
        usage_commands: vec![],
        command_purposes: Default::default(),
        deliverable: Some("greet.sh（名前を渡すと挨拶を返す CLI）".into()),
        memory_references: vec![],
        assumptions: vec![],
        capabilities: vec![],
    }
}

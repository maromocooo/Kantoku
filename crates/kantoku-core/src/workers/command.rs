//! `cmd:<コマンド行>` — モデル（エージェント CLI）の代わりに外部コマンドを差す口。
//!
//! `KANTOKU_STRONG_MODEL`（見張りの強いモデル・通し稽古・先行調査）、
//! `KANTOKU_WORKER` と `kantoku fix --worker`（修正ループの開発役）に
//! `cmd:<コマンド行>` を書くと、エージェント CLI の代わりにそのコマンドを起動する。
//! 本物のモデルを呼ばずに流れを観察する（偽のコマンド）ためと、ローカルのモデルを
//! 差すための口。`kantoku judge --use cmd:<コマンド>` と同じ考え方。
//!
//! 決まり:
//! * コマンド行はシェルと同じように引用符で区切る（シェルは通さない）。
//! * カレントディレクトリはリポジトリのルート。
//! * プロンプトは標準入力で渡し、閉じる。同じ中身のファイルの場所を
//!   [`PROMPT_FILE_ENV`]、リポジトリのルートを [`ROOT_ENV`] で渡す。
//! * 標準出力を答えとして読む（エージェント CLI と同じ `KANTOKU_…:` の行）。
//!   ファイルを書けば、エージェント CLI と同じく変わったファイルとして扱う
//!   （台本ディレクトリを書き換えたら、その答えは使わない）。
//! * 時間切れ（作業の時間切れの設定。既定は [`DEFAULT_TIMEOUT`]）を過ぎたら、
//!   プロセスグループごと止める。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use super::{ExecOutcome, WorkerKind, WorkerRunner, WorkerSet, WorkerTask};
use crate::process::{self, CommandSpec};
use crate::settings::WorkerSettings;

/// 値の頭につける印。
pub const CMD_PREFIX: &str = "cmd:";
/// プロンプトと同じ中身のファイルの場所を渡す環境変数。
pub const PROMPT_FILE_ENV: &str = "KANTOKU_PROMPT_FILE";
/// リポジトリのルートを渡す環境変数。
pub const ROOT_ENV: &str = "KANTOKU_ROOT";
/// 時間切れの設定が 0 のときの時間切れ。
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// 外部コマンドを、エージェント CLI と同じ [`WorkerRunner`] として動かす。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandWorkerRunner {
    pub program: String,
    pub args: Vec<String>,
    name: String,
}

impl CommandWorkerRunner {
    pub fn new(program: impl Into<String>, args: Vec<String>) -> Self {
        let program = program.into();
        let base = program.rsplit('/').next().unwrap_or(&program).to_string();
        Self { name: format!("{CMD_PREFIX}{base}"), program, args }
    }

    /// `cmd:` のあとのコマンド行（`cmd:` がついていてもよい）から作る。
    pub fn parse(line: &str) -> Result<Self, String> {
        let line = line.trim();
        let line = line.strip_prefix(CMD_PREFIX).unwrap_or(line);
        let mut words = kantoku_judge::split_command_line(line)
            .map_err(|e| format!("cmd: のコマンド行を読めません: {e}"))?
            .into_iter();
        let program = words.next().ok_or_else(|| "cmd: のあとにコマンドがありません".to_string())?;
        Ok(Self::new(program, words.collect()))
    }

    /// 起動するコマンド（プロンプトのファイルの場所を決めたあと）。
    pub fn command(&self, task: &WorkerTask, prompt_file: &std::path::Path) -> CommandSpec {
        let spec = CommandSpec::new(&self.program)
            .args(self.args.clone())
            .cwd(&task.workdir)
            .stdin(task.prompt.clone())
            .env(PROMPT_FILE_ENV, prompt_file.to_string_lossy())
            .env(ROOT_ENV, task.workdir.to_string_lossy())
            .env("DAIHON_INTERNAL_RUN", "1");
        task.apply_env(spec)
    }
}

fn prompt_file_path() -> PathBuf {
    std::env::temp_dir().join(format!("kantoku-prompt-{}.md", uuid::Uuid::new_v4()))
}

impl WorkerRunner for CommandWorkerRunner {
    fn kind(&self) -> WorkerKind {
        WorkerKind::Command
    }

    fn name(&self) -> String {
        self.name.clone()
    }

    fn execute(&self, task: &WorkerTask) -> ExecOutcome {
        let file = prompt_file_path();
        let spec = self.command(task, &file);
        let command = spec.display();
        if let Err(e) = std::fs::write(&file, &task.prompt) {
            return ExecOutcome {
                command,
                exit_code: None,
                stdout: String::new(),
                stderr: String::new(),
                timed_out: false,
                duration_ms: 0,
                spawn_error: Some(format!("プロンプトのファイルを書けません（{}）: {e}", file.display())),
                error_text: String::new(),
            };
        }
        let timeout = if task.timeout.is_zero() { DEFAULT_TIMEOUT } else { task.timeout };
        let out = process::run(&spec, timeout);
        let _ = std::fs::remove_file(&file);
        match out {
            Ok(o) => ExecOutcome {
                command,
                exit_code: o.exit_code,
                stdout: o.stdout,
                stderr: o.stderr,
                timed_out: o.timed_out,
                duration_ms: o.duration_ms,
                spawn_error: None,
                error_text: String::new(),
            },
            Err(e) => ExecOutcome {
                command,
                exit_code: None,
                stdout: String::new(),
                stderr: e.to_string(),
                timed_out: false,
                duration_ms: 0,
                spawn_error: Some(e.to_string()),
                error_text: String::new(),
            },
        }
    }
}

/// `claude|codex|agy|cmd:<コマンド行>` のどれか（`none` は [`parse_agent_choice`] が `None` で返す）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentChoice {
    Cli(WorkerKind),
    /// `cmd:` のあとのコマンド行。
    Command(String),
}

/// 環境変数や `--worker` の値を読む。`none` は `Ok(None)`、知らない値は `Err`。
pub fn parse_agent_choice(raw: &str) -> Result<Option<AgentChoice>, String> {
    let t = raw.trim();
    if let Some(line) = t.strip_prefix(CMD_PREFIX) {
        CommandWorkerRunner::parse(line)?;
        return Ok(Some(AgentChoice::Command(line.trim().to_string())));
    }
    if t.eq_ignore_ascii_case("none") {
        return Ok(None);
    }
    match WorkerKind::parse(t) {
        Some(k) => Ok(Some(AgentChoice::Cli(k))),
        None => Err(format!("claude・codex・agy・none・cmd:<コマンド行> のどれかです（指定: {t}）")),
    }
}

impl AgentChoice {
    /// 動かす口（エージェント CLI は `workers` の設定から）。
    pub fn runner(&self, workers: &WorkerSettings) -> Result<Arc<dyn WorkerRunner>, String> {
        match self {
            AgentChoice::Cli(k) => WorkerSet::from_settings(workers).get(*k).ok_or_else(|| format!("{k} がありません")),
            AgentChoice::Command(line) => Ok(Arc::new(CommandWorkerRunner::parse(line)?)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workers::run_worker;

    #[test]
    fn parses_choices() {
        assert_eq!(parse_agent_choice("codex").unwrap(), Some(AgentChoice::Cli(WorkerKind::Codex)));
        assert_eq!(parse_agent_choice(" none ").unwrap(), None);
        assert_eq!(
            parse_agent_choice("cmd:sh 'my fake.sh'").unwrap(),
            Some(AgentChoice::Command("sh 'my fake.sh'".into()))
        );
        assert!(parse_agent_choice("cmd:").is_err());
        assert!(parse_agent_choice("cmd:'unclosed").is_err());
        assert!(parse_agent_choice("gpt").is_err());
        let r = CommandWorkerRunner::parse("/opt/x/fake-model --flag 'a b'").unwrap();
        assert_eq!(r.name(), "cmd:fake-model");
        assert_eq!(r.args, vec!["--flag", "a b"]);
    }

    #[cfg(unix)]
    #[test]
    fn runs_in_the_root_with_the_prompt_on_stdin_and_in_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let script = "p=$(cat); echo \"KANTOKU_SUMMARY: $p\"; echo \"cwd=$(pwd)\"; echo \"root=$KANTOKU_ROOT\"; \
                      echo \"file=$(cat \"$KANTOKU_PROMPT_FILE\")\"; echo made > out.txt";
        let r = CommandWorkerRunner::new("sh", vec!["-c".into(), script.into()]);
        let res = run_worker(
            &r,
            &WorkerTask { worker: r.kind(), prompt: "こんにちは".into(), workdir: root.clone(), timeout: Duration::from_secs(20), env: Vec::new() },
        );
        assert!(res.success, "{res:?}");
        assert_eq!(res.worker, WorkerKind::Command);
        assert_eq!(res.markers.summary.as_deref(), Some("こんにちは"));
        assert!(res.stdout.contains(&format!("cwd={}", root.display())), "{}", res.stdout);
        assert!(res.stdout.contains(&format!("root={}", root.display())), "{}", res.stdout);
        assert!(res.stdout.contains("file=こんにちは"), "{}", res.stdout);
        assert!(res.changed_files.iter().any(|f| f.path == "out.txt"), "{:?}", res.changed_files);
    }

    #[cfg(unix)]
    #[test]
    fn times_out_and_reports_a_missing_command() {
        let dir = tempfile::tempdir().unwrap();
        let slow = CommandWorkerRunner::new("sh", vec!["-c".into(), "sleep 30".into()]);
        let task = WorkerTask {
            worker: WorkerKind::Command,
            prompt: String::new(),
            workdir: dir.path().to_path_buf(),
            timeout: Duration::from_millis(300),
            env: Vec::new(),
        };
        assert!(slow.execute(&task).timed_out);
        let missing = CommandWorkerRunner::new("/nonexistent/kantoku-fake", vec![]);
        assert!(missing.execute(&task).spawn_error.is_some());
    }
}

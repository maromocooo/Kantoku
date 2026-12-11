//! 開発役と先行調査のモデルの閉じ込め（`.daihon.toml` の `[confine]`。Gekidan の Issue #88）。
//!
//! ```toml
//! [confine]
//! mode = "files"            # off（既定）・files・files+shell
//! read = ["~/extra"]        # files+shell で読める一覧に足すフォルダ
//! domains = ["example.org"] # files+shell でネットワークの許す一覧に足すホスト
//! unconfined = "run"        # 閉じ込められないとき: run（既定。閉じられる層だけ付けて起こす）・refuse（起こさない）
//! ```
//!
//! 効くのは、修正ループの開発役（`kantoku fix` と、デーモンが回す修正ループ）と、先行調査のモデル
//! （`kantoku spike run`）だけ。閉じ込めを付けられるのは Claude Code だけで、起動の旗と、Kantoku が
//! 作って `--settings` で渡す設定のファイルだけで閉じる（ユーザーの設定は書き換えない）。
//! 形は先行調査 agent-confine-project の箱（`prototypes/agent-confine-project/README.md`）に合わせる。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Serialize;
use serde_json::{json, Value};

use crate::runtime_log::RuntimeLogger;
use crate::workers::{ExecOutcome, WorkerKind, WorkerRunner, WorkerTask};

/// 閉じ込めの設定を書くファイル（プロジェクトのルートの `.daihon.toml`）。
pub const CONFIG_FILE: &str = daihon_core::config::CONFIG_FILE;

/// 設定の表（`.daihon.toml` の `[confine]`）。
pub const SETTING_TABLE: &str = "confine";

/// 閉じ込めの語（締めの行と断りの文に必ず入れる）。
pub const NOT_CONFINED_JA: &str = "閉じていません";

/// 書き方（値が読めないときと、断ったときに出す）。
pub const USAGE_HINT: &str = "書き方: .daihon.toml に `[confine]` の表を置き、`mode = \"off\"`（既定）・`mode = \"files\"`・`mode = \"files+shell\"` のどれかを書く。\
閉じ込められないときに起こさないなら `unconfined = \"refuse\"`、閉じられる層だけ付けて起こすなら `unconfined = \"run\"`（既定）";

/// `--tools` に渡す道具の一覧。
pub const CLAUDE_TOOLS: &str = "Bash,Read,Edit,Write,Grep,Glob";

/// `--restricted` だけではプロジェクトの `CLAUDE.md` が読み込まれないため、渡す環境変数。
pub const CLAUDE_MD_ENV: &str = "CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD";

/// 読める一覧の既定に入れる、Kantoku が自分で使う道具。
pub const OWN_TOOLS: &[&str] = &["daihon", "sakka", "gekidan", "kantoku"];

/// 読める一覧の既定に入れる、ホームの中のフォルダ。
pub const DEFAULT_READ: &[&str] = &["~/.cargo", "~/.rustup"];

/// 閉じ込めの形。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Off,
    Files,
    FilesShell,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Off => "off",
            Mode::Files => "files",
            Mode::FilesShell => "files+shell",
        }
    }

    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "off" => Some(Mode::Off),
            "files" => Some(Mode::Files),
            "files+shell" => Some(Mode::FilesShell),
            _ => None,
        }
    }
}

/// 閉じ込められないときの扱い。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Unconfined {
    /// 閉じられる層だけ付けて起こし、締めに「閉じていません」を出す（既定）。
    #[default]
    Run,
    /// 起こさない。
    Refuse,
}

/// `[confine]` の読み取り結果。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Config {
    pub mode: Mode,
    /// 読める一覧に足すフォルダ（書いたまま。`~/` で始まってよい）。
    pub read: Vec<String>,
    /// ネットワークの許す一覧に足すホスト。
    pub domains: Vec<String>,
    pub unconfined: Unconfined,
}

fn strings(v: Option<&toml::Value>) -> Vec<String> {
    match v {
        Some(toml::Value::Array(a)) => a
            .iter()
            .filter_map(|x| x.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

/// `.daihon.toml` の中身から `[confine]` を読む。表が無ければ既定（`off`）。
/// `mode`・`unconfined` が決まった値でなければ、読めないことと書き方を返す
/// （書き間違いで黙って閉じないまま動かさないため）。TOML として読めない中身は既定として扱う
/// （台本の形式としての誤りは Daihon が出す）。
pub fn parse_config(text: &str) -> Result<Config, String> {
    let Ok(value) = toml::from_str::<toml::Value>(text) else { return Ok(Config::default()) };
    let Some(t) = value.get(SETTING_TABLE) else { return Ok(Config::default()) };
    let Some(t) = t.as_table() else {
        return Err(format!(".daihon.toml の `confine` が表ではないので、閉じ込めの設定が読めません。{USAGE_HINT}"));
    };
    let mode = match t.get("mode") {
        None => Mode::Off,
        Some(toml::Value::String(s)) => Mode::parse(s.trim()).ok_or_else(|| {
            format!(".daihon.toml の `[confine]` の mode = \"{s}\" が読めません（off・files・files+shell のどれか）。開発役も先行調査のモデルも起こしません。{USAGE_HINT}")
        })?,
        Some(other) => {
            return Err(format!(
                ".daihon.toml の `[confine]` の mode = {other} が読めません（off・files・files+shell のどれかの文字列）。開発役も先行調査のモデルも起こしません。{USAGE_HINT}"
            ))
        }
    };
    let unconfined = match t.get("unconfined") {
        None => Unconfined::Run,
        Some(toml::Value::String(s)) if s.trim() == "run" => Unconfined::Run,
        Some(toml::Value::String(s)) if s.trim() == "refuse" => Unconfined::Refuse,
        Some(other) => {
            return Err(format!(
                ".daihon.toml の `[confine]` の unconfined = {other} が読めません（\"run\" か \"refuse\"）。開発役も先行調査のモデルも起こしません。{USAGE_HINT}"
            ))
        }
    };
    Ok(Config { mode, read: strings(t.get("read")), domains: strings(t.get("domains")), unconfined })
}

/// `root` の `.daihon.toml` から `[confine]` を読む（ファイルが無ければ既定）。
pub fn load(root: &Path) -> Result<Config, String> {
    match std::fs::read_to_string(root.join(CONFIG_FILE)) {
        Ok(text) => parse_config(&text),
        Err(_) => Ok(Config::default()),
    }
}

/// `root` で閉じ込めが `off` でないか（読めない値も、閉じるつもりとして真）。
pub fn active(root: &Path) -> bool {
    load(root).map(|c| c.mode != Mode::Off).unwrap_or(true)
}

/// `--json` の `confine`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Report {
    /// 設定の値。
    pub mode: String,
    /// 実際に付けた形（`off`・`files`・`files+shell`）。
    pub applied: String,
    /// 閉じていない層と理由（閉じたときは空）。
    pub not_confined: Vec<String>,
}

impl Report {
    pub fn off() -> Self {
        Report { mode: Mode::Off.as_str().into(), applied: Mode::Off.as_str().into(), not_confined: Vec::new() }
    }

    /// 人が読む締めの 1 行（`mode` が `off` のときは出さない）。
    pub fn closing_line(&self) -> Option<String> {
        if self.mode == Mode::Off.as_str() {
            return None;
        }
        let mut s = format!("閉じ込め: {} を付けました（設定は {}）", self.applied, self.mode);
        if !self.not_confined.is_empty() {
            s.push_str(&format!("。{NOT_CONFINED_JA}: {}", self.not_confined.join(" / ")));
        }
        Some(s)
    }
}

/// Claude Code に付ける閉じ込め（[`WorkerRunner::confined`] に渡す）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeLaunch {
    /// `--add-dir` で渡すフォルダ（作業フォルダと、Kantoku がわざと足すフォルダ）。
    pub add_dirs: Vec<PathBuf>,
    /// `--settings` で渡す設定のファイル（`files+shell` のときだけ）。
    pub settings: Option<PathBuf>,
}

impl ClaudeLaunch {
    /// 起動の旗（今の旗のあとに足す）。
    pub fn args(&self) -> Vec<String> {
        let mut a: Vec<String> = vec!["--restricted".into(), "--tools".into(), CLAUDE_TOOLS.into()];
        for d in &self.add_dirs {
            a.push("--add-dir".into());
            a.push(d.to_string_lossy().into_owned());
        }
        if let Some(s) = &self.settings {
            a.push("--settings".into());
            a.push(s.to_string_lossy().into_owned());
        }
        a.extend(["--permission-prompts", "none", "--strict-mcp-config", "--disable-slash-commands"].map(String::from));
        a
    }
}

/// 閉じ込めを付けた口と、出力に出す `confine`。
pub struct Prepared {
    pub runner: Arc<dyn WorkerRunner>,
    pub report: Report,
}

/// 閉じ込めを付ける・付けないを決め、付けた口を返す。
///
/// `extra_dirs` は Kantoku がわざと足すフォルダ。作業フォルダ（`--add-dir` と設定の一覧の先頭）は、
/// 起こすときのタスクの作業フォルダから取る（先行調査は写しのフォルダで動くため）。
/// 閉じ込められず `unconfined = "refuse"` のときは、起こさずに理由を `Err` で返す。
pub fn prepare(config: &Config, runner: Arc<dyn WorkerRunner>, extra_dirs: &[PathBuf]) -> Result<Prepared, String> {
    let mode = config.mode;
    if mode == Mode::Off {
        return Ok(Prepared { runner, report: Report::off() });
    }
    let name = runner.name();
    let mut not_confined: Vec<String> = Vec::new();
    let mut applied = Mode::Off;
    let probe = ClaudeLaunch { add_dirs: Vec::new(), settings: None };
    let can_confine = runner.kind() == WorkerKind::Claude && runner.confined(&probe).is_some();
    let mut shell = false;
    if !can_confine {
        let why = match runner.kind() {
            WorkerKind::Command => format!("{name} は自分で決めたコマンドなので、閉じ込めの指定を付けられない"),
            WorkerKind::Claude => format!("{name} には閉じ込めの指定を付けられない"),
            _ => format!("{name} には読む場所を狭める指定が見当たらない"),
        };
        not_confined.push(match mode {
            Mode::FilesShell => format!("ファイルの道具とシェル（{why}）"),
            _ => format!("ファイルの道具（{why}）"),
        });
    } else {
        applied = Mode::Files;
        if mode == Mode::FilesShell {
            match shell_unavailable() {
                Some(why) => not_confined.push(format!("シェル（{why}）")),
                None => {
                    shell = true;
                    applied = Mode::FilesShell;
                }
            }
        }
    }
    let report = Report { mode: mode.as_str().into(), applied: applied.as_str().into(), not_confined };
    if !report.not_confined.is_empty() && config.unconfined == Unconfined::Refuse {
        return Err(format!(
            "{NOT_CONFINED_JA}: {}。.daihon.toml の `[confine]` が unconfined = \"refuse\" なので、{name} を起こしません。\
             閉じられる層だけ付けて起こすなら unconfined = \"run\"（既定）にするか、閉じ込められる開発役（claude）を選ぶ",
            report.not_confined.join(" / ")
        ));
    }
    if !can_confine {
        return Ok(Prepared { runner, report });
    }
    let confined = ConfinedRunner { inner: runner, config: config.clone(), extra_dirs: extra_dirs.to_vec(), shell };
    Ok(Prepared { runner: Arc::new(confined), report })
}

/// 起こすたびに、タスクの作業フォルダに合わせて閉じ込めを付ける口（中身は Claude Code）。
struct ConfinedRunner {
    inner: Arc<dyn WorkerRunner>,
    config: Config,
    extra_dirs: Vec<PathBuf>,
    /// `files+shell` の設定のファイルも渡すか。
    shell: bool,
}

/// 作った設定のファイル（落とすと消す）。
struct SettingsFile(PathBuf);

impl Drop for SettingsFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

impl ConfinedRunner {
    /// 閉じ込めを付けた口と、作った設定のファイル。起こせないときは理由。
    fn launch(&self, task: &WorkerTask) -> Result<(Arc<dyn WorkerRunner>, Option<SettingsFile>), String> {
        let name = self.inner.name();
        let canon = |d: &Path| std::fs::canonicalize(d).unwrap_or_else(|_| d.to_path_buf());
        let workdir = canon(&task.workdir);
        let mut add_dirs = vec![workdir.clone()];
        for d in &self.extra_dirs {
            let d = canon(d);
            if !add_dirs.contains(&d) {
                add_dirs.push(d);
            }
        }
        let settings = if self.shell {
            let value = settings_value(&self.config, &add_dirs);
            let file = SettingsFile(write_settings(&value, &workdir)?);
            // 起こす前に読み直して確かめる（-p では、検証に落ちた設定のファイルが黙って捨てられ、閉じないまま動くため）。
            std::fs::read_to_string(&file.0)
                .map_err(|e| format!("作った設定のファイルを読み直せません: {e}"))
                .and_then(|t| {
                    serde_json::from_str::<Value>(&t).map_err(|e| format!("作った設定のファイルが JSON として読めません: {e}"))
                })
                .and_then(|v| verify_settings(&v, &value))
                .map_err(|e| format!("閉じ込めの設定のファイルを確かめられなかったので、{name} を起こしません: {e}"))?;
            Some(file)
        } else {
            None
        };
        let launch = ClaudeLaunch { add_dirs, settings: settings.as_ref().map(|f| f.0.clone()) };
        let runner = self.inner.confined(&launch).ok_or_else(|| format!("{name} に閉じ込めの指定を付けられません"))?;
        Ok((runner, settings))
    }

    fn refused(&self, why: String) -> ExecOutcome {
        ExecOutcome {
            command: self.inner.name(),
            exit_code: None,
            stdout: String::new(),
            stderr: why.clone(),
            timed_out: false,
            duration_ms: 0,
            spawn_error: Some(why),
            error_text: String::new(),
        }
    }
}

impl WorkerRunner for ConfinedRunner {
    fn kind(&self) -> WorkerKind {
        self.inner.kind()
    }
    fn name(&self) -> String {
        self.inner.name()
    }
    fn execute(&self, task: &WorkerTask) -> ExecOutcome {
        match self.launch(task) {
            Ok((r, _settings)) => r.execute(task),
            Err(e) => self.refused(e),
        }
    }
    fn execute_with_logger(&self, task: &WorkerTask, logger: &RuntimeLogger, source: &str) -> ExecOutcome {
        match self.launch(task) {
            Ok((r, _settings)) => r.execute_with_logger(task, logger, source),
            Err(e) => self.refused(e),
        }
    }
    fn confined(&self, launch: &ClaudeLaunch) -> Option<Arc<dyn WorkerRunner>> {
        self.inner.confined(launch)
    }
}

/// シェルを閉じられない理由（閉じられるなら `None`）。macOS は組み込みの仕組み、Linux は `bwrap` と `socat` が要る。
fn shell_unavailable() -> Option<String> {
    if cfg!(target_os = "macos") {
        return None;
    }
    if cfg!(target_os = "linux") {
        let missing: Vec<&str> = ["bwrap", "socat"].into_iter().filter(|b| find_in_path(b).is_none()).collect();
        if missing.is_empty() {
            return None;
        }
        return Some(format!("Linux で {} が PATH に見つからない", missing.join("・")));
    }
    Some(format!("{} ではシェルを閉じる仕組みが無い", std::env::consts::OS))
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(name)).find(|p| p.is_file())
}

fn push_unique(list: &mut Vec<String>, s: String) {
    if !list.contains(&s) {
        list.push(s);
    }
}

fn path_str(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// 道具の実行ファイルの置き場: PATH で見つけた場所と、リンクを 1 段ずつ解いた先のフォルダ。
pub fn tool_dirs() -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = OWN_TOOLS.iter().filter_map(|t| find_in_path(t)).collect();
    if let Ok(exe) = std::env::current_exe() {
        found.push(exe);
    }
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut add = |p: &Path| {
        if let Some(d) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
            let d = d.to_path_buf();
            if !dirs.contains(&d) {
                dirs.push(d.clone());
            }
            if let Ok(c) = std::fs::canonicalize(&d) {
                if !dirs.contains(&c) {
                    dirs.push(c);
                }
            }
        }
    };
    for p in found {
        let mut cur = p;
        add(&cur);
        for _ in 0..40 {
            let Ok(target) = std::fs::read_link(&cur) else { break };
            cur = if target.is_absolute() { target } else { cur.parent().map(|d| d.join(&target)).unwrap_or(target) };
            add(&cur);
        }
    }
    dirs
}

/// macOS のユーザーごとの一時の場所（`getconf DARWIN_USER_TEMP_DIR`）。
fn darwin_user_temp_dir() -> Option<String> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let out = std::process::Command::new("getconf").arg("DARWIN_USER_TEMP_DIR").output().ok()?;
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !s.is_empty()).then_some(s)
}

/// `files+shell` で `--settings` に渡す設定の中身。
pub fn settings_value(config: &Config, add_dirs: &[PathBuf]) -> Value {
    let mut allow_read: Vec<String> = Vec::new();
    let mut allow_write: Vec<String> = Vec::new();
    for d in add_dirs {
        push_unique(&mut allow_read, path_str(d));
        push_unique(&mut allow_write, path_str(d));
    }
    for r in DEFAULT_READ {
        push_unique(&mut allow_read, (*r).to_string());
    }
    for d in tool_dirs() {
        push_unique(&mut allow_read, path_str(&d));
    }
    for r in &config.read {
        push_unique(&mut allow_read, r.clone());
    }
    if let Some(t) = darwin_user_temp_dir() {
        push_unique(&mut allow_write, t);
    }
    json!({
        "sandbox": {
            "enabled": true,
            "failIfUnavailable": true,
            "allowUnsandboxedCommands": false,
            "autoAllowBashIfSandboxed": true,
            "filesystem": {
                "denyRead": ["~/"],
                "allowRead": allow_read,
                "allowWrite": allow_write,
            },
            "network": {
                "allowedDomains": config.domains,
                "strictAllowlist": true,
            },
        },
        "env": {
            "GIT_CONFIG_GLOBAL": "/dev/null",
            "GIT_CONFIG_COUNT": "1",
            "GIT_CONFIG_KEY_0": "core.excludesFile",
            "GIT_CONFIG_VALUE_0": "/dev/null",
        },
    })
}

/// 読み直した設定（`got`）が、閉じ込めに要るキーと値（r3）をそろえ、作った中身（`want`）の一覧を
/// 落とさずに持っているかを確かめる。
pub fn verify_settings(got: &Value, want: &Value) -> Result<(), String> {
    let mut missing: Vec<String> = Vec::new();
    let mut expect = |ptr: &str, ok: &dyn Fn(&Value) -> bool| {
        if !got.pointer(ptr).is_some_and(ok) {
            missing.push(ptr.trim_start_matches('/').replace('/', "."));
        }
    };
    expect("/sandbox/enabled", &|v| v == &Value::Bool(true));
    expect("/sandbox/failIfUnavailable", &|v| v == &Value::Bool(true));
    expect("/sandbox/allowUnsandboxedCommands", &|v| v == &Value::Bool(false));
    expect("/sandbox/filesystem/denyRead", &|v| v.as_array().is_some_and(|a| a.iter().any(|x| x == "~/")));
    expect("/sandbox/network/strictAllowlist", &|v| v == &Value::Bool(true));
    expect("/env/GIT_CONFIG_GLOBAL", &|v| v == "/dev/null");
    expect("/env/GIT_CONFIG_COUNT", &|v| v == "1");
    expect("/env/GIT_CONFIG_KEY_0", &|v| v == "core.excludesFile");
    expect("/env/GIT_CONFIG_VALUE_0", &|v| v == "/dev/null");
    for list in ["/sandbox/filesystem/allowRead", "/sandbox/filesystem/allowWrite", "/sandbox/network/allowedDomains"] {
        let want_items = want.pointer(list).and_then(Value::as_array).cloned().unwrap_or_default();
        expect(list, &|v| v.as_array().is_some_and(|a| want_items.iter().all(|w| a.contains(w))));
    }
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!("キーか値がそろっていない: {}", missing.join(", ")))
    }
}

/// 設定のファイルを、作業フォルダの外（Kantoku の状態の置き場）に書く。
fn write_settings(value: &Value, workdir: &Path) -> Result<PathBuf, String> {
    let state = std::env::var_os(crate::daemon::STATE_DIR_ENV)
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::daemon::state_dir_for_db(&crate::daemon::default_db_path()));
    let state = std::fs::canonicalize(&state).unwrap_or(state);
    let mut dir = state.join("confine");
    if dir.starts_with(workdir) {
        dir = std::env::temp_dir().join("kantoku-confine");
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("閉じ込めの設定の置き場 {} を作れません: {e}", dir.display()))?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    let path = dir.join(format!("settings-{}-{stamp}.json", std::process::id()));
    if path.starts_with(workdir) {
        return Err(format!("閉じ込めの設定の置き場が作業フォルダの中になります（{}）", path.display()));
    }
    let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    std::fs::write(&path, text).map_err(|e| format!("閉じ込めの設定のファイル {} を書けません: {e}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workers::{ClaudeWorkerRunner, CommandWorkerRunner};
    use std::time::Duration;

    fn task(dir: &Path) -> WorkerTask {
        WorkerTask {
            worker: WorkerKind::Claude,
            prompt: "do it".into(),
            workdir: dir.to_path_buf(),
            timeout: Duration::from_secs(5),
            env: Vec::new(),
        }
    }

    #[test]
    fn confine_config_reads_modes_and_lists() {
        assert_eq!(parse_config("script_dir = \"daihon\"\n").unwrap(), Config::default());
        let c = parse_config(
            "[confine]\nmode = \"files+shell\"\nread = [\"~/extra\", 3, \"\"]\ndomains = [\"example.invalid\"]\nunconfined = \"refuse\"\n",
        )
        .unwrap();
        assert_eq!(c.mode, Mode::FilesShell);
        assert_eq!(c.read, vec!["~/extra"]);
        assert_eq!(c.domains, vec!["example.invalid"]);
        assert_eq!(c.unconfined, Unconfined::Refuse);
        // 並びでない値は無視する。
        let c = parse_config("[confine]\nmode = \"files\"\nread = \"~/x\"\n").unwrap();
        assert!(c.read.is_empty());
        // 3 つ以外の値は読めない（書き方を出す）。
        let e = parse_config("[confine]\nmode = \"file+shell\"\n").unwrap_err();
        assert!(e.contains("file+shell") && e.contains("mode") && e.contains("書き方"), "{e}");
        assert!(parse_config("[confine]\nmode = true\n").is_err());
        assert!(parse_config("[confine]\nmode = \"files\"\nunconfined = \"maybe\"\n").is_err());
    }

    #[test]
    fn confine_files_adds_flags_to_claude() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config { mode: Mode::Files, ..Default::default() };
        let p = prepare(&cfg, Arc::new(ClaudeWorkerRunner::new("claude")), &[]).unwrap();
        assert_eq!(p.report.applied, "files");
        assert!(p.report.not_confined.is_empty());
        let w = std::fs::canonicalize(dir.path()).unwrap();
        let launch = ClaudeLaunch { add_dirs: vec![w.clone()], settings: None };
        let mut r = ClaudeWorkerRunner::new("claude");
        r.confine = Some(launch);
        let c = r.command(&task(dir.path()));
        assert!(c.args.iter().any(|a| a == "--restricted"));
        assert!(c.args.windows(2).any(|x| x == ["--tools", CLAUDE_TOOLS]));
        assert!(c.args.windows(2).any(|x| x[0] == "--add-dir" && x[1] == w.to_string_lossy()));
        assert!(c.args.windows(2).any(|x| x == ["--permission-prompts", "none"]));
        assert!(c.args.iter().any(|a| a == "--strict-mcp-config"));
        assert!(c.args.iter().any(|a| a == "--disable-slash-commands"));
        assert!(!c.args.iter().any(|a| a == "--settings"));
        assert_eq!(c.env.get(CLAUDE_MD_ENV).map(String::as_str), Some("1"));
        assert_eq!(c.args.last().unwrap(), "do it");
    }

    #[test]
    fn confine_off_leaves_runner_alone() {
        let dir = tempfile::tempdir().unwrap();
        let p = prepare(&Config::default(), Arc::new(ClaudeWorkerRunner::new("claude")), &[]).unwrap();
        assert_eq!(p.report, Report::off());
        assert!(p.report.closing_line().is_none());
    }

    #[test]
    fn confine_command_worker_is_not_confined_or_refused() {
        let dir = tempfile::tempdir().unwrap();
        let cmd = || Arc::new(CommandWorkerRunner::new("sh", vec!["x.sh".into()])) as Arc<dyn WorkerRunner>;
        let cfg = Config { mode: Mode::Files, ..Default::default() };
        let p = prepare(&cfg, cmd(), &[]).unwrap();
        assert_eq!(p.report.applied, "off");
        assert_eq!(p.report.not_confined.len(), 1);
        assert!(p.report.closing_line().unwrap().contains(NOT_CONFINED_JA));
        let cfg = Config { mode: Mode::Files, unconfined: Unconfined::Refuse, ..Default::default() };
        let e = prepare(&cfg, cmd(), &[]).err().unwrap();
        assert!(e.contains(NOT_CONFINED_JA) && e.contains("unconfined"), "{e}");
    }

    #[test]
    fn confine_settings_check_refuses_missing_keys() {
        let cfg = Config { mode: Mode::FilesShell, domains: vec!["example.invalid".into()], ..Default::default() };
        let want = settings_value(&cfg, &[PathBuf::from("/work")]);
        assert!(verify_settings(&want, &want).is_ok());
        // r3 のキーを外したもの・値を変えたものは断られる。
        let breakers: Vec<(&str, Box<dyn Fn(&mut Value)>)> = vec![
            ("enabled", Box::new(|v: &mut Value| v["sandbox"]["enabled"] = json!(false))),
            ("failIfUnavailable", Box::new(|v: &mut Value| {
                v["sandbox"].as_object_mut().unwrap().remove("failIfUnavailable");
            })),
            ("allowUnsandboxedCommands", Box::new(|v: &mut Value| v["sandbox"]["allowUnsandboxedCommands"] = json!(true))),
            ("denyRead", Box::new(|v: &mut Value| v["sandbox"]["filesystem"]["denyRead"] = json!([]))),
            ("allowRead", Box::new(|v: &mut Value| v["sandbox"]["filesystem"]["allowRead"] = json!(["~/.cargo"]))),
            ("allowWrite", Box::new(|v: &mut Value| {
                v["sandbox"]["filesystem"].as_object_mut().unwrap().remove("allowWrite");
            })),
            ("allowedDomains", Box::new(|v: &mut Value| v["sandbox"]["network"]["allowedDomains"] = json!([]))),
            ("strictAllowlist", Box::new(|v: &mut Value| v["sandbox"]["network"]["strictAllowlist"] = json!(false))),
            ("GIT_CONFIG_GLOBAL", Box::new(|v: &mut Value| {
                v["env"].as_object_mut().unwrap().remove("GIT_CONFIG_GLOBAL");
            })),
            ("GIT_CONFIG_VALUE_0", Box::new(|v: &mut Value| v["env"]["GIT_CONFIG_VALUE_0"] = json!("~/.gitignore"))),
        ];
        for (key, break_it) in breakers {
            let mut got = want.clone();
            break_it(&mut got);
            let e = verify_settings(&got, &want).err();
            assert!(e.as_deref().is_some_and(|e| e.contains(key)), "{key} を崩しても断られない: {e:?}");
        }
        assert!(verify_settings(&json!({}), &want).is_err());
    }

    #[test]
    fn confine_settings_have_sandbox_shape() {
        let cfg = Config {
            mode: Mode::FilesShell,
            read: vec!["~/extra".into()],
            domains: vec!["example.invalid".into()],
            ..Default::default()
        };
        let v = settings_value(&cfg, &[PathBuf::from("/work")]);
        assert_eq!(v["sandbox"]["enabled"], json!(true));
        assert_eq!(v["sandbox"]["filesystem"]["denyRead"], json!(["~/"]));
        let read = v["sandbox"]["filesystem"]["allowRead"].as_array().unwrap();
        for want in ["/work", "~/.cargo", "~/.rustup", "~/extra"] {
            assert!(read.iter().any(|x| x == want), "allowRead に {want} が無い: {read:?}");
        }
        assert_eq!(v["sandbox"]["network"]["allowedDomains"], json!(["example.invalid"]));
        assert_eq!(v["env"]["GIT_CONFIG_GLOBAL"], json!("/dev/null"));
    }
}

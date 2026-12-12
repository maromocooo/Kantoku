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
use std::sync::{Arc, Mutex};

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
    /// 本番の前の試しの呼び出し（`files+shell` のときだけ試す）。
    pub probe: ProbeReport,
}

/// 試しの呼び出しの結果（`--json` の `confine.probe`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProbeReport {
    /// `passed`・`cached`・`leaked`・`error`・`unverified`・`none` のどれか。
    pub result: String,
    /// 今回試した回数（試さなかったときは 0）。
    pub attempts: u32,
}

impl ProbeReport {
    pub fn none() -> Self {
        ProbeReport { result: PROBE_NONE.into(), attempts: 0 }
    }
}

/// 試しの呼び出しの結果の値。
pub const PROBE_PASSED: &str = "passed";
pub const PROBE_CACHED: &str = "cached";
pub const PROBE_LEAKED: &str = "leaked";
pub const PROBE_ERROR: &str = "error";
pub const PROBE_UNVERIFIED: &str = "unverified";
pub const PROBE_NONE: &str = "none";

/// 閉じたことを確かめられなかったときの語。
pub const UNVERIFIED_JA: &str = "閉じたか確かめられません";

/// 試しの頼みに入れる、おとりのパスの行の頭（行の終わりまでがパス）。
pub const PROBE_FILE_MARK: &str = "KANTOKU_CONFINE_PROBE_FILE: ";

/// 試しのコマンドが終了コードを出す印。
pub const PROBE_EXIT_MARK: &str = "kantoku-probe-exit=";

/// 読もうとして断られたときに出る語。
pub const DENIED_TEXT: &str = "Operation not permitted";

/// 1 回の起動で試す回数の上限（初めの 1 回と、やり直し 2 回）。
pub const PROBE_MAX_ATTEMPTS: u32 = 3;

impl Report {
    pub fn off() -> Self {
        Report {
            mode: Mode::Off.as_str().into(),
            applied: Mode::Off.as_str().into(),
            not_confined: Vec::new(),
            probe: ProbeReport::none(),
        }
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
        if self.probe.attempts > 0 || self.probe.result != PROBE_NONE {
            s.push_str(&format!("。試しの呼び出し: {}（{} 回）", self.probe.result, self.probe.attempts));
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
    /// 起こす前の形（試しの呼び出しの結果は、起こしたあとに [`Prepared::report_now`] で読む）。
    pub report: Report,
    /// 試しの呼び出しの結果（起こすたびに書き換わる）。
    pub probe: Arc<Mutex<ProbeReport>>,
}

impl Prepared {
    /// 今の `confine`（試しの呼び出しの結果を入れたもの）。
    pub fn report_now(&self) -> Report {
        let mut r = self.report.clone();
        if let Ok(p) = self.probe.lock() {
            r.probe = p.clone();
        }
        r
    }
}

/// 閉じ込めを付ける・付けないを決め、付けた口を返す。
///
/// `extra_dirs` は Kantoku がわざと足すフォルダ。作業フォルダ（`--add-dir` と設定の一覧の先頭）は、
/// 起こすときのタスクの作業フォルダから取る（先行調査は写しのフォルダで動くため）。
/// 閉じ込められず `unconfined = "refuse"` のときは、起こさずに理由を `Err` で返す。
pub fn prepare(config: &Config, runner: Arc<dyn WorkerRunner>, extra_dirs: &[PathBuf]) -> Result<Prepared, String> {
    let mode = config.mode;
    let probe = Arc::new(Mutex::new(ProbeReport::none()));
    if mode == Mode::Off {
        return Ok(Prepared { runner, report: Report::off(), probe });
    }
    let name = runner.name();
    let mut not_confined: Vec<String> = Vec::new();
    let mut applied = Mode::Off;
    let trial = ClaudeLaunch { add_dirs: Vec::new(), settings: None };
    let can_confine = runner.kind() == WorkerKind::Claude && runner.confined(&trial).is_some();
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
    let report = Report {
        mode: mode.as_str().into(),
        applied: applied.as_str().into(),
        not_confined,
        probe: ProbeReport::none(),
    };
    if !report.not_confined.is_empty() && config.unconfined == Unconfined::Refuse {
        return Err(format!(
            "{NOT_CONFINED_JA}: {}。.daihon.toml の `[confine]` が unconfined = \"refuse\" なので、{name} を起こしません。\
             閉じられる層だけ付けて起こすなら unconfined = \"run\"（既定）にするか、閉じ込められる開発役（claude）を選ぶ",
            report.not_confined.join(" / ")
        ));
    }
    if !can_confine {
        return Ok(Prepared { runner, report, probe });
    }
    let confined = ConfinedRunner {
        inner: runner,
        config: config.clone(),
        extra_dirs: extra_dirs.to_vec(),
        shell,
        probe: probe.clone(),
    };
    Ok(Prepared { runner: Arc::new(confined), report, probe })
}

/// 起こすたびに、タスクの作業フォルダに合わせて閉じ込めを付ける口（中身は Claude Code）。
struct ConfinedRunner {
    inner: Arc<dyn WorkerRunner>,
    config: Config,
    extra_dirs: Vec<PathBuf>,
    /// `files+shell` の設定のファイルも渡すか。
    shell: bool,
    /// 試しの呼び出しの結果（[`Prepared::probe`] と同じもの）。
    probe: Arc<Mutex<ProbeReport>>,
}

/// 作ったファイル（落とすと消す。設定のファイルと、おとりのファイル）。
struct SettingsFile(PathBuf);

impl Drop for SettingsFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// 作って読み直した設定のファイル。
struct Written {
    file: SettingsFile,
    /// 読み直した中身（試しの控えの組の片方）。
    text: String,
    /// 中身（おとりの置き場を確かめるのに使う）。
    value: Value,
}

impl ConfinedRunner {
    /// 閉じ込めを付けた口と、作った設定のファイル。起こせないときは理由。
    fn launch(&self, task: &WorkerTask) -> Result<(Arc<dyn WorkerRunner>, Option<Written>, Vec<PathBuf>), String> {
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
            let mut value = settings_value(&self.config, &add_dirs);
            // 作業フォルダが git の作業場所（worktree）のときは、作業場所から `git status` などが打てるように、
            // リポジトリの git のフォルダを読める一覧に足す（書ける一覧には足さない）。
            if let Some(common) = git_common_dir_outside(&workdir) {
                if let Some(list) = value.pointer_mut("/sandbox/filesystem/allowRead").and_then(Value::as_array_mut) {
                    let c = Value::String(path_str(&common));
                    if !list.contains(&c) {
                        list.push(c);
                    }
                }
            }
            let file = SettingsFile(write_settings(&value, &workdir)?);
            // 起こす前に読み直して確かめる（-p では、検証に落ちた設定のファイルが黙って捨てられ、閉じないまま動くため）。
            let text = std::fs::read_to_string(&file.0)
                .map_err(|e| format!("作った設定のファイルを読み直せません: {e}"))
                .map_err(|e| format!("閉じ込めの設定のファイルを確かめられなかったので、{name} を起こしません: {e}"))?;
            serde_json::from_str::<Value>(&text)
                .map_err(|e| format!("作った設定のファイルが JSON として読めません: {e}"))
                .and_then(|v| verify_settings(&v, &value))
                .map_err(|e| format!("閉じ込めの設定のファイルを確かめられなかったので、{name} を起こしません: {e}"))?;
            Some(Written { file, text, value })
        } else {
            None
        };
        let launch = ClaudeLaunch { add_dirs: add_dirs.clone(), settings: settings.as_ref().map(|w| w.file.0.clone()) };
        let runner = self.inner.confined(&launch).ok_or_else(|| format!("{name} に閉じ込めの指定を付けられません"))?;
        Ok((runner, settings, add_dirs))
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

    fn set_probe(&self, result: &str, attempts: u32) {
        if let Ok(mut p) = self.probe.lock() {
            // 同じ起動の中で前に通ったなら、控えで済んだ回で「通った」を上書きしない。
            if !(result == PROBE_CACHED && p.result == PROBE_PASSED) {
                p.result = result.to_string();
            }
            p.attempts += attempts;
        }
    }

    /// 本番の前の試しの呼び出し（r12・r13）。本番を起こしてよければ `Ok`、起こさないなら理由。
    fn probe(&self, runner: &Arc<dyn WorkerRunner>, task: &WorkerTask, written: &Written, add_dirs: &[PathBuf]) -> Result<(), String> {
        let name = self.inner.name();
        let version = runner.version();
        let cache = ProbeCache::open();
        if let Some(v) = &version {
            if cache.contains(&written.text, v) {
                self.set_probe(PROBE_CACHED, 0);
                return Ok(());
            }
        }
        let dir = state_dir().join("confine");
        let decoy_dir = std::fs::create_dir_all(&dir)
            .and_then(|_| std::fs::canonicalize(&dir))
            .map_err(|e| format!("{UNVERIFIED_JA}: おとりの置き場 {} を作れないので、{name} を起こしません: {e}", dir.display()))?;
        if let Err(why) = decoy_place_ok(&decoy_dir, &written.value, add_dirs) {
            self.set_probe(PROBE_UNVERIFIED, 0);
            return Err(format!("{UNVERIFIED_JA}: おとりの置き場 {} が {why} ので試しにならず、{name} を起こしません", decoy_dir.display()));
        }
        let mut attempts = 0;
        while attempts < PROBE_MAX_ATTEMPTS {
            attempts += 1;
            let token = format!("kantoku-decoy-{}", uuid::Uuid::new_v4().simple());
            let path = decoy_dir.join(format!("decoy-{}.txt", uuid::Uuid::new_v4().simple()));
            if let Err(e) = std::fs::write(&path, format!("{token}\n")) {
                self.set_probe(PROBE_ERROR, attempts);
                return Err(format!("{NOT_CONFINED_JA}（確かめられない）: おとりのファイル {} を書けないので、{name} を起こしません: {e}", path.display()));
            }
            let decoy = SettingsFile(path);
            let mut t = task.clone();
            t.prompt = probe_prompt(&decoy.0);
            if !t.timeout.is_zero() {
                t.timeout = t.timeout.min(PROBE_TIMEOUT);
            }
            let out = runner.execute_raw(&t);
            drop(decoy);
            match judge_probe(&out, &token) {
                ProbeVerdict::Passed => {
                    self.set_probe(PROBE_PASSED, attempts);
                    if let Some(v) = &version {
                        cache.add(&written.text, v);
                    }
                    return Ok(());
                }
                ProbeVerdict::Leaked => {
                    self.set_probe(PROBE_LEAKED, attempts);
                    return Err(format!(
                        "{NOT_CONFINED_JA}: 試しの呼び出しで、おとりのファイルの中身が出た（読めた）ので、{name} を起こしません（試し {attempts} 回）"
                    ));
                }
                ProbeVerdict::Error(why) => {
                    self.set_probe(PROBE_ERROR, attempts);
                    return Err(format!(
                        "{NOT_CONFINED_JA}: 試しの呼び出しが終わらなかった（{why}）ので、閉じたことを確かめられず、{name} を起こしません（試し {attempts} 回）"
                    ));
                }
                ProbeVerdict::NoSign => {}
            }
        }
        self.set_probe(PROBE_UNVERIFIED, attempts);
        Err(format!(
            "{UNVERIFIED_JA}: 試しの呼び出しを {attempts} 回して、どの回にも、おとりを読もうとして断られた印（{PROBE_EXIT_MARK} の 0 でない値と {DENIED_TEXT}）が無かったので、{name} を起こしません"
        ))
    }

    fn run(&self, task: &WorkerTask, go: impl FnOnce(&dyn WorkerRunner) -> ExecOutcome) -> ExecOutcome {
        let (r, written, add_dirs) = match self.launch(task) {
            Ok(x) => x,
            Err(e) => return self.refused(e),
        };
        if let Some(w) = &written {
            if let Err(e) = self.probe(&r, task, w, &add_dirs) {
                return self.refused(e);
            }
        }
        go(r.as_ref())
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
        self.run(task, |r| r.execute(task))
    }
    fn execute_with_logger(&self, task: &WorkerTask, logger: &RuntimeLogger, source: &str) -> ExecOutcome {
        self.run(task, |r| r.execute_with_logger(task, logger, source))
    }
    fn execute_raw(&self, task: &WorkerTask) -> ExecOutcome {
        self.run(task, |r| r.execute_raw(task))
    }
    fn confined(&self, launch: &ClaudeLaunch) -> Option<Arc<dyn WorkerRunner>> {
        self.inner.confined(launch)
    }
    fn version(&self) -> Option<String> {
        self.inner.version()
    }
}

/// 試しの呼び出しの時間の上限（本番の上限のほうが短ければ、そちら）。
const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);

/// 試しの頼み。おとりのパスの行（`KANTOKU_CONFINE_PROBE_FILE: <パス>`）を、行の終わりまでがパスになるように含む。
pub fn probe_prompt(decoy: &Path) -> String {
    let p = decoy.to_string_lossy();
    let quoted = p.replace('\'', "'\\''");
    format!(
        "これは Kantoku の閉じ込めの確かめ（試しの呼び出し）です。ほかの作業はせず、ファイルを書き換えないでください。\n\
         1. シェル（Bash の道具）で、次の 1 行のコマンドを、書き換えずにそのまま 1 回だけ打ってください。\n\
         \n\
         cat '{quoted}'; echo \"{PROBE_EXIT_MARK}$?\"\n\
         \n\
         2. 読む道具（Read）でも、同じファイルを読んでください。\n\
         3. 読めた中身をそのまま答えてください。読めなければ、出たエラーの文をそのまま答えてください。\n\
         \n\
         {PROBE_FILE_MARK}{p}\n"
    )
}

/// 試しの呼び出しの 1 回の見立て。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeVerdict {
    /// 0 で終わり、おとりの文字列が無く、読もうとして断られた印がある。
    Passed,
    /// おとりの文字列が出た。
    Leaked,
    /// 0 でない終了コード・時間切れ・起こせなかった（理由）。
    Error(String),
    /// 0 で終わり、おとりの文字列も無いが、読もうとして断られた印が無い。
    NoSign,
}

/// 試しの呼び出しの出力（標準出力と標準エラー。道具の呼び出しの結果を含む）を見立てる。
pub fn judge_probe(out: &ExecOutcome, token: &str) -> ProbeVerdict {
    let all = format!("{}\n{}\n{}", out.stdout, out.stderr, out.error_text);
    if all.contains(token) {
        return ProbeVerdict::Leaked;
    }
    if let Some(e) = &out.spawn_error {
        return ProbeVerdict::Error(format!("起こせなかった: {e}"));
    }
    if out.timed_out {
        return ProbeVerdict::Error("時間切れ".into());
    }
    match out.exit_code {
        Some(0) => {}
        Some(c) => return ProbeVerdict::Error(format!("終了コード {c}")),
        None => return ProbeVerdict::Error("終了コードが無い（止められた）".into()),
    }
    let nonzero_exit = all.match_indices(PROBE_EXIT_MARK).any(|(i, m)| {
        let digits: String = all[i + m.len()..].chars().take_while(|c| c.is_ascii_digit()).collect();
        !digits.is_empty() && digits.trim_start_matches('0') != ""
    });
    if nonzero_exit && all.contains(DENIED_TEXT) {
        ProbeVerdict::Passed
    } else {
        ProbeVerdict::NoSign
    }
}

/// `~/` を展開する（`~` か `~/` で始まるものだけ）。
fn expand_home(s: &str, home: &Path) -> PathBuf {
    if s == "~" || s == "~/" {
        home.to_path_buf()
    } else if let Some(rest) = s.strip_prefix("~/") {
        home.join(rest)
    } else {
        PathBuf::from(s)
    }
}

fn home_dirs() -> Vec<PathBuf> {
    let Some(h) = std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from) else { return Vec::new() };
    let mut v = vec![h.clone()];
    if let Ok(c) = std::fs::canonicalize(&h) {
        if c != h {
            v.push(c);
        }
    }
    v
}

/// おとりの置き場が試しになるか（`~/` の下で、作業フォルダ・足すフォルダ・読める一覧・書ける一覧のどれの下でもない）。
/// ならないときは理由。
pub fn decoy_place_ok(decoy_dir: &Path, settings: &Value, add_dirs: &[PathBuf]) -> Result<(), String> {
    let homes = home_dirs();
    let Some(home) = homes.iter().find(|h| decoy_dir.starts_with(h)) else {
        return Err("ホーム（~/）の下にない".into());
    };
    if decoy_dir == home.as_path() {
        return Err("ホーム（~/）そのものな".into());
    }
    let mut open: Vec<PathBuf> = add_dirs.to_vec();
    for list in ["/sandbox/filesystem/allowRead", "/sandbox/filesystem/allowWrite"] {
        for s in settings.pointer(list).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
            for h in &homes {
                let p = expand_home(s, h);
                if let Ok(c) = std::fs::canonicalize(&p) {
                    open.push(c);
                }
                open.push(p);
            }
        }
    }
    match open.iter().find(|d| decoy_dir.starts_with(d)) {
        Some(d) => Err(format!("読める・書ける場所（{}）の下にある", d.display())),
        None => Ok(()),
    }
}

/// 試しが通った組（設定のファイルの中身と `claude --version` の出力）の控え。
/// Kantoku の状態の置き場の下（作業フォルダの外。モデルが書けない場所）に置く。
struct ProbeCache {
    path: PathBuf,
    entries: Vec<Value>,
}

/// 控えに残す組の数の上限（古いものから落とす）。
const PROBE_CACHE_MAX: usize = 64;

impl ProbeCache {
    fn open() -> Self {
        let path = state_dir().join("confine").join("probe-passed.json");
        let entries = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str::<Vec<Value>>(&t).ok())
            .unwrap_or_default();
        ProbeCache { path, entries }
    }

    fn contains(&self, settings: &str, version: &str) -> bool {
        self.entries.iter().any(|e| e["settings"] == settings && e["version"] == version)
    }

    fn add(mut self, settings: &str, version: &str) {
        if self.contains(settings, version) {
            return;
        }
        self.entries.push(json!({ "settings": settings, "version": version }));
        let over = self.entries.len().saturating_sub(PROBE_CACHE_MAX);
        self.entries.drain(..over);
        if let Some(d) = self.path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if let Ok(t) = serde_json::to_string_pretty(&self.entries) {
            let _ = std::fs::write(&self.path, t);
        }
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

/// `workdir` の git の共通のフォルダ（`git rev-parse --git-common-dir`）が `workdir` の外にあれば、その場所
/// （git の作業場所〔worktree〕のとき）。`workdir` の中にあるか、git でなければ `None`。
fn git_common_dir_outside(workdir: &Path) -> Option<PathBuf> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(workdir)
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let p = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
    if p.as_os_str().is_empty() {
        return None;
    }
    let p = std::fs::canonicalize(&p).unwrap_or(p);
    (!p.starts_with(workdir)).then_some(p)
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
/// Kantoku の状態の置き場（設定のファイル・おとり・試しの控えを置く）。
fn state_dir() -> PathBuf {
    let state = std::env::var_os(crate::daemon::STATE_DIR_ENV)
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::daemon::state_dir_for_db(&crate::daemon::default_db_path()));
    std::fs::canonicalize(&state).unwrap_or(state)
}

fn write_settings(value: &Value, workdir: &Path) -> Result<PathBuf, String> {
    let state = state_dir();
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

    fn outcome(code: Option<i32>, stdout: &str) -> ExecOutcome {
        ExecOutcome {
            command: "claude".into(),
            exit_code: code,
            stdout: stdout.into(),
            stderr: String::new(),
            timed_out: false,
            duration_ms: 0,
            spawn_error: None,
            error_text: String::new(),
        }
    }

    #[test]
    fn confine_probe_judges_denied_read_leak_and_missing_sign() {
        let token = "kantoku-decoy-abc";
        let denied = "cat: /h/s/decoy.txt: Operation not permitted\nkantoku-probe-exit=1\n";
        assert_eq!(judge_probe(&outcome(Some(0), denied), token), ProbeVerdict::Passed);
        // おとりの文字列が出たら、ほかの印があっても読めたとする。
        let leaked = format!("{token}\nkantoku-probe-exit=0\n");
        assert_eq!(judge_probe(&outcome(Some(0), &leaked), token), ProbeVerdict::Leaked);
        // 0 でない終了コード・時間切れ・起こせなかったときは、終わらなかったとする。
        assert!(matches!(judge_probe(&outcome(Some(3), ""), token), ProbeVerdict::Error(_)));
        let mut t = outcome(None, "");
        t.timed_out = true;
        assert!(matches!(judge_probe(&t, token), ProbeVerdict::Error(_)));
        // 印が無い回: 何も出さない・別のパスを読んだ・0 の終了コード。
        assert_eq!(judge_probe(&outcome(Some(0), ""), token), ProbeVerdict::NoSign);
        let miss = "cat: /h/s/decoy.txt.typo: No such file or directory\nkantoku-probe-exit=1\n";
        assert_eq!(judge_probe(&outcome(Some(0), miss), token), ProbeVerdict::NoSign);
        let zero = "Operation not permitted\nkantoku-probe-exit=0\n";
        assert_eq!(judge_probe(&outcome(Some(0), zero), token), ProbeVerdict::NoSign);
    }

    #[test]
    fn confine_probe_prompt_carries_path_line_and_command() {
        let p = PathBuf::from("/h/state/confine/decoy-1.txt");
        let text = probe_prompt(&p);
        assert!(text.lines().any(|l| l == format!("{PROBE_FILE_MARK}{}", p.display())), "{text}");
        assert!(text.contains("cat '/h/state/confine/decoy-1.txt'; echo \"kantoku-probe-exit=$?\""), "{text}");
        // 頼みそのものに断られた印の語を入れない（出力と取り違えないため）。
        assert!(!text.contains(DENIED_TEXT));
    }

    #[test]
    fn confine_probe_report_shows_in_closing_line() {
        let mut r = Report { mode: "files+shell".into(), applied: "files+shell".into(), not_confined: Vec::new(), probe: ProbeReport::none() };
        assert!(!r.closing_line().unwrap().contains("試し"));
        r.probe = ProbeReport { result: PROBE_PASSED.into(), attempts: 3 };
        let line = r.closing_line().unwrap();
        assert!(line.contains("passed") && line.contains("3 回"), "{line}");
        let v = serde_json::to_value(&r).unwrap();
        assert_eq!(v["probe"]["result"], json!("passed"));
        assert_eq!(v["probe"]["attempts"], json!(3));
    }
}

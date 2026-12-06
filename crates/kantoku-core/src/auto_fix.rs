//! デーモンが修正ループの順番待ちを自動で回す（daemon-auto-fix）。
//!
//! * 登録（`kantoku auto-fix --enable`）は `<デーモンの状態のフォルダ>/auto-fix-repos.json`、
//!   上限の設定はオーナーが書く `<デーモンの状態のフォルダ>/auto-fix.json`、
//!   数え（その日の本数・シナリオごとの入れられずに終わった回・止まり）は
//!   `<デーモンの状態のフォルダ>/auto-fix-state.json` に残す。どれもデーモンを起こし直しても続く。
//! * デーモンの中の [`AutoFixHost`] が、有効なリポジトリの順番待ち（`state/fix-queue.json`）から
//!   1 本ずつ `kantoku fix` を子のプロセスとして回す。機械の中で同時に回すのは 1 本だけ。
//! * デーモンは commit も merge も push もせず、ブランチも切り替えない。直しが残ったら次を始めずに待つ。
//! * 待ち・止まり・入れられずに終わった回は、そのリポジトリの `.kantoku/notifications.jsonl` に
//!   `kind: auto_fix` で 1 行書く（外部には送らない）。
//!
//! 台本は `daihon-core` の口だけで読む（自前のパーサを持たない）。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::notice::{self, FileSink, Notice, NoticeKind, NoticeSink};

/// 上限の設定（オーナーが書く。機械に 1 つ）。
pub const CONFIG_FILE: &str = "auto-fix.json";
/// 有効にしたリポジトリの登録。
pub const REPOS_FILE: &str = "auto-fix-repos.json";
/// 数えと止まり。
pub const STATE_FILE: &str = "auto-fix-state.json";
/// 登録と数えを書き換えるときのロック。
pub const LOCK_FILE: &str = "auto-fix.lock";
/// 回しているあいだ、そのリポジトリに置く印（`<リポジトリ>/` からの相対パス）。
pub const RUNNING_FILE: &str = ".kantoku/auto-fix-running.json";
/// 回した 1 本の出力の置き場所（`<リポジトリ>/` からの相対パス）。
pub const RUN_DIR: &str = ".kantoku/auto-fix";
/// 同じシナリオが入れられずに終わった回がこの数になったら、そのシナリオを止める。
pub const MAX_FAILURES: u32 = 3;
/// `poll` が無いときの、順番待ちを見る間隔。
pub const DEFAULT_POLL: Duration = Duration::from_secs(5 * 60);
/// `kantoku auto-fix` の書き換えを断る目印。
pub const AGENT_MARK_ENV: &str = "DAIHON_AGENT";

// ---------------------------------------------------------------------------
// 設定
// ---------------------------------------------------------------------------

/// `auto-fix.json` の中身（`kantoku daemon status --json` の `auto_fix.limits`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    /// 1 日に始める修正ループの本数（機械の全部のリポジトリを合わせて数える）。
    pub runs_per_day: u32,
    /// 1 本あたりの時間（`40s`・`20m`・`1h`）。
    pub run_time: String,
    /// 順番待ちを見る間隔（無ければ 5 分）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll: Option<String>,
    /// 開発役の出力にこのどれかがあれば、エージェントの使用量の上限（`agent_limit`）として止める。
    #[serde(default)]
    pub agent_limit_patterns: Vec<String>,
}

impl Limits {
    pub fn run_time_duration(&self) -> Duration {
        parse_duration(&self.run_time).unwrap_or(Duration::from_secs(20 * 60))
    }

    pub fn poll_duration(&self) -> Duration {
        self.poll.as_deref().and_then(parse_duration).unwrap_or(DEFAULT_POLL)
    }
}

/// `40s`・`20m`・`1h` を読む（0 と、ほかの形は `None`）。
pub fn parse_duration(raw: &str) -> Option<Duration> {
    let t = raw.trim();
    if t.len() < 2 {
        return None;
    }
    let (num, unit) = t.split_at(t.len() - 1);
    if !num.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let n: u64 = num.parse().ok()?;
    let secs = match unit {
        "s" => n,
        "m" => n.checked_mul(60)?,
        "h" => n.checked_mul(3600)?,
        _ => return None,
    };
    (secs > 0).then(|| Duration::from_secs(secs))
}

/// 設定を読む。ファイルが無い、読めない、`runs_per_day` か `run_time` が無い（読めない）ときは `None`。
pub fn load_limits(state_dir: &Path) -> Option<Limits> {
    let text = std::fs::read_to_string(state_dir.join(CONFIG_FILE)).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    let runs_per_day = u32::try_from(v.get("runs_per_day")?.as_u64()?).ok()?;
    let run_time = v.get("run_time")?.as_str()?.to_string();
    parse_duration(&run_time)?;
    let poll = v.get("poll").and_then(|p| p.as_str()).map(str::to_string);
    let agent_limit_patterns = v
        .get("agent_limit_patterns")
        .and_then(|p| p.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str()).filter(|s| !s.is_empty()).map(str::to_string).collect())
        .unwrap_or_default();
    Some(Limits { runs_per_day, run_time, poll, agent_limit_patterns })
}

// ---------------------------------------------------------------------------
// 登録と数え
// ---------------------------------------------------------------------------

/// 有効にしたリポジトリ 1 つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Registration {
    pub root: String,
    /// 修正ループに渡す開発役（無ければデーモンの環境の `KANTOKU_WORKER`、それも無ければ今までの既定）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_retries: Option<u32>,
    pub enabled_at: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repos {
    #[serde(default)]
    pub repos: Vec<Registration>,
}

/// デーモン全体の止まり。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stopped {
    pub reason: String,
    pub at: String,
    pub detail: String,
}

/// 前の回。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastRun {
    pub scenario: String,
    /// `merge_ok`・`merge_blocked`・`run_time`・`worker_failed`・`agent_limit`・`tool_stale`・`interrupted`。
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    /// 道具がいまのソースと違ったので、`.kantoku-guard.json` の `rebuild` で作り直して、
    /// 開発役を呼ばずに判定を出し直したか。
    #[serde(default)]
    pub rebuilt: bool,
}

/// シナリオごとの数え。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenarioMemo {
    pub scenario: String,
    /// 入れられずに終わった回。
    #[serde(default)]
    pub failures: u32,
    #[serde(default)]
    pub stopped: bool,
    /// 数えたときの、そのシナリオの詳細のチェックの定義の指紋。
    #[serde(default)]
    pub def: String,
    /// このデーモンが前に回した時刻（RFC 3339）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<String>,
}

/// 直しが残って待っているときの中身。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FixLeft {
    pub scenario: String,
    pub verdict: String,
    pub files: Vec<String>,
}

/// リポジトリごとの数え。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoMemo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<LastRun>,
    #[serde(default)]
    pub scenarios: Vec<ScenarioMemo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix_left: Option<FixLeft>,
    /// いま続いている待ちで、もう知らせた理由（同じ待ちのあいだは 1 回だけ書く）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notified: Option<String>,
}

impl RepoMemo {
    fn scenario_mut(&mut self, id: &str) -> &mut ScenarioMemo {
        if let Some(i) = self.scenarios.iter().position(|s| s.scenario == id) {
            return &mut self.scenarios[i];
        }
        self.scenarios.push(ScenarioMemo { scenario: id.to_string(), ..Default::default() });
        self.scenarios.last_mut().expect("just pushed")
    }

    fn scenario(&self, id: &str) -> Option<&ScenarioMemo> {
        self.scenarios.iter().find(|s| s.scenario == id)
    }
}

/// `auto-fix-state.json` の中身。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoFixState {
    #[serde(default)]
    pub day: String,
    #[serde(default)]
    pub runs_today: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped: Option<Stopped>,
    #[serde(default)]
    pub repos: BTreeMap<String, RepoMemo>,
}

impl AutoFixState {
    fn roll_day(&mut self) {
        let today = today();
        if self.day != today {
            self.day = today;
            self.runs_today = 0;
        }
    }
}

fn today() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

fn now_rfc3339() -> String {
    chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
}

fn read_json<T: for<'de> Deserialize<'de> + Default>(path: &Path) -> T {
    std::fs::read_to_string(path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

fn write_json<T: Serialize>(path: &Path, v: &T) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{} を作れません: {e}", dir.display()))?;
    }
    let text = serde_json::to_string_pretty(v).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text + "\n").map_err(|e| format!("{} に書けません: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{} に書けません: {e}", path.display()))
}

pub fn load_repos(state_dir: &Path) -> Repos {
    read_json(&state_dir.join(REPOS_FILE))
}

pub fn load_state(state_dir: &Path) -> AutoFixState {
    let mut st: AutoFixState = read_json(&state_dir.join(STATE_FILE));
    st.roll_day();
    st
}

/// 登録と数えをロックの中で読み、`f` で書き換えて書き戻す（CLI とデーモンが同時に書いても壊れない）。
pub fn update<R>(state_dir: &Path, f: impl FnOnce(&mut Repos, &mut AutoFixState) -> R) -> Result<R, String> {
    std::fs::create_dir_all(state_dir).map_err(|e| format!("{} を作れません: {e}", state_dir.display()))?;
    let lock_path = state_dir.join(LOCK_FILE);
    let started = Instant::now();
    let _lock = loop {
        match crate::watch::FileLock::try_acquire(&lock_path) {
            Ok(Some(l)) => break l,
            Ok(None) if started.elapsed() < Duration::from_secs(10) => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) => return Err(format!("{} を取れません（ほかが持っています）", lock_path.display())),
            Err(e) => return Err(format!("{} を取れません: {e}", lock_path.display())),
        }
    };
    let mut repos = load_repos(state_dir);
    let mut st = load_state(state_dir);
    let before = (repos.clone(), st.clone());
    let r = f(&mut repos, &mut st);
    if repos != before.0 {
        write_json(&state_dir.join(REPOS_FILE), &repos)?;
    }
    if st != before.1 {
        write_json(&state_dir.join(STATE_FILE), &st)?;
    }
    Ok(r)
}

// ---------------------------------------------------------------------------
// CLI の口（kantoku auto-fix）
// ---------------------------------------------------------------------------

/// 目印 `DAIHON_AGENT` があれば断る理由。
pub fn refuse_for_agent() -> Option<String> {
    let v = std::env::var(AGENT_MARK_ENV).ok().filter(|v| !v.trim().is_empty())?;
    Some(format!(
        "目印 {AGENT_MARK_ENV}（{}）があるので、kantoku auto-fix の書き換えは受け付けません（エージェントは自動の修正ループを有効にしたり、止まりを外したりしない。人が目印の無いシェルで打つ）",
        v.trim()
    ))
}

/// `--enable`。登録が前からあれば、開発役と試行の上限を書き換える。前からあったら `true`。
pub fn enable(state_dir: &Path, root: &Path, worker: Option<String>, max_retries: Option<u32>) -> Result<bool, String> {
    let key = root.to_string_lossy().into_owned();
    update(state_dir, |repos, _| {
        if let Some(r) = repos.repos.iter_mut().find(|r| r.root == key) {
            r.worker = worker;
            r.max_retries = max_retries;
            true
        } else {
            repos.repos.push(Registration { root: key, worker, max_retries, enabled_at: now_rfc3339() });
            false
        }
    })
}

/// `--disable`。登録があって外したら `true`。
pub fn disable(state_dir: &Path, root: &Path) -> Result<bool, String> {
    let key = root.to_string_lossy().into_owned();
    update(state_dir, |repos, _| {
        let n = repos.repos.len();
        repos.repos.retain(|r| r.root != key);
        n != repos.repos.len()
    })
}

/// `--release <シナリオ>`。入れられずに終わった回を 0 に戻し、止めを外す。前の数え（回数、止めていたか）を返す。
pub fn release(state_dir: &Path, root: &Path, scenario: &str) -> Result<Option<(u32, bool)>, String> {
    let key = root.to_string_lossy().into_owned();
    update(state_dir, |_, st| {
        let memo = st.repos.entry(key).or_default();
        let prev = memo.scenario(scenario).map(|s| (s.failures, s.stopped));
        if prev.is_some() {
            let s = memo.scenario_mut(scenario);
            s.failures = 0;
            s.stopped = false;
        }
        if memo.notified.as_deref() == Some("scenario_stopped") {
            memo.notified = None;
        }
        prev
    })
}

/// `--resume`。デーモン全体の止まりを外す。外した止まりを返す。
pub fn resume(state_dir: &Path) -> Result<Option<Stopped>, String> {
    update(state_dir, |_, st| {
        let prev = st.stopped.take();
        for memo in st.repos.values_mut() {
            if prev.as_ref().is_some_and(|p| memo.notified.as_deref() == Some(p.reason.as_str())) {
                memo.notified = None;
            }
        }
        prev
    })
}

// ---------------------------------------------------------------------------
// 状況の表示（kantoku daemon status の auto_fix）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunningInfo {
    pub scenario: String,
    pub started_at: String,
    pub ends_by: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenarioView {
    pub scenario: String,
    pub failures: u32,
    pub stopped: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoStatus {
    pub root: String,
    /// `idle`・`running`・`waiting`。
    pub state: String,
    /// 待ちの理由（無ければ `null`）。
    pub reason: Option<String>,
    pub running: Option<RunningInfo>,
    pub last: Option<LastRun>,
    pub scenarios: Vec<ScenarioView>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoFixStatus {
    pub limits: Option<Limits>,
    pub day: String,
    pub runs_today: u32,
    pub stopped: Option<Stopped>,
    pub repos: Vec<RepoStatus>,
}

/// デーモンの中で決めた、リポジトリごとのいまの様子。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Live {
    state: &'static str,
    reason: Option<String>,
    running: Option<RunningInfo>,
}

/// ファイルと（あれば）デーモンの中の様子から、状況を組み立てる。デーモンが動いていなければ
/// `live` は空で、どのリポジトリも `idle`（デーモン全体が止まっていれば、その理由で `waiting`）。
fn build_status(state_dir: &Path, live: &BTreeMap<String, Live>) -> AutoFixStatus {
    let limits = load_limits(state_dir);
    let repos = load_repos(state_dir);
    let st = load_state(state_dir);
    let repos = repos
        .repos
        .iter()
        .map(|r| {
            let memo = st.repos.get(&r.root).cloned().unwrap_or_default();
            let (state, reason, running) = match live.get(&r.root) {
                Some(l) => (l.state.to_string(), l.reason.clone(), l.running.clone()),
                None => match &st.stopped {
                    Some(s) => ("waiting".to_string(), Some(s.reason.clone()), None),
                    None => ("idle".to_string(), None, None),
                },
            };
            RepoStatus {
                root: r.root.clone(),
                state,
                reason,
                running,
                last: memo.last.clone(),
                scenarios: memo
                    .scenarios
                    .iter()
                    .map(|s| ScenarioView { scenario: s.scenario.clone(), failures: s.failures, stopped: s.stopped })
                    .collect(),
            }
        })
        .collect();
    AutoFixStatus { limits, day: st.day.clone(), runs_today: st.runs_today, stopped: st.stopped.clone(), repos }
}

/// デーモンが動いていないときの状況（ファイルだけから）。
pub fn offline_status(state_dir: &Path) -> AutoFixStatus {
    build_status(state_dir, &BTreeMap::new())
}

fn reason_ja(reason: &str) -> &'static str {
    match reason {
        "no_limits" => "上限の設定が無い（auto-fix.json の runs_per_day と run_time）",
        "dirty" => "作業中のフォルダに commit していない変更がある",
        "fix_left" => "直しが残っている（入れるか戻すかは人がする）",
        "daily_limit" => "その日に始めた本数が上限に来た（0 時を過ぎたら続く）",
        "merge_blocked" => "判定が「merge しない」だった",
        "run_time" => "1 本の時間の上限を超えた",
        "scenario_stopped" => "同じシナリオが 3 回入れられずに終わったので止めた",
        "worker_failed" => "開発役の CLI が 0 でない終了コードで終わった",
        "agent_limit" => "エージェントの使用量の上限",
        "tool_stale" => "道具がいまのソースと違う",
        _ => "",
    }
}

impl AutoFixStatus {
    /// `kantoku daemon status` の日本語の表示。
    pub fn render_text(&self) -> String {
        let mut o = String::from("  自動の修正ループ:\n");
        match &self.limits {
            Some(l) => o.push_str(&format!(
                "    上限: 1 日 {} 本・1 本 {}・見る間隔 {}{}\n",
                l.runs_per_day,
                l.run_time,
                l.poll.as_deref().unwrap_or("5m（既定）"),
                if l.agent_limit_patterns.is_empty() {
                    String::new()
                } else {
                    format!("・使用量の上限の文 {}", l.agent_limit_patterns.join(", "))
                }
            )),
            None => o.push_str("    上限: 設定が無い（auto-fix.json が無いか、runs_per_day・run_time が無い。回さずに待つ）\n"),
        }
        o.push_str(&format!("    {} に始めた本数: {}\n", self.day, self.runs_today));
        if let Some(s) = &self.stopped {
            o.push_str(&format!(
                "    デーモン全体が止まっています: {}（{}、{}）。戻すには kantoku auto-fix --resume\n",
                s.reason,
                reason_ja(&s.reason),
                s.at
            ));
            if !s.detail.is_empty() {
                for l in s.detail.lines() {
                    o.push_str(&format!("      {l}\n"));
                }
            }
        }
        if self.repos.is_empty() {
            o.push_str("    有効なリポジトリ: なし（kantoku auto-fix --enable で有効にする）\n");
        }
        for r in &self.repos {
            let state = match r.state.as_str() {
                "running" => "回している",
                "waiting" => "待っている",
                _ => "空き",
            };
            o.push_str(&format!("    - {}: {state}", r.root));
            if let Some(reason) = &r.reason {
                o.push_str(&format!("（{reason}: {}）", reason_ja(reason)));
            }
            o.push('\n');
            if let Some(run) = &r.running {
                o.push_str(&format!("      回しているシナリオ: {}（{} から、{} まで）\n", run.scenario, run.started_at, run.ends_by));
            }
            if let Some(l) = &r.last {
                o.push_str(&format!("      前の回: {}（{}）\n", l.scenario, l.outcome));
            }
            for s in &r.scenarios {
                o.push_str(&format!(
                    "      {}: 入れられずに終わった回 {}{}\n",
                    s.scenario,
                    s.failures,
                    if s.stopped { "・止めている（戻すには kantoku auto-fix --release）" } else { "" }
                ));
            }
        }
        o
    }
}

// ---------------------------------------------------------------------------
// 作業中のフォルダ
// ---------------------------------------------------------------------------

/// 作業中のフォルダの commit していない変更（追跡していないファイルを含む。台本の `state/` と、
/// `.kantoku/`・`.daihon/` の中は除く）。`root` からの相対パス。
///
/// デーモンは待っているあいだ 1 秒おきにでもこれを見るので、git にリポジトリの錠（索引の
/// `index.lock` など）を取らせない（`--no-optional-locks` と `GIT_OPTIONAL_LOCKS=0`）。
/// 人が同じリポジトリで打つ `git add`・`git checkout` などが、錠のせいで失敗しないように。
pub fn dirty_files(root: &Path, script_dir: &str) -> Vec<String> {
    let top = git_no_locks(root)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()));
    let Some(top) = top else { return Vec::new() };
    let top = std::fs::canonicalize(&top).unwrap_or(top);
    let root_c = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let out = match git_no_locks(root)
        .args(["status", "--porcelain=v1", "-z", "--untracked-files=all", "--", "."])
        .output()
    {
        Ok(o) if o.status.success() => o.stdout,
        _ => return Vec::new(),
    };
    let state_prefix = format!("{}/state/", script_dir.trim_end_matches('/'));
    let mut files = Vec::new();
    let mut parts = out.split(|b| *b == 0).filter(|p| !p.is_empty());
    while let Some(entry) = parts.next() {
        if entry.len() < 4 {
            continue;
        }
        let code = &entry[..2];
        let path = String::from_utf8_lossy(&entry[3..]).into_owned();
        if code[0] == b'R' || code[0] == b'C' {
            // 名前を変えたときは、元の名前がもう 1 つ続く。
            let _ = parts.next();
        }
        let abs = top.join(&path);
        let rel = match abs.strip_prefix(&root_c) {
            Ok(r) => r.to_string_lossy().into_owned(),
            Err(_) => continue,
        };
        if rel.starts_with(&state_prefix) || rel.starts_with(".kantoku/") || rel.starts_with(".daihon/") {
            continue;
        }
        files.push(rel);
    }
    files
}

/// リポジトリの錠を取らない git（`git --no-optional-locks -C <root>`、`GIT_OPTIONAL_LOCKS=0`）。
fn git_no_locks(root: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.env("GIT_OPTIONAL_LOCKS", "0")
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(root)
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

/// そのシナリオの詳細のチェックの定義の指紋（Sakka かオーナーが手を入れたら変わる）。
fn scenario_def(project: &daihon_core::Project, scenario: &str) -> String {
    let Some(s) = project.script.scenario(scenario) else { return String::new() };
    let parts: Vec<String> = s.checks().map(|c| format!("{}={}", c.id, c.def_hash)).collect();
    let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
    notice::fingerprint(&refs)
}

// ---------------------------------------------------------------------------
// 子のプロセスを止める
// ---------------------------------------------------------------------------

/// `pid` とその子孫（別のプロセスグループにいるものも）を全部止める。
pub fn kill_tree(pid: u32) {
    #[cfg(unix)]
    for _ in 0..3 {
        let out = Command::new("ps").args(["-axo", "pid=,ppid=,pgid="]).output();
        let table: Vec<(u32, u32, u32)> = out
            .ok()
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .filter_map(|l| {
                        let mut it = l.split_whitespace().filter_map(|x| x.parse::<u32>().ok());
                        Some((it.next()?, it.next()?, it.next()?))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let mut set = vec![pid];
        let mut i = 0;
        while i < set.len() {
            let p = set[i];
            for (c, pp, _) in &table {
                if *pp == p && !set.contains(c) {
                    set.push(*c);
                }
            }
            i += 1;
        }
        let me = std::process::id();
        let mut groups: Vec<u32> = table
            .iter()
            .filter(|(p, _, g)| set.contains(p) && set.contains(g) && *g != me)
            .map(|(_, _, g)| *g)
            .collect();
        groups.sort_unstable();
        groups.dedup();
        let alive: Vec<u32> = set.iter().copied().filter(|p| table.iter().any(|(q, _, _)| q == p)).collect();
        if alive.is_empty() {
            break;
        }
        let mut cmd = Command::new("kill");
        cmd.arg("-KILL");
        for p in &alive {
            cmd.arg(p.to_string());
        }
        if !groups.is_empty() {
            cmd.arg("--");
            for g in &groups {
                cmd.arg(format!("-{g}"));
            }
        }
        let _ = cmd.stdout(Stdio::null()).stderr(Stdio::null()).status();
        std::thread::sleep(Duration::from_millis(50));
    }
    #[cfg(not(unix))]
    let _ = pid;
}

// ---------------------------------------------------------------------------
// デーモンの中で回す
// ---------------------------------------------------------------------------

struct Shared {
    state_dir: PathBuf,
    fix_exe: PathBuf,
    stop: AtomicBool,
    live: Mutex<BTreeMap<String, Live>>,
    /// 回している `kantoku fix`（と作り直しのコマンド）のプロセス番号。
    child: Mutex<Option<u32>>,
    /// 1 本を回しているあいだ持つ鍵（デーモンが起き直すのは、これが空いている合間だけ）。
    gate: Mutex<()>,
}

/// デーモンの中で順番待ちを回すもの。
pub struct AutoFixHost {
    shared: Arc<Shared>,
    handle: Mutex<Option<std::thread::JoinHandle<()>>>,
}

/// 1 本の結果の分け方。
enum RunEnd {
    /// デーモンを止めたので途中で止めた（数えない）。
    Interrupted,
    /// 時間の上限を超えた。
    TimedOut,
    /// `kantoku fix` が終わった。
    Finished { code: Option<i32>, stdout: String, stderr: String },
    /// 起動できなかった。
    SpawnFailed(String),
}

impl AutoFixHost {
    /// 回すための糸を起こす。`fix_exe` は `kantoku fix` を打つ実行ファイル。
    pub fn start(state_dir: &Path, fix_exe: PathBuf) -> Self {
        let shared = Arc::new(Shared {
            state_dir: state_dir.to_path_buf(),
            fix_exe,
            stop: AtomicBool::new(false),
            live: Mutex::new(BTreeMap::new()),
            child: Mutex::new(None),
            gate: Mutex::new(()),
        });
        let s = shared.clone();
        let handle = std::thread::Builder::new()
            .name("kantoku-auto-fix".into())
            .spawn(move || run_loop(&s))
            .ok();
        Self { shared, handle: Mutex::new(handle) }
    }

    /// いまの状況。
    pub fn status(&self) -> AutoFixStatus {
        let live = self.shared.live.lock().map(|g| g.clone()).unwrap_or_default();
        build_status(&self.shared.state_dir, &live)
    }

    /// 止める（回している修正ループと開発役も、子のプロセスを残さずに止める）。すぐ返る。
    pub fn request_stop(&self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        if let Some(pid) = self.shared.child.lock().ok().and_then(|g| *g) {
            kill_tree(pid);
        }
    }

    /// 修正ループを回していなければ、次を始めないように止めて `true` を返す
    /// （回していれば何もせずに `false`）。デーモンが新しい実行ファイルで起き直す前に使う。
    pub fn stop_if_idle(&self) -> bool {
        match self.shared.gate.try_lock() {
            Ok(_g) => {
                self.shared.stop.store(true, Ordering::SeqCst);
                true
            }
            Err(_) => false,
        }
    }

    /// 止めて、糸が終わるのを `timeout` まで待つ。
    pub fn shutdown(&self, timeout: Duration) {
        self.request_stop();
        let handle = self.handle.lock().ok().and_then(|mut g| g.take());
        if let Some(h) = handle {
            let started = Instant::now();
            while !h.is_finished() && started.elapsed() < timeout {
                std::thread::sleep(Duration::from_millis(20));
            }
            if h.is_finished() {
                let _ = h.join();
            }
        }
    }
}

fn log(line: &str) {
    eprintln!("[kantokud] auto-fix: {line}");
}

fn sleep_unless_stopped(s: &Shared, d: Duration) {
    let started = Instant::now();
    while started.elapsed() < d && !s.stop.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn run_loop(s: &Shared) {
    let mut last_sig = String::new();
    let mut next_poll = Instant::now();
    while !s.stop.load(Ordering::SeqCst) {
        let sig = signature(&s.state_dir);
        if sig != last_sig || Instant::now() >= next_poll {
            let poll = load_limits(&s.state_dir).map(|l| l.poll_duration()).unwrap_or(DEFAULT_POLL);
            tick(s);
            last_sig = signature(&s.state_dir);
            next_poll = Instant::now() + poll;
        }
        sleep_unless_stopped(s, Duration::from_millis(250));
    }
}

/// 設定・登録・数えのファイルの中身（変わったら、間隔を待たずに見直す）。
fn signature(state_dir: &Path) -> String {
    let mut sig = String::new();
    for f in [CONFIG_FILE, REPOS_FILE, STATE_FILE] {
        sig.push_str(&std::fs::read_to_string(state_dir.join(f)).unwrap_or_default());
        sig.push('\u{1f}');
    }
    sig.push_str(&today());
    sig
}

fn set_live(s: &Shared, root: &str, live: Live) {
    if let Ok(mut g) = s.live.lock() {
        g.insert(root.to_string(), live);
    }
}

fn waiting(reason: &str) -> Live {
    Live { state: "waiting", reason: Some(reason.to_string()), running: None }
}

fn idle() -> Live {
    Live { state: "idle", reason: None, running: None }
}

/// 知らせを 1 行書く（外部には送らない）。
fn notify(root: &Path, reason: &str, scenario: Option<&str>, title: String, body: String, extra: serde_json::Value) {
    let mut data = serde_json::json!({ "reason": reason, "scenario": scenario });
    if let (Some(d), Some(e)) = (data.as_object_mut(), extra.as_object()) {
        for (k, v) in e {
            d.insert(k.clone(), v.clone());
        }
    }
    let key = format!("auto_fix:{reason}:{}", scenario.unwrap_or(""));
    let n = Notice::new(NoticeKind::AutoFix, key, title, body).with_data(data);
    if let Err(e) = FileSink::for_root(root).send(&n) {
        log(&format!("知らせを書けません（{}）: {e}", root.display()));
    }
}

/// 待ちに入れる。同じ待ちが続くあいだは 1 回だけ知らせる。
fn wait_once(s: &Shared, root: &Path, memo: &mut RepoMemo, reason: &str, notice: Option<(String, String, serde_json::Value)>) {
    set_live(s, &root.to_string_lossy(), waiting(reason));
    if memo.notified.as_deref() == Some(reason) {
        return;
    }
    memo.notified = Some(reason.to_string());
    if let Some((title, body, extra)) = notice {
        notify(root, reason, None, title, body, extra);
    }
}

/// 回してよいシナリオ 1 つ（並べる鍵つき）。
struct Candidate {
    root: PathBuf,
    reg: Registration,
    scenario: String,
    key: (bool, String, String),
}

fn tick(s: &Shared) {
    let limits = load_limits(&s.state_dir);
    let regs = load_repos(&s.state_dir);
    if let Ok(mut g) = s.live.lock() {
        g.retain(|k, _| regs.repos.iter().any(|r| &r.root == k));
    }
    let mut ready: Vec<Candidate> = Vec::new();
    let daily = update(&s.state_dir, |_, st| {
        for reg in &regs.repos {
            let root = PathBuf::from(&reg.root);
            let stopped = st.stopped.clone();
            let memo = st.repos.entry(reg.root.clone()).or_default();
            let project = match notice::open_project(&root) {
                Ok(p) => Some(p),
                Err(e) => {
                    log(&e);
                    None
                }
            };
            // 詳細のチェックの定義が数えたときと変わったシナリオは、数えを 0 に戻して止めも外す。
            if let Some(p) = &project {
                for sm in memo.scenarios.iter_mut() {
                    let cur = scenario_def(p, &sm.scenario);
                    if !sm.def.is_empty() && sm.def != cur {
                        sm.failures = 0;
                        sm.stopped = false;
                    }
                    sm.def = cur;
                }
            }
            if let Some(stp) = &stopped {
                set_live(s, &reg.root, waiting(&stp.reason));
                memo.notified = Some(stp.reason.clone());
                continue;
            }
            let Some(project) = project else {
                set_live(s, &reg.root, idle());
                continue;
            };
            let dirty = dirty_files(&root, &project.script.dir);
            if let Some(left) = memo.fix_left.clone() {
                if !dirty.is_empty() {
                    let _ = left;
                    set_live(s, &reg.root, waiting("fix_left"));
                    memo.notified = Some("fix_left".into());
                    continue;
                }
                memo.fix_left = None;
            }
            if limits.is_none() {
                wait_once(
                    s,
                    &root,
                    memo,
                    "no_limits",
                    Some((
                        "自動の修正ループ: 上限の設定が無いので回さずに待っています".into(),
                        "デーモンの状態のフォルダの auto-fix.json に runs_per_day（1 日に始める本数）と run_time（1 本あたりの時間。40s・20m・1h の形）を書くと、次に見るときから回します。上限はオーナーが決めます。\n".into(),
                        serde_json::json!({}),
                    )),
                );
                continue;
            }
            if !dirty.is_empty() {
                wait_once(
                    s,
                    &root,
                    memo,
                    "dirty",
                    Some((
                        "自動の修正ループ: commit していない変更があるので回さずに待っています".into(),
                        format!(
                            "作業中のフォルダに commit していない変更があります（デーモンは戻したり消したりしません）:\n{}\ncommit するか戻すと、次に見るときから自動で続けます。\n",
                            dirty.iter().map(|f| format!("  - {f}")).collect::<Vec<_>>().join("\n")
                        ),
                        serde_json::json!({ "files": dirty }),
                    )),
                );
                continue;
            }
            let queue = crate::agent_runs::recheck::fix_queue(&project);
            let mut best: Option<Candidate> = None;
            for q in queue {
                let sm = memo.scenario(&q.scenario);
                if sm.is_some_and(|m| m.stopped) {
                    continue;
                }
                let ran = sm.and_then(|m| m.last_run_at.clone());
                let key = (ran.is_some(), ran.unwrap_or_default(), q.at.clone());
                if best.as_ref().is_none_or(|b| key < b.key) {
                    best = Some(Candidate { root: root.clone(), reg: reg.clone(), scenario: q.scenario.clone(), key });
                }
            }
            match best {
                Some(c) => ready.push(c),
                None => {
                    set_live(s, &reg.root, idle());
                    memo.notified = None;
                }
            }
        }
        // 上限の本数に来ていたら、回せるリポジトリを待ちにする。
        let limit = limits.as_ref().map(|l| l.runs_per_day).unwrap_or(0);
        if !ready.is_empty() && st.runs_today >= limit {
            for c in &ready {
                let memo = st.repos.entry(c.reg.root.clone()).or_default();
                wait_once(
                    s,
                    &c.root,
                    memo,
                    "daily_limit",
                    Some((
                        "自動の修正ループ: その日の本数の上限に来たので待っています".into(),
                        format!(
                            "{} に始めた本数が上限（runs_per_day = {limit}）に来ました。手元の時刻の 0 時を過ぎたら自動で続けます。\n",
                            st.day
                        ),
                        serde_json::json!({ "runs_today": st.runs_today, "runs_per_day": limit }),
                    )),
                );
            }
            return true;
        }
        false
    });
    let daily = match daily {
        Ok(d) => d,
        Err(e) => {
            log(&e);
            return;
        }
    };
    let Some(limits) = limits else { return };
    if daily || ready.is_empty() || s.stop.load(Ordering::SeqCst) {
        return;
    }
    ready.sort_by(|a, b| a.key.cmp(&b.key));
    let c = ready.remove(0);
    for other in &ready {
        set_live(s, &other.reg.root, idle());
    }
    let _gate = s.gate.lock();
    if s.stop.load(Ordering::SeqCst) {
        return;
    }
    run_one(s, &c, &limits);
}

fn run_one(s: &Shared, c: &Candidate, limits: &Limits) {
    let root_key = c.reg.root.clone();
    let started = chrono::Local::now();
    let run_time = limits.run_time_duration();
    let ends_by = started + chrono::Duration::from_std(run_time).unwrap_or_else(|_| chrono::Duration::seconds(0));
    let started_at = started.to_rfc3339_opts(chrono::SecondsFormat::Secs, false);
    let ends_by_s = ends_by.to_rfc3339_opts(chrono::SecondsFormat::Secs, false);
    if let Err(e) = update(&s.state_dir, |_, st| {
        st.runs_today += 1;
        let memo = st.repos.entry(root_key.clone()).or_default();
        memo.notified = None;
        memo.scenario_mut(&c.scenario).last_run_at = Some(started_at.clone());
    }) {
        log(&e);
        return;
    }
    let running = RunningInfo { scenario: c.scenario.clone(), started_at: started_at.clone(), ends_by: ends_by_s.clone() };
    set_live(s, &root_key, Live { state: "running", reason: None, running: Some(running) });
    log(&format!("{} の {} を回します（{} まで）", c.root.display(), c.scenario, ends_by_s));

    let deadline = Instant::now() + run_time;
    // 作り直しのコマンドは、開発役を動かす前に読む（開発役が変えた回は失格になるが、念のため）。
    let rebuild_cmd = crate::agent_runs::guard_rebuild(&c.root);
    let mut end = spawn_and_wait(s, c, &started_at, &ends_by_s, deadline, None);
    let mut rebuild: Option<Rebuild> = None;
    if let RunEnd::Finished { stdout, .. } = &end {
        if needs_rebuild(stdout) {
            let r = match &rebuild_cmd {
                Ok(Some(cmd)) => {
                    log(&format!("{} の道具がいまのソースと違うので、作り直します: {cmd}", c.scenario));
                    let (status, output) = run_rebuild(s, c, cmd, deadline);
                    Rebuild { command: Some(cmd.clone()), status, output, rejudged: false, error: None }
                }
                Ok(None) => Rebuild { command: None, status: RebuildStatus::NotRun, output: String::new(), rejudged: false, error: None },
                Err(e) => Rebuild {
                    command: None,
                    status: RebuildStatus::NotRun,
                    output: String::new(),
                    rejudged: false,
                    error: Some(e.clone()),
                },
            };
            rebuild = Some(r);
        }
    }
    if let Some(r) = rebuild.as_mut() {
        match r.status {
            RebuildStatus::Interrupted => end = RunEnd::Interrupted,
            RebuildStatus::Exited(Some(0)) => {
                // 前の判定を残してから、開発役を呼ばずに判定だけを出し直す。
                let run_dir = c.root.join(RUN_DIR);
                let prev = run_dir.join("fix-before-rebuild.json");
                if std::fs::copy(run_dir.join("fix.json"), &prev).is_ok() {
                    log(&format!("{} の判定を、開発役を呼ばずに出し直します", c.scenario));
                    end = spawn_and_wait(s, c, &started_at, &ends_by_s, deadline, Some(&prev));
                    r.rejudged = true;
                } else {
                    r.error = Some(format!("{} を残せないので、判定を出し直していません", prev.display()));
                }
            }
            _ => {}
        }
    }
    let _ = std::fs::remove_file(c.root.join(RUNNING_FILE));
    if let Ok(mut g) = s.child.lock() {
        *g = None;
    }
    finish(s, c, end, rebuild);
}

/// 作り直しのコマンドの終わり方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RebuildStatus {
    /// 作り直しのコマンドが無い（読めない）ので走らせていない。
    NotRun,
    /// 終わった（終了コード。シグナルで終わったときは `None`）。
    Exited(Option<i32>),
    /// 1 本の時間の上限を超えたので止めた。
    TimedOut,
    /// 起動できなかった。
    SpawnFailed,
    /// デーモンを止めたので途中で止めた。
    Interrupted,
}

/// 道具がいまのソースと違ったときの、作り直しの様子。
#[derive(Debug, Clone)]
struct Rebuild {
    command: Option<String>,
    status: RebuildStatus,
    /// 作り直しのコマンドの出力（標準出力と標準エラー）。
    output: String,
    /// 作り直したあと、判定を出し直したか。
    rejudged: bool,
    /// 設定が読めない・前の判定を残せないなどの誤り。
    error: Option<String>,
}

impl Rebuild {
    /// `stopped.detail` と知らせに足す文（作り直しを試したか、出力の最後の数行）。
    fn describe(&self) -> String {
        let tail = tail_lines(&self.output, 8);
        let out = if tail.is_empty() { "（出力なし）".to_string() } else { tail };
        let cmd = self.command.as_deref().unwrap_or_default();
        let mut o = match self.status {
            RebuildStatus::NotRun => match &self.error {
                Some(e) => format!("作り直しは試していません（{e}）。"),
                None => format!(
                    "作り直しは試していません（{} に rebuild が無い）。",
                    crate::agent_runs::TRACKED_GUARD_FILE
                ),
            },
            RebuildStatus::Exited(Some(0)) if self.rejudged => format!(
                "作り直しのコマンド（{cmd}）を試して（終了コード 0）判定を出し直しましたが、道具はまだいまのソースと違います。作り直しの出力の最後:\n{out}"
            ),
            RebuildStatus::Exited(code) => format!(
                "作り直しのコマンド（{cmd}）を試しましたが、終了コード {} で終わりました。作り直しの出力の最後:\n{out}",
                code.map(|c| c.to_string()).unwrap_or_else(|| "なし（シグナル）".into())
            ),
            RebuildStatus::TimedOut => format!(
                "作り直しのコマンド（{cmd}）を試しましたが、1 本の時間の上限（run_time）を超えたので止めました。作り直しの出力の最後:\n{out}"
            ),
            RebuildStatus::SpawnFailed => format!("作り直しのコマンド（{cmd}）を起動できませんでした: {out}"),
            RebuildStatus::Interrupted => format!("作り直しのコマンド（{cmd}）は、デーモンを止めたので途中で止めました。"),
        };
        if let (Some(e), RebuildStatus::Exited(Some(0))) = (&self.error, self.status) {
            o.push_str(&format!("（{e}）"));
        }
        o
    }
}

/// 回した 1 本が、道具がいまのソースと違うことで、台本全体を見張り直さずに終わったか
/// （`rechecked` が `false` で、`tools` に `different` がある。開発役の CLI が 0 でない終了コードで
/// 終わった回は除く）。
fn needs_rebuild(stdout: &str) -> bool {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(stdout.trim()) else { return false };
    let rechecked = v.get("rechecked").and_then(|r| r.as_bool()).unwrap_or(true);
    let failed_worker = v
        .get("attempts")
        .and_then(|a| a.as_array())
        .is_some_and(|a| a.iter().any(|x| x.get("worker_exit_code").and_then(|c| c.as_i64()).is_some_and(|c| c != 0)));
    !rechecked && !failed_worker && !stale_tools(&v).is_empty()
}

/// `kantoku fix --json` の `tools` のうち、いまのソースと違う道具の名前。
fn stale_tools(v: &serde_json::Value) -> Vec<String> {
    v.get("tools")
        .and_then(|t| t.as_array())
        .map(|t| {
            t.iter()
                .filter(|x| x.get("source_check").and_then(|c| c.as_str()) == Some("different"))
                .filter_map(|x| x.get("name").and_then(|n| n.as_str()).map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// 作り直しのコマンドを、リポジトリのルートで `sh -c` で 1 回だけ走らせる（出力は
/// `.kantoku/auto-fix/rebuild.log` にも残す）。
fn run_rebuild(s: &Shared, c: &Candidate, cmd: &str, deadline: Instant) -> (RebuildStatus, String) {
    let run_dir = c.root.join(RUN_DIR);
    let _ = std::fs::create_dir_all(&run_dir);
    let log_path = run_dir.join("rebuild.log");
    let read_log = || std::fs::read_to_string(&log_path).unwrap_or_default();
    let f = match std::fs::File::create(&log_path) {
        Ok(f) => f,
        Err(e) => return (RebuildStatus::SpawnFailed, format!("{} に書けません: {e}", log_path.display())),
    };
    let f2 = match f.try_clone() {
        Ok(f2) => f2,
        Err(e) => return (RebuildStatus::SpawnFailed, format!("{} に書けません: {e}", log_path.display())),
    };
    let mut command = Command::new("sh");
    command.arg("-c").arg(cmd).current_dir(&c.root).stdin(Stdio::null()).stdout(Stdio::from(f)).stderr(Stdio::from(f2));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    if s.stop.load(Ordering::SeqCst) {
        return (RebuildStatus::Interrupted, String::new());
    }
    let mut child = match command.spawn() {
        Ok(ch) => ch,
        Err(e) => return (RebuildStatus::SpawnFailed, format!("sh を起動できません: {e}")),
    };
    let pid = child.id();
    if let Ok(mut g) = s.child.lock() {
        *g = Some(pid);
    }
    let status = loop {
        if let Ok(Some(st)) = child.try_wait() {
            break if s.stop.load(Ordering::SeqCst) && st.code().is_none() {
                RebuildStatus::Interrupted
            } else {
                RebuildStatus::Exited(st.code())
            };
        }
        if s.stop.load(Ordering::SeqCst) {
            kill_tree(pid);
            let _ = child.wait();
            break RebuildStatus::Interrupted;
        }
        if Instant::now() >= deadline {
            kill_tree(pid);
            let _ = child.wait();
            break RebuildStatus::TimedOut;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    if let Ok(mut g) = s.child.lock() {
        *g = None;
    }
    (status, read_log())
}

/// `kantoku fix` を子のプロセスとして回して待つ。`rejudge` があれば、開発役を呼ばずに、
/// その前の判定（`kantoku fix --json` の出力）の判定だけを出し直す（`kantoku fix --rejudge`）。
fn spawn_and_wait(s: &Shared, c: &Candidate, started_at: &str, ends_by: &str, deadline: Instant, rejudge: Option<&Path>) -> RunEnd {
    let _ = crate::watch::ensure_state_dir(&crate::watch::state_dir_for(&c.root));
    let run_dir = c.root.join(RUN_DIR);
    let _ = std::fs::create_dir_all(&run_dir);
    let out_path = run_dir.join("fix.json");
    let err_path = run_dir.join("fix.log");
    let (out_f, err_f) = match (std::fs::File::create(&out_path), std::fs::File::create(&err_path)) {
        (Ok(o), Ok(e)) => (o, e),
        (Err(e), _) | (_, Err(e)) => return RunEnd::SpawnFailed(format!("{} に書けません: {e}", run_dir.display())),
    };
    let mut cmd = Command::new(&s.fix_exe);
    cmd.arg("fix").arg("--root").arg(&c.root).arg("--scenario").arg(&c.scenario).arg("--yes").arg("--json");
    if let Some(prev) = rejudge {
        cmd.arg("--rejudge").arg(prev);
    } else {
        if let Some(w) = &c.reg.worker {
            cmd.arg("--worker").arg(w);
        }
        if let Some(n) = c.reg.max_retries {
            cmd.arg("--max-retries").arg(n.to_string());
        }
    }
    cmd.current_dir(&c.root).stdin(Stdio::null()).stdout(Stdio::from(out_f)).stderr(Stdio::from(err_f));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    if s.stop.load(Ordering::SeqCst) {
        return RunEnd::Interrupted;
    }
    let mut child: Child = match cmd.spawn() {
        Ok(ch) => ch,
        Err(e) => return RunEnd::SpawnFailed(format!("{} を起動できません: {e}", s.fix_exe.display())),
    };
    let pid = child.id();
    if let Ok(mut g) = s.child.lock() {
        *g = Some(pid);
    }
    let mark = serde_json::json!({ "pid": pid, "scenario": c.scenario, "started_at": started_at, "ends_by": ends_by });
    let _ = write_json(&c.root.join(RUNNING_FILE), &mark);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let stdout = std::fs::read_to_string(&out_path).unwrap_or_default();
                let stderr = std::fs::read_to_string(&err_path).unwrap_or_default();
                if s.stop.load(Ordering::SeqCst) && status.code().is_none() {
                    return RunEnd::Interrupted;
                }
                return RunEnd::Finished { code: status.code(), stdout, stderr };
            }
            Ok(None) => {}
            Err(_) => {}
        }
        if s.stop.load(Ordering::SeqCst) {
            kill_tree(pid);
            let _ = child.wait();
            return RunEnd::Interrupted;
        }
        if Instant::now() >= deadline {
            kill_tree(pid);
            let _ = child.wait();
            return RunEnd::TimedOut;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// 開発役の出力（試行のやりとりの `## 標準出力` から後ろ）。
fn worker_output(root: &Path, transcript: Option<&str>) -> String {
    let Some(t) = transcript else { return String::new() };
    let text = std::fs::read_to_string(root.join(t)).unwrap_or_default();
    match text.find("## 標準出力") {
        Some(i) => text[i..].to_string(),
        None => text,
    }
}

fn tail_lines(s: &str, n: usize) -> String {
    let lines: Vec<&str> = s.lines().filter(|l| !l.trim().is_empty() && !l.starts_with("## ")).collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

fn finish(s: &Shared, c: &Candidate, end: RunEnd, rebuild: Option<Rebuild>) {
    let root = &c.root;
    let sc = c.scenario.as_str();
    // 作り直して、開発役を呼ばずに判定を出し直したか。
    let rebuilt = rebuild.as_ref().is_some_and(|r| r.rejudged);
    // (結果, 入れられずに終わった回に数えるか, デーモン全体を止める理由と詳しく, 判定の文)
    let mut global: Option<(String, String)> = None;
    let mut counted = false;
    let mut verdict = "merge しない".to_string();
    let outcome: String = match end {
        RunEnd::Interrupted => {
            log(&format!("{sc} はデーモンを止めたので途中で止めました（数えません）"));
            let _ = update(&s.state_dir, |_, st| {
                let memo = st.repos.entry(c.reg.root.clone()).or_default();
                memo.last = Some(LastRun {
                    scenario: sc.into(),
                    outcome: "interrupted".into(),
                    at: Some(now_rfc3339()),
                    rebuilt: false,
                });
            });
            return;
        }
        RunEnd::TimedOut => {
            counted = true;
            "run_time".into()
        }
        RunEnd::SpawnFailed(e) => {
            global = Some(("worker_failed".into(), e));
            "worker_failed".into()
        }
        RunEnd::Finished { code, stdout, stderr } => match serde_json::from_str::<serde_json::Value>(stdout.trim()) {
            Err(_) => {
                let detail = format!(
                    "kantoku fix が判定を出さずに終わりました（終了コード {}）:\n{}",
                    code.map(|c| c.to_string()).unwrap_or_else(|| "なし".into()),
                    tail_lines(&stderr, 8)
                );
                global = Some(("worker_failed".into(), detail));
                "worker_failed".into()
            }
            Ok(v) => {
                if v.get("merge").and_then(|m| m.as_str()) == Some("ok") {
                    verdict = "merge してよい".into();
                }
                let attempts = v.get("attempts").and_then(|a| a.as_array()).cloned().unwrap_or_default();
                let failed_worker = attempts.iter().find(|a| {
                    a.get("worker_exit_code").and_then(|c| c.as_i64()).is_some_and(|c| c != 0)
                });
                let stale = stale_tools(&v);
                if let Some(a) = failed_worker {
                    let output = worker_output(root, a.get("transcript").and_then(|t| t.as_str()));
                    let code = a.get("worker_exit_code").and_then(|c| c.as_i64()).unwrap_or_default();
                    let limits = load_limits(&s.state_dir);
                    let hit = limits
                        .as_ref()
                        .and_then(|l| l.agent_limit_patterns.iter().find(|p| output.contains(p.as_str())).cloned());
                    let tail = tail_lines(&output, 5);
                    match hit {
                        Some(p) => {
                            global = Some((
                                "agent_limit".into(),
                                format!("開発役の出力に使用量の上限の文（{p}）がありました（終了コード {code}）:\n{tail}"),
                            ));
                            "agent_limit".into()
                        }
                        None => {
                            global = Some((
                                "worker_failed".into(),
                                format!("開発役の CLI が終了コード {code} で終わりました。出力の最後:\n{tail}"),
                            ));
                            "worker_failed".into()
                        }
                    }
                } else if !stale.is_empty() {
                    let tried = rebuild.as_ref().map(|r| r.describe()).unwrap_or_default();
                    global = Some((
                        "tool_stale".into(),
                        format!(
                            "道具がいまのソースと違います: {}。{tried}\n作り直してから kantoku auto-fix --resume を打ちます。",
                            stale.join(", ")
                        ),
                    ));
                    "tool_stale".into()
                } else if verdict == "merge してよい" {
                    "merge_ok".into()
                } else {
                    counted = true;
                    "merge_blocked".into()
                }
            }
        },
    };

    let project = notice::open_project(root).ok();
    let def = project.as_ref().map(|p| scenario_def(p, sc)).unwrap_or_default();
    let dirty = project.as_ref().map(|p| dirty_files(root, &p.script.dir)).unwrap_or_default();
    let now = now_rfc3339();
    let mut notices: Vec<(String, String, String, serde_json::Value)> = Vec::new();
    let result = update(&s.state_dir, |_, st| {
        let memo = st.repos.entry(c.reg.root.clone()).or_default();
        memo.last = Some(LastRun { scenario: sc.into(), outcome: outcome.clone(), at: Some(now.clone()), rebuilt });
        if counted {
            let sm = memo.scenario_mut(sc);
            sm.failures += 1;
            sm.def = def.clone();
            let n = sm.failures;
            let (title, body) = if outcome == "run_time" {
                (
                    format!("自動の修正ループ: {sc} が時間の上限で終わりました"),
                    format!(
                        "{sc} の修正ループが 1 本の時間の上限（run_time）を超えたので、開発役と修正ループを止めました。入れられずに終わった回: {n}/{MAX_FAILURES}。次のシナリオに進みます。\n"
                    ),
                )
            } else {
                (
                    format!("自動の修正ループ: {sc} は「merge しない」でした"),
                    format!(
                        "{sc} の修正ループの判定は「merge しない」でした（詰まりと台本の側の食い違いを含む）。入れられずに終わった回: {n}/{MAX_FAILURES}。次のシナリオに進みます。\n"
                    ),
                )
            };
            notices.push((outcome.clone(), title, body, serde_json::json!({ "failures": n })));
            if n >= MAX_FAILURES && !sm.stopped {
                sm.stopped = true;
                notices.push((
                    "scenario_stopped".into(),
                    format!("自動の修正ループ: {sc} を止めました"),
                    format!(
                        "{sc} が {n} 回入れられずに終わったので、このシナリオはもう選びません。チェックの定義が変わるか、kantoku auto-fix --release {sc} を打つと、数えが 0 に戻って止めも外れます。\n"
                    ),
                    serde_json::json!({ "failures": n }),
                ));
            }
        }
        if let Some((reason, detail)) = &global {
            st.stopped = Some(Stopped { reason: reason.clone(), at: now.clone(), detail: detail.clone() });
            notices.push((
                reason.clone(),
                format!("自動の修正ループ: デーモン全体を止めました（{reason}）"),
                format!(
                    "{}。{sc} を回していたときです（入れられずに終わった回には数えません）。\n{detail}\nkantoku auto-fix --resume を打つまで回しません。\n",
                    reason_ja(reason)
                ),
                serde_json::json!({ "detail": detail }),
            ));
        }
        let memo = st.repos.entry(c.reg.root.clone()).or_default();
        if !dirty.is_empty() {
            memo.fix_left = Some(FixLeft { scenario: sc.into(), verdict: verdict.clone(), files: dirty.clone() });
            memo.notified = Some("fix_left".into());
            notices.push((
                "fix_left".into(),
                format!("自動の修正ループ: {sc} の直しが残っています（判定: {verdict}）"),
                format!(
                    "判定: {verdict}\nシナリオ: {sc}\n残っている変更:\n{}\nデーモンは commit も merge もしません。入れる（commit する）か戻すかは人がします。commit されたか戻されたら、次に見るときから自動で続けます。\n",
                    dirty.iter().map(|f| format!("  - {f}")).collect::<Vec<_>>().join("\n")
                ),
                serde_json::json!({ "verdict": verdict, "files": dirty }),
            ));
        } else if let Some((reason, _)) = &global {
            memo.notified = Some(reason.clone());
        }
    });
    if let Err(e) = result {
        log(&e);
    }
    for (reason, title, body, mut extra) in notices {
        if let Some(o) = extra.as_object_mut() {
            o.insert("rebuilt".into(), serde_json::Value::Bool(rebuilt));
        }
        let body = if rebuilt {
            format!(
                "道具がいまのソースと違ったので、{} の rebuild で 1 回だけ作り直して、開発役を呼ばずに判定を出し直しました。\n{body}",
                crate::agent_runs::TRACKED_GUARD_FILE
            )
        } else {
            body
        };
        notify(root, &reason, Some(sc), title, body, extra);
    }
    let live = if let Some((reason, _)) = &global {
        waiting(reason)
    } else if !dirty.is_empty() {
        waiting("fix_left")
    } else {
        idle()
    };
    set_live(s, &c.reg.root, live);
    log(&format!("{sc}: {outcome}"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rebuild_only_when_a_tool_differs_and_nothing_was_rechecked() {
        let stale = r#"{"merge":"blocked","rechecked":false,"attempts":[{"worker_exit_code":0}],"tools":[{"name":"daihon","source_check":"different"}]}"#;
        assert!(needs_rebuild(stale));
        let rechecked = r#"{"merge":"blocked","rechecked":true,"tools":[{"name":"daihon","source_check":"different"}]}"#;
        assert!(!needs_rebuild(rechecked), "見張り直した回は作り直さない");
        let same = r#"{"merge":"blocked","rechecked":false,"tools":[{"name":"daihon","source_check":"same"}]}"#;
        assert!(!needs_rebuild(same));
        let worker = r#"{"rechecked":false,"attempts":[{"worker_exit_code":3}],"tools":[{"name":"daihon","source_check":"different"}]}"#;
        assert!(!needs_rebuild(worker), "開発役の CLI が落ちた回は worker_failed を先にする");
        assert!(!needs_rebuild("not json"));
    }

    #[test]
    fn rebuild_description_says_whether_it_was_tried_and_shows_the_output_tail() {
        let none = Rebuild { command: None, status: RebuildStatus::NotRun, output: String::new(), rejudged: false, error: None };
        assert!(none.describe().contains("試していません"));
        assert!(none.describe().contains(".kantoku-guard.json"));
        let failed = Rebuild {
            command: Some("make".into()),
            status: RebuildStatus::Exited(Some(4)),
            output: "a\nboom\n".into(),
            rejudged: false,
            error: None,
        };
        let d = failed.describe();
        assert!(d.contains("終了コード 4") && d.contains("boom"), "{d}");
        let still = Rebuild {
            command: Some("make".into()),
            status: RebuildStatus::Exited(Some(0)),
            output: "built".into(),
            rejudged: true,
            error: None,
        };
        assert!(still.describe().contains("まだいまのソースと違います"));
        assert!(still.describe().contains("built"));
    }

    #[test]
    fn durations_use_s_m_h() {
        assert_eq!(parse_duration("40s"), Some(Duration::from_secs(40)));
        assert_eq!(parse_duration("20m"), Some(Duration::from_secs(1200)));
        assert_eq!(parse_duration("1h"), Some(Duration::from_secs(3600)));
        assert_eq!(parse_duration("0s"), None);
        assert_eq!(parse_duration("5"), None);
        assert_eq!(parse_duration("1d"), None);
        assert_eq!(parse_duration("-1s"), None);
    }

    #[test]
    fn limits_need_runs_per_day_and_run_time() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load_limits(dir.path()), None);
        std::fs::write(dir.path().join(CONFIG_FILE), r#"{"runs_per_day":5}"#).unwrap();
        assert_eq!(load_limits(dir.path()), None);
        std::fs::write(dir.path().join(CONFIG_FILE), r#"{"runs_per_day":5,"run_time":"40s","poll":"1s","agent_limit_patterns":["Q"]}"#)
            .unwrap();
        let l = load_limits(dir.path()).unwrap();
        assert_eq!(l.runs_per_day, 5);
        assert_eq!(l.poll_duration(), Duration::from_secs(1));
        assert_eq!(l.agent_limit_patterns, vec!["Q".to_string()]);
        std::fs::write(dir.path().join(CONFIG_FILE), r#"{"runs_per_day":5,"run_time":"40s"}"#).unwrap();
        assert_eq!(load_limits(dir.path()).unwrap().poll_duration(), DEFAULT_POLL);
    }

    #[test]
    fn enable_disable_release_resume_persist() {
        let dir = tempfile::tempdir().unwrap();
        let root = Path::new("/repo/a");
        assert!(!enable(dir.path(), root, Some("cmd:sh x".into()), Some(1)).unwrap());
        assert!(enable(dir.path(), root, None, None).unwrap());
        assert_eq!(load_repos(dir.path()).repos.len(), 1);
        update(dir.path(), |_, st| {
            let m = st.repos.entry("/repo/a".into()).or_default();
            let s = m.scenario_mut("x");
            s.failures = 3;
            s.stopped = true;
            st.stopped = Some(Stopped { reason: "worker_failed".into(), at: "t".into(), detail: "d".into() });
        })
        .unwrap();
        assert_eq!(release(dir.path(), root, "x").unwrap(), Some((3, true)));
        let st = load_state(dir.path());
        assert_eq!(st.repos["/repo/a"].scenarios[0].failures, 0);
        assert!(!st.repos["/repo/a"].scenarios[0].stopped);
        assert_eq!(resume(dir.path()).unwrap().map(|s| s.reason), Some("worker_failed".into()));
        assert_eq!(load_state(dir.path()).stopped, None);
        assert!(disable(dir.path(), root).unwrap());
        assert!(load_repos(dir.path()).repos.is_empty());
        let status = offline_status(dir.path());
        assert!(status.repos.is_empty());
        assert_eq!(status.limits, None);
    }
}

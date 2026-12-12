//! デーモンが修正ループの順番待ちを自動で回す（daemon-auto-fix）。
//!
//! * 登録（`kantoku auto-fix --enable`）は `<デーモンの状態のフォルダ>/auto-fix-repos.json`、
//!   上限の設定はオーナーが書く `<デーモンの状態のフォルダ>/auto-fix.json`、
//!   数え（その日の本数・シナリオごとの入れられずに終わった回・止まり）は
//!   `<デーモンの状態のフォルダ>/auto-fix-state.json` に残す。どれもデーモンを起こし直しても続く。
//! * デーモンの中の [`AutoFixHost`] が、有効なリポジトリの順番待ち（`state/fix-queue.json`）から
//!   `kantoku fix` を子のプロセスとして回す。機械の中で同時に回すのは `auto-fix.json` の `parallel` 本まで
//!   （無ければ 1 本ずつ。daemon-parallel）。作業中のブランチが `dev` でサブモジュールの無いリポジトリでは、
//!   行ごとに `dev` の先頭から切った作業場所（`git worktree`）で回し、登録したフォルダには触らない。
//!   `after` で直につながった行は同時に回さず、`dev` に入れるのは 1 本ずつ。
//! * 回した 1 本が直しを残したら、作業中のフォルダのブランチが `dev` でサブモジュールが無ければ、
//!   直しを `dev` から切ったシナリオごとのブランチ `auto-fix/<シナリオ>` に commit して、作業中のフォルダを
//!   `dev` の先頭に戻す（[`crate::auto_merge`]）。判定が「merge してよい」で締めの一覧が空なら、そのブランチを
//!   `dev` に早送りでない merge で入れる。締めの一覧に出たものがあれば、オーナーの判断待ち（台本の
//!   `state/findings/` の `kind: stuck` の発見。選択肢つき）にして、ページで選ばれたら次に見るときに反映する。
//! * デーモンは push せず、`main` に入れず、ブランチを切り替えず、ブランチを消さない。`dev` でない
//!   リポジトリとサブモジュールのあるリポジトリでは、今までどおり直しが残ったら次を始めずに待つ。
//! * 待ち・止まり・入れられずに終わった回は、そのリポジトリの `.kantoku/notifications.jsonl` に
//!   `kind: auto_fix` で 1 行書く（外部には送らない）。
//! * 担当のシナリオで通っていないのが、再実行用スクリプトが置かれなかったので確かめられなかった
//!   チェックだけの回は、既定では入れられずに終わった回に数えず、`script_unplaced` で 1 回だけ知らせて、
//!   台本の側の詰まりの発見を置き、Sakka が `triage.md` で仕分けるまでそのシナリオを選ばない
//!   （`auto-fix.json` の `count_unplaced` が `true` なら今までどおり数える）。
//!
//! 台本は `daihon-core` の口だけで読む（自前のパーサを持たない）。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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
/// デーモンが回す `kantoku fix` の子のプロセスに付ける目印。付いているあいだ、修正ループと
/// その中の見張りは詰まりの知らせと発見（`kind: stuck`）を出さない（回した 1 本の終わりに、
/// デーモンが数え方を決めて、知らせと発見を出す）。
pub const RUN_ENV: &str = "KANTOKU_AUTO_FIX_RUN";

/// いまのプロセスが、デーモンが回す `kantoku fix`（とその中）か（[`RUN_ENV`]）。
pub fn in_daemon_run() -> bool {
    std::env::var_os(RUN_ENV).is_some_and(|v| !v.is_empty())
}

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
    /// いま効いている上限の文。開発役の CLI がエラーとして出した文か標準エラーにこのどれかがあれば
    /// （終了コードによらず）、また終了コードが 0 でないときは残した出力の全部にあれば、エージェントの
    /// 使用量の上限（`agent_limit`）として止める。設定にキーが無ければ [`DEFAULT_AGENT_LIMIT_PATTERNS`]。
    #[serde(default)]
    pub agent_limit_patterns: Vec<String>,
    /// 上限の文がどこから来たか（`default`＝既定・`config`＝設定に書いてある）。
    #[serde(default = "default_source")]
    pub agent_limit_patterns_source: String,
    /// 担当のシナリオで通っていないのが、再実行用スクリプトが置かれなかったので確かめられなかった
    /// チェックだけの回も、入れられずに終わった回（`merge_blocked`）に数えるか。無ければ `false`
    /// （数えずに `script_unplaced` で 1 回だけ知らせ、詰まりの発見を置いて仕分けを待つ）。【仮決め】
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub count_unplaced: bool,
    /// 入れられずに終わった回が、同じシナリオの前に数えた回と同じ理由で 2 回めになったら、
    /// 3 回を待たずにその場でそのシナリオを止めるか。無ければ `true`（`false` なら今までどおり
    /// 3 回まで数え、知らせの本文で「同じ理由で <n> 回め」と言い分けるだけ）。【仮決め】
    #[serde(default = "default_true")]
    pub same_reason_stop: bool,
    /// 同時に回す修正ループの本数の上限（機械の全部のリポジトリを合わせて）。無い・整数でない・1 より
    /// 小さいときは 1（今までどおり 1 本ずつ）。書き換えたら、次に見るときから効く（daemon-parallel）。
    #[serde(default = "one")]
    pub parallel: u32,
}

fn default_true() -> bool {
    true
}

/// `auto-fix.json` の `parallel` を読む（1 以上の整数。ほかは 1）。
pub fn parse_parallel(v: Option<&serde_json::Value>) -> u32 {
    v.and_then(|p| p.as_u64()).filter(|n| *n >= 1).map(|n| u32::try_from(n).unwrap_or(u32::MAX)).unwrap_or(1)
}

/// `agent_limit_patterns` のキーが無いときの上限の文（机の上の調べからの候補で、本物の CLI ではまだ確かめていない）。
pub const DEFAULT_AGENT_LIMIT_PATTERNS: [&str; 6] = [
    "hit your limit",
    "hit your session limit",
    "hit your weekly limit",
    "hit your usage limit",
    "usage limit reached",
    "usage_limit_reached",
];

fn default_source() -> String {
    "default".into()
}

/// `text` が上限の文のどれかを含めば、その文を返す（大文字と小文字を区別しない）。
pub fn match_agent_limit<'a>(patterns: &'a [String], text: &str) -> Option<&'a str> {
    let lower = text.to_lowercase();
    patterns.iter().map(String::as_str).find(|p| !p.is_empty() && lower.contains(&p.to_lowercase()))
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
    let (agent_limit_patterns, agent_limit_patterns_source) =
        match v.get("agent_limit_patterns").and_then(|p| p.as_array()) {
            Some(a) => (
                a.iter().filter_map(|x| x.as_str()).filter(|s| !s.is_empty()).map(str::to_string).collect(),
                "config".to_string(),
            ),
            None => (DEFAULT_AGENT_LIMIT_PATTERNS.iter().map(|s| s.to_string()).collect(), default_source()),
        };
    let count_unplaced = v.get("count_unplaced").and_then(|b| b.as_bool()).unwrap_or(false);
    let same_reason_stop = v.get("same_reason_stop").and_then(|b| b.as_bool()).unwrap_or(true);
    Some(Limits {
        runs_per_day,
        run_time,
        poll,
        agent_limit_patterns,
        agent_limit_patterns_source,
        count_unplaced,
        same_reason_stop,
        parallel: parse_parallel(v.get("parallel")),
    })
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
    /// 直しが残った回は `merged`（dev に入れた）・`kept`（ブランチに残した）・`decision`（オーナーの判断待ち）・
    /// `left`（作業中のフォルダに残して待つ）。直しが残らなかった回は `merge_ok`・`merge_blocked`・
    /// `script_unplaced`・`run_time`・`worker_failed`・`agent_limit`・`tool_stale`・`interrupted`。
    pub outcome: String,
    /// 直しを残したブランチ（無ければ `null`）。
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    /// 道具がいまのソースと違ったので、`.kantoku-guard.json` の `rebuild` で作り直して、
    /// 開発役を呼ばずに判定を出し直したか。
    #[serde(default)]
    pub rebuilt: bool,
    /// 修正ループの終わりの台本の状態で、担当のシナリオの自動のチェックのうち通っていないもの
    /// （`<シナリオ>/<チェック>`。全部通っていれば空の配列）。数えなかった回（途中で止めた・
    /// オーナーの判断で入れた・台本を開けなかった）は `null`。人の確認（manual）は数えない。
    #[serde(default)]
    pub unpassed: Option<Vec<String>>,
    /// 判断を待たずに dev に入れた回の、入れた文書とテストのファイル（`path`・`kind`・`added`・`removed`）。
    /// それ以外の回は空の並び。
    #[serde(default)]
    pub doc_edits: Vec<crate::auto_merge::DocEdit>,
    /// 判断を待たずに dev に入れた回の、merge の commit の id。それ以外の回は `null`。
    #[serde(default)]
    pub merge_commit: Option<String>,
}

/// 担当のシナリオの自動のチェックのうち、台本の状態で通っていないもの（`<シナリオ>/<チェック>`）。
/// 判定の文は読まない。人の確認（manual）は数えない。
pub fn unpassed_auto_checks(project: &daihon_core::Project, scenario: &str) -> Vec<String> {
    use daihon_core::{status_report, CheckStatus, Mode};
    let report = status_report(&project.script);
    let Some(v) = report.scenario(scenario) else { return Vec::new() };
    v.steps
        .iter()
        .flat_map(|s| &s.checks)
        .filter(|c| c.mode == Mode::Auto && c.status != CheckStatus::Passed)
        .map(|c| format!("{scenario}/{}", c.id))
        .collect()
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
    /// 再実行用スクリプトが置かれなかった回に置いた詰まりの発見の id。Sakka が `triage.md` で
    /// 仕分けるまで、このシナリオは選ばない（仕分けたら消す）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unplaced_finding: Option<String>,
    /// 前に数えた「入れられずに終わった回」の理由の控え。数えが 0 に戻るときに消える。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reason: Option<FailReason>,
    /// 数えた回（数えが 0 に戻ってから）の、回の記録の場所（`.kantoku/auto-fix/runs/…json`。古い順）。
    /// 数えが 0 に戻るときに消える。止めたときに置く詰まりの発見に並べる。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub counted_runs: Vec<String>,
    /// 数えが 0 に戻ってから 1 回めの回（`first_failure`）で、調べ役が `ok` で終えた調べの要点。
    /// 同じ理由で 2 回めで止めたとき、呼び直さずにこれを発見に入れる。数えが 0 に戻るときに消える。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub investigation: Option<crate::investigate::Summary>,
}

/// 入れられずに終わった回の理由（[`ScenarioMemo::last_reason`]）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailReason {
    /// 結果の種類（`merge_blocked`・`run_time`）。
    pub outcome: String,
    /// `merge_blocked` のときの、担当のシナリオの通っていない自動のチェック（並べ替え済み）。
    /// 台本を開けなかったときは `null`（同じ理由とは言わない）。`run_time` のときは空。
    #[serde(default)]
    pub unpassed: Option<Vec<String>>,
    /// その回の時刻（RFC 3339）。
    pub at: String,
    /// 同じ理由が続いた回の数（1 から）。
    #[serde(default = "one")]
    pub streak: u32,
}

fn one() -> u32 {
    1
}

impl FailReason {
    /// 結果の種類と通っていないチェックの集まりから、理由の控えを作る（並びは問わない）。
    pub fn new(outcome: &str, unpassed: Option<&[String]>, at: &str) -> Self {
        let unpassed = if outcome == "run_time" {
            Some(Vec::new())
        } else {
            unpassed.map(|u| {
                let mut v: Vec<String> = u.to_vec();
                v.sort();
                v.dedup();
                v
            })
        };
        FailReason { outcome: outcome.to_string(), unpassed, at: at.to_string(), streak: 1 }
    }

    /// 前の回と同じ理由か（結果の種類と、通っていないチェックの集まりが同じ。数えられなかったときは違うとみなす）。
    pub fn same_as(&self, prev: &FailReason) -> bool {
        self.outcome == prev.outcome && self.unpassed.is_some() && self.unpassed == prev.unpassed
    }
}

/// 直しが残って待っているときの中身。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FixLeft {
    pub scenario: String,
    pub verdict: String,
    pub files: Vec<String>,
}

/// オーナーの判断待ち（締めの一覧に出たので dev に入れなかった直し）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decision {
    pub scenario: String,
    /// 台本の `state/findings/` に置いた発見の id。
    pub finding: String,
    /// 直しを残したブランチ。
    pub branch: String,
    /// デーモンが前に見たとき、そのブランチが状態の記録を文字で merge しない決まりで、いまの `dev` に
    /// きれいに入ったか（まだ確かめていなければ `null`）。
    #[serde(default)]
    pub merges_cleanly: Option<bool>,
    /// きれいに入らないときの、ぶつかるファイル（台本の `state/` の外。入るときは空）。
    #[serde(default)]
    pub conflicts: Vec<String>,
    /// きれいに入らないことを、もう知らせたか（判断待ちごとに 1 回だけ）。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub conflict_notified: bool,
    /// 判断待ちの発見が台本の `triage.md` で仕分けられていて（`applied` でも `declined` でも）、ページで選ばれた
    /// 記録が無いか（デーモンが見るたびに書き直す）。仕分けた発見のカードはページに出ないので、選ぶ口が無い。
    /// `kantoku auto-fix --release <シナリオ>` で外す。
    #[serde(default)]
    pub triaged: bool,
}

/// 判断待ちのシナリオを `after` で直に待っているので、回し始めないシナリオ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AfterDecision {
    pub scenario: String,
    /// 待っている、判断待ちのシナリオ。
    pub waits_for: String,
}

/// リポジトリごとの数え。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoMemo {
    /// オーナーの判断待ち（決まるまで、そのシナリオは回さない）。
    #[serde(default)]
    pub decisions: Vec<Decision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<LastRun>,
    #[serde(default)]
    pub scenarios: Vec<ScenarioMemo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix_left: Option<FixLeft>,
    /// いま続いている待ちで、もう知らせた理由（同じ待ちのあいだは 1 回だけ書く）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notified: Option<String>,
    /// 判断待ちのシナリオを `after` で直に待っているので、回し始めないシナリオ（デーモンが見るたびに書き直す）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after_decision: Vec<AfterDecision>,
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
    release_with_decisions(state_dir, root, scenario).map(|(prev, _)| prev)
}

/// [`release_with_decisions`] の結果（前の数え（回数、止めていたか）と、外した判断待ち）。
pub type Released = (Option<(u32, bool)>, Vec<Decision>);

/// `--release <シナリオ>` の全部。[`release`] のことに加えて、そのシナリオの判断待ちを外し（ブランチは残す）、
/// また回す対象に戻す。前の数えと、外した判断待ちを返す。
pub fn release_with_decisions(state_dir: &Path, root: &Path, scenario: &str) -> Result<Released, String> {
    let key = root.to_string_lossy().into_owned();
    update(state_dir, |_, st| {
        let memo = st.repos.entry(key).or_default();
        let (released, kept): (Vec<Decision>, Vec<Decision>) =
            std::mem::take(&mut memo.decisions).into_iter().partition(|d| d.scenario == scenario);
        memo.decisions = kept;
        if !released.is_empty() {
            memo.after_decision.retain(|a| a.waits_for != scenario);
        }
        let prev = release_counts(memo, scenario);
        (prev, released)
    })
}

/// 入れられずに終わった回を 0 に戻し、止めを外す。前の数え（回数、止めていたか）を返す。
fn release_counts(memo: &mut RepoMemo, scenario: &str) -> Option<(u32, bool)> {
    let prev = memo.scenario(scenario).map(|s| (s.failures, s.stopped));
    if prev.is_some() {
        let s = memo.scenario_mut(scenario);
        s.failures = 0;
        s.stopped = false;
        s.unplaced_finding = None;
        s.last_reason = None;
        s.counted_runs.clear();
        s.investigation = None;
    }
    if memo.notified.as_deref() == Some("scenario_stopped") {
        memo.notified = None;
    }
    prev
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

/// 回している回 1 つ（`kantoku daemon status --json` の `auto_fix.repos[].runs`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunView {
    pub scenario: String,
    pub started_at: String,
    pub ends_by: String,
    /// 作業場所の場所（登録したフォルダで回しているときは `null`）。
    pub worktree: Option<String>,
    /// 回し始めた時点の `dev` の先頭（元）の commit（登録したフォルダで回しているときは `null`）。
    pub base: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenarioView {
    pub scenario: String,
    pub failures: u32,
    pub stopped: bool,
    /// 再実行用スクリプトが置かれなかったので置いた詰まりの発見の id（仕分けを待っているあいだだけ）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_triage: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoStatus {
    pub root: String,
    /// `idle`・`running`・`waiting`。
    pub state: String,
    /// 待ちの理由（無ければ `null`）。
    pub reason: Option<String>,
    /// 一番早く始めた回（無ければ `null`）。
    pub running: Option<RunningInfo>,
    /// 回している回ごと（始めた順）。
    #[serde(default)]
    pub runs: Vec<RunView>,
    pub last: Option<LastRun>,
    pub scenarios: Vec<ScenarioView>,
    /// オーナーの判断待ち。
    pub decisions: Vec<Decision>,
    /// 判断待ちのシナリオを `after` で直に待っているので、回し始めないシナリオ。
    #[serde(default)]
    pub after_decision: Vec<AfterDecision>,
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
    runs: Vec<RunView>,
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
            let (state, reason, running, runs) = match live.get(&r.root) {
                Some(l) => (l.state.to_string(), l.reason.clone(), l.running.clone(), l.runs.clone()),
                None => match &st.stopped {
                    Some(s) => ("waiting".to_string(), Some(s.reason.clone()), None, Vec::new()),
                    None => ("idle".to_string(), None, None, Vec::new()),
                },
            };
            RepoStatus {
                root: r.root.clone(),
                state,
                reason,
                running,
                runs,
                last: memo.last.clone(),
                scenarios: memo
                    .scenarios
                    .iter()
                    .map(|s| ScenarioView {
                        scenario: s.scenario.clone(),
                        failures: s.failures,
                        stopped: s.stopped,
                        waiting_triage: s.unplaced_finding.clone(),
                    })
                    .collect(),
                decisions: memo.decisions.clone(),
                after_decision: memo.after_decision.clone(),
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
        "merge_blocked" => "判定が「merge しない」だったか、担当のシナリオの自動のチェックに通っていないものがあった",
        "script_unplaced" => "再実行用スクリプトが置かれなかったので確かめられなかった（数えずに、仕分けを待つ）",
        "run_time" => "1 本の時間の上限を超えた",
        "scenario_stopped" => "同じシナリオが 3 回入れられずに終わったか、同じ理由で 2 回めになったので止めた",
        "worker_failed" => "開発役の CLI が 0 でない終了コードで終わった",
        "agent_limit" => "エージェントの使用量の上限",
        "tool_stale" => "道具がいまのソースと違う",
        "merged" => "直しを dev に入れた",
        "kept" => "直しをシナリオごとのブランチに残した",
        "decision" | "owner_decision" => "締めの一覧に出たものがあるので、オーナーの判断を待っている",
        "left" => "直しを作業中のフォルダに残して待っている",
        "merge_failed" => "dev に入れられなかった",
        "requeued" => "修正ループの順番待ちに戻した",
        "merge_conflict" => "dev と製品のファイルがぶつかったので入れずに、順番待ちに戻した",
        "merge_recheck_failed" => "入れたあとの中身で見張り直すと通らないので入れずに、順番待ちに戻した",
        "decision_conflict" => "判断待ちのブランチが dev にきれいに入らない",
        "merged_by_hand" => "判断待ちのブランチが手で dev に入ったので、判断待ちを外した",
        "sakka_writing" => "Sakka が台本を書き終えるのを待っている（.kantoku/sakka-writing.json）",
        _ => "",
    }
}

impl AutoFixStatus {
    /// `kantoku daemon status` の日本語の表示。
    pub fn render_text(&self) -> String {
        let mut o = String::from("  自動の修正ループ:\n");
        match &self.limits {
            Some(l) => {
                o.push_str(&format!(
                    "    上限: 1 日 {} 本・1 本 {}・見る間隔 {}・同時に回す本数 {}{}\n",
                    l.runs_per_day,
                    l.run_time,
                    l.poll.as_deref().unwrap_or("5m（既定）"),
                    l.parallel,
                    if l.parallel == 1 { "（1 本ずつ）" } else { "" },
                ));
                o.push_str(&format!(
                    "    使用量の上限の文（{}）: {}\n",
                    if l.agent_limit_patterns_source == "config" { "設定" } else { "既定" },
                    if l.agent_limit_patterns.is_empty() {
                        "なし".to_string()
                    } else {
                        l.agent_limit_patterns.join(", ")
                    }
                ));
            }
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
            if r.runs.is_empty() {
                if let Some(run) = &r.running {
                    o.push_str(&format!("      回しているシナリオ: {}（{} から、{} まで）\n", run.scenario, run.started_at, run.ends_by));
                }
            } else {
                o.push_str(&format!("      回している回: {} 本\n", r.runs.len()));
                for run in &r.runs {
                    let place = match &run.worktree {
                        Some(w) => format!("作業場所 {w}、元 {}", run.base.as_deref().map(short).unwrap_or_default()),
                        None => "登録したフォルダ".to_string(),
                    };
                    o.push_str(&format!(
                        "      回しているシナリオ: {}（{} から、{} まで。{place}）\n",
                        run.scenario, run.started_at, run.ends_by
                    ));
                }
            }
            if let Some(l) = &r.last {
                o.push_str(&format!("      前の回: {}（{}", l.scenario, l.outcome));
                if let Some(b) = &l.branch {
                    o.push_str(&format!("、ブランチ {b}"));
                }
                o.push_str("）\n");
                if !l.doc_edits.is_empty() {
                    o.push_str(&format!(
                        "      判断を待たずに dev に入れた（merge の commit {}）: {}\n",
                        l.merge_commit.as_deref().map(short).unwrap_or_default(),
                        l.doc_edits.iter().map(|d| d.short_line()).collect::<Vec<_>>().join(", ")
                    ));
                }
                if let Some(u) = l.unpassed.as_ref().filter(|u| !u.is_empty()) {
                    o.push_str(&format!("      担当のシナリオの、通っていない自動のチェック: {}\n", u.join(", ")));
                }
            }
            for d in &r.decisions {
                if d.triaged {
                    o.push_str(&format!(
                        "      判断待ち: {}（ブランチ {}、発見 {}。発見は triage.md で仕分けたので、カードはページに出ない。外すには kantoku auto-fix --release {}）\n",
                        d.scenario, d.branch, d.finding, d.scenario
                    ));
                } else {
                    o.push_str(&format!(
                        "      判断待ち: {}（ブランチ {}、発見 {}。ページの「あなたがやること」で選ぶ）\n",
                        d.scenario, d.branch, d.finding
                    ));
                }
                if d.merges_cleanly == Some(false) {
                    o.push_str(&format!(
                        "        ブランチ {} は dev にきれいに入らない（ぶつかるファイル: {}）。dev に入れるを選ぶと、入れずに順番待ちに戻し、いまの dev から作り直す\n",
                        d.branch,
                        d.conflicts.join(", ")
                    ));
                }
            }
            for a in &r.after_decision {
                o.push_str(&format!(
                    "      {}: 判断待ちの {} を待っている（after。判断が決まるまで回し始めない）\n",
                    a.scenario, a.waits_for
                ));
            }
            for s in &r.scenarios {
                o.push_str(&format!(
                    "      {}: 入れられずに終わった回 {}{}\n",
                    s.scenario,
                    s.failures,
                    if s.stopped { "・止めている（戻すには kantoku auto-fix --release）" } else { "" }
                ));
                if let Some(f) = &s.waiting_triage {
                    o.push_str(&format!(
                        "        再実行用スクリプトが置かれなかったので、発見 {f} の仕分けを待っている（triage.md で仕分けたら、また選ぶ）\n"
                    ));
                }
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

/// 回している回 1 つ（デーモンの中）。
struct Slot {
    id: u64,
    root: String,
    scenario: String,
    started_at: String,
    ends_by: String,
    /// 作業場所（登録したフォルダで回しているときは `None`）。
    worktree: Option<String>,
    /// 回し始めた時点の `dev` の先頭（元）。
    base: Option<String>,
    /// いま回している子のプロセス（`kantoku fix`・作り直し・見張り直し）。
    pid: Option<u32>,
    /// 開発役の修正ループ（と作り直し）を回しているあいだか。ほかの回がデーモン全体を止めたとき、
    /// 子のプロセスを止めるのはこのあいだだけ（dev に入れているところは最後まで回す）。
    fixing: bool,
    /// ほかの回がデーモン全体を止めたので、この回を止める合図。
    abort: Arc<AtomicBool>,
}

struct Shared {
    state_dir: PathBuf,
    fix_exe: PathBuf,
    stop: AtomicBool,
    live: Mutex<BTreeMap<String, Live>>,
    /// 回している回（機械の全部のリポジトリを合わせて）。
    slots: Mutex<Vec<Slot>>,
    /// 回の糸（止めるときに終わるのを待つ）。
    threads: Mutex<Vec<std::thread::JoinHandle<()>>>,
    /// 回の外（判断待ちの反映）で回している子のプロセス番号。
    side_child: Mutex<Option<u32>>,
    /// 判断待ちを反映しているあいだ持つ鍵（デーモンが起き直すのは、回している回が無く、これが空いている合間だけ）。
    gate: Mutex<()>,
    /// dev に入れるのは 1 本ずつ（登録したフォルダで）。
    merging: Mutex<()>,
    next_id: AtomicU64,
}

/// 1 本の回の手綱（子のプロセスの控えと、止める合図）。
struct Ctl {
    /// 回の id（判断待ちの反映など、回の外なら `None`）。
    id: Option<u64>,
    abort: Arc<AtomicBool>,
}

impl Ctl {
    fn side() -> Self {
        Ctl { id: None, abort: Arc::new(AtomicBool::new(false)) }
    }

    /// デーモンを止めたか、ほかの回がデーモン全体を止めたか。
    fn stopped(&self, s: &Shared) -> bool {
        s.stop.load(Ordering::SeqCst) || self.abort.load(Ordering::SeqCst)
    }
}

/// 回している子のプロセスを控える（止めるときに子孫ごと止める）。
fn set_child(s: &Shared, ctl: &Ctl, pid: Option<u32>) {
    match ctl.id {
        Some(id) => {
            if let Ok(mut g) = s.slots.lock() {
                if let Some(x) = g.iter_mut().find(|x| x.id == id) {
                    x.pid = pid;
                }
            }
        }
        None => {
            if let Ok(mut g) = s.side_child.lock() {
                *g = pid;
            }
        }
    }
}

fn set_fixing(s: &Shared, ctl: &Ctl, fixing: bool) {
    if let (Some(id), Ok(mut g)) = (ctl.id, s.slots.lock()) {
        if let Some(x) = g.iter_mut().find(|x| x.id == id) {
            x.fixing = fixing;
        }
    }
}

/// デーモン全体を止める理由が `except` の回で起きたので、ほかに回している回を止める
/// （`kantoku daemon stop` で止めたときと同じく、子のプロセスを残さない）。
fn abort_others(s: &Shared, except: Option<u64>) {
    let pids: Vec<u32> = match s.slots.lock() {
        Ok(g) => g
            .iter()
            .filter(|x| Some(x.id) != except)
            .filter_map(|x| {
                x.abort.store(true, Ordering::SeqCst);
                if x.fixing {
                    x.pid
                } else {
                    None
                }
            })
            .collect(),
        Err(_) => Vec::new(),
    };
    for p in pids {
        kill_tree(p);
    }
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
            slots: Mutex::new(Vec::new()),
            threads: Mutex::new(Vec::new()),
            side_child: Mutex::new(None),
            gate: Mutex::new(()),
            merging: Mutex::new(()),
            next_id: AtomicU64::new(1),
        });
        let s = shared.clone();
        let handle = std::thread::Builder::new()
            .name("kantoku-auto-fix".into())
            .spawn(move || {
                clean_stale_worktrees(&s.state_dir);
                run_loop(&s)
            })
            .ok();
        Self { shared, handle: Mutex::new(handle) }
    }

    /// いまの状況。
    pub fn status(&self) -> AutoFixStatus {
        let live = live_with_runs(&self.shared);
        build_status(&self.shared.state_dir, &live)
    }

    /// 止める（回している修正ループと開発役も、子のプロセスを残さずに止める）。すぐ返る。
    pub fn request_stop(&self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        let mut pids: Vec<u32> = self.shared.slots.lock().map(|g| g.iter().filter_map(|x| x.pid).collect()).unwrap_or_default();
        if let Some(pid) = self.shared.side_child.lock().ok().and_then(|g| *g) {
            pids.push(pid);
        }
        for p in pids {
            kill_tree(p);
        }
    }

    /// 修正ループを回していなければ、次を始めないように止めて `true` を返す
    /// （回していれば何もせずに `false`）。デーモンが新しい実行ファイルで起き直す前に使う。
    pub fn stop_if_idle(&self) -> bool {
        let Ok(slots) = self.shared.slots.lock() else { return false };
        if !slots.is_empty() {
            return false;
        }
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
        let started = Instant::now();
        let handle = self.handle.lock().ok().and_then(|mut g| g.take());
        let mut handles: Vec<std::thread::JoinHandle<()>> = handle.into_iter().collect();
        loop {
            if let Ok(mut g) = self.shared.threads.lock() {
                handles.append(&mut g);
            }
            handles.retain(|h| !h.is_finished());
            if handles.is_empty() || started.elapsed() >= timeout {
                break;
            }
            // 止めたあとに始まった子のプロセスも止める。
            self.request_stop();
            std::thread::sleep(Duration::from_millis(20));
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

fn run_loop(s: &Arc<Shared>) {
    let mut last_sig = String::new();
    let mut last_runs = usize::MAX;
    let mut next_poll = Instant::now();
    while !s.stop.load(Ordering::SeqCst) {
        let sig = signature(&s.state_dir);
        let runs = s.slots.lock().map(|g| g.len()).unwrap_or(0);
        // 回が 1 本終わったら、間隔を待たずに次を見る。
        if sig != last_sig || runs < last_runs || Instant::now() >= next_poll {
            let poll = load_limits(&s.state_dir).map(|l| l.poll_duration()).unwrap_or(DEFAULT_POLL);
            tick(s);
            last_sig = signature(&s.state_dir);
            next_poll = Instant::now() + poll;
        }
        last_runs = s.slots.lock().map(|g| g.len()).unwrap_or(0);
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

/// デーモンの中の様子に、回している回を重ねたもの（回している回があるリポジトリは `running`）。
fn live_with_runs(s: &Shared) -> BTreeMap<String, Live> {
    let mut live = s.live.lock().map(|g| g.clone()).unwrap_or_default();
    let slots: Vec<(String, u64, RunView, RunningInfo)> = s
        .slots
        .lock()
        .map(|g| {
            g.iter()
                .map(|x| {
                    (
                        x.root.clone(),
                        x.id,
                        RunView {
                            scenario: x.scenario.clone(),
                            started_at: x.started_at.clone(),
                            ends_by: x.ends_by.clone(),
                            worktree: x.worktree.clone(),
                            base: x.base.clone(),
                        },
                        RunningInfo { scenario: x.scenario.clone(), started_at: x.started_at.clone(), ends_by: x.ends_by.clone() },
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    let mut by_root: BTreeMap<String, Vec<(u64, RunView, RunningInfo)>> = BTreeMap::new();
    for (root, id, v, r) in slots {
        by_root.entry(root).or_default().push((id, v, r));
    }
    for (root, mut runs) in by_root {
        runs.sort_by(|a, b| (a.1.started_at.as_str(), a.0).cmp(&(b.1.started_at.as_str(), b.0)));
        let l = live.entry(root).or_insert_with(idle);
        l.state = "running";
        l.running = runs.first().map(|r| r.2.clone());
        l.runs = runs.into_iter().map(|r| r.1).collect();
    }
    live
}

/// `<リポジトリ>/.kantoku/auto-fix-running.json` を、そのリポジトリで回している回に合わせて書き直す
/// （全部回し終えたら消す）。今までのキーには一番早く始めた回、`runs` には回ごとのものが入る。
fn write_running_file(s: &Shared, root: &str) {
    let me = std::process::id();
    // 回の糸が同時に書いても順が入れ替わらないように、書き終えるまで回の控えの鍵を持つ。
    let Ok(g) = s.slots.lock() else { return };
    let mut runs: Vec<(String, u64, serde_json::Value)> = {
            g.iter()
                .filter(|x| x.root == root)
                .map(|x| {
                    (
                        x.started_at.clone(),
                        x.id,
                        serde_json::json!({
                            "pid": x.pid.unwrap_or(me),
                            "scenario": x.scenario,
                            "started_at": x.started_at,
                            "ends_by": x.ends_by,
                        }),
                    )
                })
                .collect()
    };
    let path = Path::new(root).join(RUNNING_FILE);
    if runs.is_empty() {
        let _ = std::fs::remove_file(&path);
        return;
    }
    runs.sort_by(|a, b| (a.0.as_str(), a.1).cmp(&(b.0.as_str(), b.1)));
    let mut mark = runs[0].2.clone();
    mark["runs"] = serde_json::Value::Array(runs.into_iter().map(|r| r.2).collect());
    let _ = write_json(&path, &mark);
    drop(g);
}

/// 前のデーモンが落ちて残した作業場所を片づける（ブランチは残す）。
fn clean_stale_worktrees(state_dir: &Path) {
    let base = state_dir.join("auto-fix-worktrees");
    let Ok(repos) = std::fs::read_dir(&base) else { return };
    for r in repos.flatten() {
        let Ok(dirs) = std::fs::read_dir(r.path()) else { continue };
        for d in dirs.flatten() {
            let dir = d.path();
            let common = Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()));
            if let Some(common) = common {
                let _ = Command::new("git")
                    .arg("--git-dir")
                    .arg(&common)
                    .args(["worktree", "remove", "--force", "--force"])
                    .arg(&dir)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
                let _ = std::fs::remove_dir_all(&dir);
                let _ = Command::new("git")
                    .arg("--git-dir")
                    .arg(&common)
                    .args(["worktree", "prune"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
                log(&format!("前のデーモンが残した作業場所 {} を片づけました", dir.display()));
            }
        }
    }
}

fn waiting(reason: &str) -> Live {
    Live { state: "waiting", reason: Some(reason.to_string()), running: None, runs: Vec::new() }
}

fn idle() -> Live {
    Live { state: "idle", reason: None, running: None, runs: Vec::new() }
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
    /// 行ごとの作業場所で回すか（作業中のブランチが `dev` でサブモジュールが無いリポジトリ）。
    worktree: bool,
    /// 台本の一覧の `after` で直につながっている行（どちらの向きでも）。
    linked: Vec<String>,
}

/// 台本の一覧の `after` で `id` と直につながっている行（`id` が待つ行と、`id` を待つ行）。
fn after_linked(project: &daihon_core::Project, id: &str) -> Vec<String> {
    use daihon_core::script::Dependency;
    let mut out: Vec<String> = Vec::new();
    if let Some(e) = project.script.scenario(id) {
        for d in &e.after {
            if let Dependency::Scenario(x) = d {
                if !out.contains(x) {
                    out.push(x.clone());
                }
            }
        }
    }
    for e in &project.script.scenarios {
        if e.id != id && e.after.iter().any(|d| matches!(d, Dependency::Scenario(x) if x == id)) && !out.contains(&e.id) {
            out.push(e.id.clone());
        }
    }
    out
}

fn tick(s: &Arc<Shared>) {
    let limits = load_limits(&s.state_dir);
    let regs = load_repos(&s.state_dir);
    if let Ok(mut g) = s.live.lock() {
        g.retain(|k, _| regs.repos.iter().any(|r| &r.root == k));
    }
    sweep_decisions(s, &regs);
    apply_decisions(s, &regs);
    check_decisions(s, &regs);
    // いま回している回（リポジトリ・シナリオ・登録したフォルダで回しているか）。
    let running: Vec<(String, String, bool)> = s
        .slots
        .lock()
        .map(|g| g.iter().map(|x| (x.root.clone(), x.scenario.clone(), x.worktree.is_none())).collect())
        .unwrap_or_default();
    let mut ready: Vec<Candidate> = Vec::new();
    let daily_left = update(&s.state_dir, |_, st| {
        for reg in &regs.repos {
            let root = PathBuf::from(&reg.root);
            let stopped = st.stopped.clone();
            let memo = st.repos.entry(reg.root.clone()).or_default();
            // 判断待ちを after で待つシナリオは、見るたびに数え直す（待ちに入ったときは空のまま）。
            memo.after_decision.clear();
            let project = match notice::open_project(&root) {
                Ok(p) => Some(p),
                Err(e) => {
                    log(&e);
                    None
                }
            };
            // 詳細のチェックの定義が数えたときと変わったシナリオは、数えを 0 に戻して止めも外す。
            if let Some(p) = &project {
                // 再実行用スクリプトが置かれなかったので置いた発見が仕分けられたら（無くなったときも）、
                // 待ちを外して、次からまた選ぶ。
                let untriaged: Vec<&str> =
                    daihon_core::untriaged_findings(&p.script).into_iter().map(|f| f.id.as_str()).collect();
                for sm in memo.scenarios.iter_mut() {
                    if sm.unplaced_finding.as_deref().is_some_and(|f| !untriaged.contains(&f)) {
                        sm.unplaced_finding = None;
                    }
                }
                for sm in memo.scenarios.iter_mut() {
                    let cur = scenario_def(p, &sm.scenario);
                    if !sm.def.is_empty() && sm.def != cur {
                        sm.failures = 0;
                        sm.stopped = false;
                        sm.last_reason = None;
                        sm.counted_runs.clear();
                        sm.investigation = None;
                    }
                    sm.def = cur;
                }
            }
            if let Some(stp) = &stopped {
                set_live(s, &reg.root, waiting(&stp.reason));
                memo.notified = Some(stp.reason.clone());
                continue;
            }
            let busy: Vec<&str> = running.iter().filter(|r| r.0 == reg.root).map(|r| r.1.as_str()).collect();
            // 登録したフォルダで回している回があるあいだは、そのリポジトリでほかを始めない（今までどおり 1 本だけ）。
            if running.iter().any(|r| r.0 == reg.root && r.2) {
                continue;
            }
            // Sakka が台本を書いているあいだ（印の pid が動いているあいだ）は、始めずに待つ。
            // 知らせは書かず、数えもしない（次に見るとき、印が無くなるか古くなれば続ける）。印には触らない。
            if crate::sakka_writing::live(&root).is_some() {
                set_live(s, &reg.root, waiting("sakka_writing"));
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
            // 作業中のブランチが dev でサブモジュールの無いリポジトリでは、行ごとの作業場所で回す。
            let in_worktree = crate::auto_merge::eligibility(&root).is_ok();
            let queue = crate::agent_runs::recheck::fix_queue(&project);
            let deciding: Vec<String> = memo.decisions.iter().map(|d| d.scenario.clone()).collect();
            let mut after_decision: Vec<AfterDecision> = Vec::new();
            let mut found = 0usize;
            for q in queue {
                let sm = memo.scenario(&q.scenario);
                if sm.is_some_and(|m| m.stopped) {
                    continue;
                }
                // 置かれなかった回の発見を Sakka が仕分けるまでは選ばない（知らせも足さない）。
                if sm.is_some_and(|m| m.unplaced_finding.is_some()) {
                    continue;
                }
                // オーナーの判断待ちのシナリオは、決まるまで回さない。
                if memo.decisions.iter().any(|d| d.scenario == q.scenario) {
                    continue;
                }
                let linked = after_linked(&project, &q.scenario);
                // 判断待ちのシナリオと after で直につながっているシナリオ（どちらの向きでも）は、
                // 判断が決まるまで回し始めない（知らせは書かず、数えもしない）。
                if let Some(w) = linked.iter().find(|l| deciding.contains(l)) {
                    after_decision.push(AfterDecision { scenario: q.scenario.clone(), waits_for: w.clone() });
                    continue;
                }
                // 同じ行は 2 本同時に回さない。
                if busy.contains(&q.scenario.as_str()) {
                    continue;
                }
                let ran = sm.and_then(|m| m.last_run_at.clone());
                let key = (ran.is_some(), ran.unwrap_or_default(), q.at.clone());
                found += 1;
                ready.push(Candidate {
                    root: root.clone(),
                    reg: reg.clone(),
                    scenario: q.scenario.clone(),
                    key,
                    worktree: in_worktree,
                    linked,
                });
            }
            memo.after_decision = after_decision;
            if found == 0 && busy.is_empty() {
                set_live(s, &reg.root, idle());
                memo.notified = None;
            }
        }
        // 上限の本数に来ていたら、回せるリポジトリを待ちにする。
        let limit = limits.as_ref().map(|l| l.runs_per_day).unwrap_or(0);
        if !ready.is_empty() && st.runs_today >= limit {
            let mut seen: Vec<String> = Vec::new();
            for c in &ready {
                if seen.contains(&c.reg.root) {
                    continue;
                }
                seen.push(c.reg.root.clone());
                let memo = st.repos.entry(c.reg.root.clone()).or_default();
                wait_once(
                    s,
                    &c.root,
                    memo,
                    "daily_limit",
                    Some((
                        "自動の修正ループ: その日の本数の上限に来たので待っています".into(),
                        format!(
                            "{} に始めた本数が上限（runs_per_day = {limit}）に来ました。回している回は最後まで回します。手元の時刻の 0 時を過ぎたら自動で続けます。\n",
                            st.day
                        ),
                        serde_json::json!({ "runs_today": st.runs_today, "runs_per_day": limit }),
                    )),
                );
            }
            return 0;
        }
        limit.saturating_sub(st.runs_today)
    });
    let daily_left = match daily_left {
        Ok(d) => d as usize,
        Err(e) => {
            log(&e);
            return;
        }
    };
    let Some(limits) = limits else { return };
    if daily_left == 0 || ready.is_empty() || s.stop.load(Ordering::SeqCst) {
        return;
    }
    // 同時に回す本数の上限（機械の全部のリポジトリを合わせて）まで、選ぶ順に始める。
    let room = (limits.parallel as usize).saturating_sub(running.len()).min(daily_left);
    ready.sort_by(|a, b| a.key.cmp(&b.key));
    let mut taken: Vec<(String, String, bool)> = running.clone();
    let mut started = 0usize;
    for c in ready {
        if started >= room || s.stop.load(Ordering::SeqCst) {
            break;
        }
        let here: Vec<&(String, String, bool)> = taken.iter().filter(|t| t.0 == c.reg.root).collect();
        // 登録したフォルダで回すリポジトリでは、同時に回すのは 1 本だけ。
        if (!c.worktree && !here.is_empty()) || here.iter().any(|t| t.2) {
            continue;
        }
        if here.iter().any(|t| t.1 == c.scenario || c.linked.contains(&t.1)) {
            continue;
        }
        if start_run(s, &c, &limits) {
            started += 1;
            taken.push((c.reg.root.clone(), c.scenario.clone(), !c.worktree));
        }
    }
}

/// 作業場所の置き場所（`<デーモンの状態のフォルダ>/auto-fix-worktrees/<リポジトリの指紋>/<シナリオ>-<id>`）。
fn worktree_dir(s: &Shared, root: &str, scenario: &str, id: u64) -> PathBuf {
    let base = s.state_dir.join("auto-fix-worktrees");
    let _ = std::fs::create_dir_all(&base);
    let base = std::fs::canonicalize(&base).unwrap_or(base);
    let fp = notice::fingerprint(&[root]);
    let fp: String = fp.chars().filter(|c| c.is_ascii_alphanumeric()).take(12).collect();
    base.join(fp).join(format!("{scenario}-{id}"))
}

/// 行ごとの作業場所で回す 1 本の様子。
struct WorkTree {
    /// 登録したフォルダのリポジトリのルート。
    top: PathBuf,
    /// 作業場所（リポジトリのルートにあたる場所）。
    dir: PathBuf,
    /// 台本のルートの、リポジトリのルートからの場所（同じなら空）。
    root_rel: String,
    branch: String,
    /// 回し始めた時点の `dev` の先頭（元）。
    base: String,
}

impl WorkTree {
    /// 作業場所の中の、台本のルートにあたる場所（修正ループを回す場所）。
    fn work_root(&self) -> PathBuf {
        if self.root_rel.is_empty() {
            self.dir.clone()
        } else {
            self.dir.join(&self.root_rel)
        }
    }
}

/// 1 本を始める（数えて、作業場所を作り、回す糸を起こす）。始めたら `true`。
fn start_run(s: &Arc<Shared>, c: &Candidate, limits: &Limits) -> bool {
    let id = s.next_id.fetch_add(1, Ordering::SeqCst);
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
        return false;
    }
    // 行ごとの作業場所（回し始めた時点の dev の先頭から切ったブランチ）を作る。登録したフォルダには触らない。
    let mut wt: Option<WorkTree> = None;
    let mut setup_error: Option<String> = None;
    if c.worktree {
        use crate::auto_merge as am;
        match am::eligibility(&c.root) {
            Ok(top) => {
                let root_c = std::fs::canonicalize(&c.root).unwrap_or_else(|_| c.root.clone());
                let root_rel = root_c.strip_prefix(&top).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
                match am::rev_parse(&top, am::DEV_BRANCH) {
                    Some(base) => {
                        let dir = worktree_dir(s, &root_key, &c.scenario, id);
                        if let Some(parent) = dir.parent() {
                            let _ = std::fs::create_dir_all(parent);
                        }
                        match am::add_worktree(&top, &c.scenario, &base, &dir) {
                            Ok(branch) => {
                                let dir = std::fs::canonicalize(&dir).unwrap_or(dir);
                                wt = Some(WorkTree { top, dir, root_rel, branch, base });
                            }
                            Err(e) => setup_error = Some(e),
                        }
                    }
                    None => setup_error = Some("dev の先頭を読めません".into()),
                }
            }
            Err(ne) => setup_error = Some(ne.describe()),
        }
    }
    let abort = Arc::new(AtomicBool::new(false));
    {
        let Ok(mut g) = s.slots.lock() else { return false };
        if s.stop.load(Ordering::SeqCst) {
            drop(g);
            if let Some(w) = &wt {
                crate::auto_merge::remove_worktree(&w.top, &w.dir);
                let _ = crate::auto_merge::delete_branch(&w.top, &w.branch);
            }
            return false;
        }
        g.push(Slot {
            id,
            root: root_key.clone(),
            scenario: c.scenario.clone(),
            started_at: started_at.clone(),
            ends_by: ends_by_s.clone(),
            worktree: wt.as_ref().map(|w| w.work_root().to_string_lossy().into_owned()),
            base: wt.as_ref().map(|w| w.base.clone()),
            pid: None,
            fixing: true,
            abort: abort.clone(),
        });
    }
    write_running_file(s, &root_key);
    log(&format!(
        "{} の {} を回します（{} まで。{}）",
        c.root.display(),
        c.scenario,
        ends_by_s,
        match &wt {
            Some(w) => format!("作業場所 {}、ブランチ {}", w.dir.display(), w.branch),
            None => "登録したフォルダで".into(),
        }
    ));
    let cand = Candidate {
        root: c.root.clone(),
        reg: c.reg.clone(),
        scenario: c.scenario.clone(),
        key: c.key.clone(),
        worktree: c.worktree,
        linked: c.linked.clone(),
    };
    let limits = limits.clone();
    let sh = s.clone();
    let handle = std::thread::Builder::new().name(format!("kantoku-auto-fix-{id}")).spawn(move || {
        let ctl = Ctl { id: Some(id), abort };
        run_one(&sh, &cand, &limits, &ctl, &started, &started_at, wt, setup_error);
        if let Ok(mut g) = sh.slots.lock() {
            g.retain(|x| x.id != id);
        }
        write_running_file(&sh, &cand.reg.root);
    });
    match handle {
        Ok(h) => {
            if let Ok(mut g) = s.threads.lock() {
                g.retain(|h| !h.is_finished());
                g.push(h);
            }
            true
        }
        Err(e) => {
            log(&format!("回す糸を起こせません: {e}"));
            if let Ok(mut g) = s.slots.lock() {
                g.retain(|x| x.id != id);
            }
            write_running_file(s, &root_key);
            false
        }
    }
}

/// 作業場所の `.kantoku/` に修正ループが残したもの（タスク・やりとり・下書き・判定の出力・知らせ）を、
/// 登録したフォルダの `.kantoku/` に写す（作業場所を消したあとも、知らせと発見から読めるように）。
fn bring_back(work: &Path, root: &Path) {
    fn copy_tree(from: &Path, to: &Path) {
        let Ok(rd) = std::fs::read_dir(from) else { return };
        let _ = std::fs::create_dir_all(to);
        for e in rd.flatten() {
            let p = e.path();
            let q = to.join(e.file_name());
            match e.file_type() {
                Ok(t) if t.is_dir() => copy_tree(&p, &q),
                Ok(t) if t.is_file() => {
                    let _ = std::fs::copy(&p, &q);
                }
                _ => {}
            }
        }
    }
    let src = work.join(".kantoku");
    let dst = root.join(".kantoku");
    for d in ["tasks", "verify"] {
        copy_tree(&src.join(d), &dst.join(d));
    }
    for f in ["fix.json", "fix.log", "fix-before-rebuild.json", "rebuild.log"] {
        let p = work.join(RUN_DIR).join(f);
        if p.is_file() {
            let _ = std::fs::create_dir_all(root.join(RUN_DIR));
            let _ = std::fs::copy(&p, root.join(RUN_DIR).join(f));
        }
    }
    // 修正ループが作業場所に書いた知らせは、登録したフォルダの知らせに足す。
    if let Ok(text) = std::fs::read_to_string(src.join("notifications.jsonl")) {
        if !text.trim().is_empty() {
            use std::io::Write;
            let _ = std::fs::create_dir_all(&dst);
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dst.join("notifications.jsonl")) {
                let _ = f.write_all(text.as_bytes());
                if !text.ends_with('\n') {
                    let _ = f.write_all(b"\n");
                }
            }
        }
    }
}

/// 登録したフォルダの `.kantoku/` の設定（判定の控え・判定の設定など）を作業場所に写す。
fn seed_worktree(root: &Path, work: &Path) {
    let src = root.join(".kantoku");
    let dst = work.join(".kantoku");
    let _ = std::fs::create_dir_all(&dst);
    for f in ["merged-baseline.json", "judge.toml", "scripts.json", "guard.json", "rehearse.json"] {
        let p = src.join(f);
        if p.is_file() {
            let _ = std::fs::copy(&p, dst.join(f));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_one(
    s: &Shared,
    c: &Candidate,
    limits: &Limits,
    ctl: &Ctl,
    started: &chrono::DateTime<chrono::Local>,
    started_at: &str,
    wt: Option<WorkTree>,
    setup_error: Option<String>,
) {
    let run_time = limits.run_time_duration();
    let work = wt.as_ref().map(|w| w.work_root()).unwrap_or_else(|| c.root.clone());
    if wt.is_some() {
        seed_worktree(&c.root, &work);
    }
    // 回の記録（.kantoku/auto-fix/runs/）に残す、始めたときの HEAD と、その回に使う道具の作ったときの様子。
    let meta = RunMeta {
        started_at: started_at.to_string(),
        stamp: started.format("%Y%m%d-%H%M%S").to_string(),
        head: git_head(&work),
        kantoku: build_info(&s.fix_exe),
        tools: path_tools(),
    };
    let deadline = Instant::now() + run_time;
    // 回し始める時点で commit していなかった変更（台本の `state/` の人の記録など）。直しのブランチに入れず、戻しもしない。
    // 作業場所で回すときは、作業場所は元のままなので空。
    let before = if wt.is_some() {
        std::collections::BTreeSet::new()
    } else {
        crate::auto_merge::toplevel(&c.root).map(|t| crate::auto_merge::changed_paths(&t)).unwrap_or_default()
    };
    // 作り直しのコマンドは、開発役を動かす前に読む（開発役が変えた回は失格になるが、念のため）。
    let rebuild_cmd = crate::agent_runs::guard_rebuild(&work);
    let mut end = match &setup_error {
        Some(e) => RunEnd::SpawnFailed(format!("行ごとの作業場所を作れませんでした: {e}")),
        None => spawn_and_wait(s, c, &work, ctl, deadline, None),
    };
    let mut rebuild: Option<Rebuild> = None;
    if let RunEnd::Finished { stdout, .. } = &end {
        if needs_rebuild(stdout) {
            let r = match &rebuild_cmd {
                Ok(Some(cmd)) => {
                    log(&format!("{} の道具がいまのソースと違う（か比べられない）ので、作り直します: {cmd}", c.scenario));
                    let (status, output) = run_rebuild(s, &work, ctl, cmd, deadline);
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
                let run_dir = work.join(RUN_DIR);
                let prev = run_dir.join("fix-before-rebuild.json");
                if std::fs::copy(run_dir.join("fix.json"), &prev).is_ok() {
                    log(&format!("{} の判定を、開発役を呼ばずに出し直します", c.scenario));
                    end = spawn_and_wait(s, c, &work, ctl, deadline, Some(&prev));
                    r.rejudged = true;
                } else {
                    r.error = Some(format!("{} を残せないので、判定を出し直していません", prev.display()));
                }
            }
            _ => {}
        }
    }
    set_child(s, ctl, None);
    set_fixing(s, ctl, false);
    if wt.is_some() {
        bring_back(&work, &c.root);
    }
    let kept = finish(s, c, &work, wt.as_ref(), ctl, end, rebuild, &before, &meta);
    // 作業場所は回し終えたら消す（ブランチは残す。何も残さなかった回は、その回に作ったブランチも消す）。
    if let Some(w) = &wt {
        crate::auto_merge::remove_worktree(&w.top, &w.dir);
        if kept.is_none() {
            if let Err(e) = crate::auto_merge::delete_branch(&w.top, &w.branch) {
                log(&format!("{} のブランチ {} を消せません: {e}", c.scenario, w.branch));
            }
        }
    }
}

/// 回の記録を置くフォルダ（`<リポジトリ>/` からの相対パス）。
pub const RUNS_DIR: &str = ".kantoku/auto-fix/runs";
/// 回の記録を、プロジェクトごとに新しいものからいくつまで残すか。
pub const KEEP_RUNS: usize = 100;
/// `build-info --json` を聞く道具（デーモンの `PATH` から探す）。
const PATH_TOOLS: [&str; 3] = ["daihon", "sakka", "gekidan"];

/// 回し始めたときに控える、回の記録の中身の一部。
struct RunMeta {
    started_at: String,
    /// 回の記録のファイルの名前の頭（`YYYYMMDD-HHMMSS`）。
    stamp: String,
    head: Option<String>,
    kantoku: serde_json::Value,
    tools: serde_json::Map<String, serde_json::Value>,
}

/// 作業中のフォルダの HEAD の commit（取れなければ `None`）。
fn git_head(root: &Path) -> Option<String> {
    let out = git_no_locks(root)
        .args(["rev-parse", "HEAD"])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !s.is_empty()).then_some(s)
}

/// `<exe> build-info --json` の答え（JSON のオブジェクト）。答えないか 10 秒で終わらなければ `null`。
fn build_info(exe: &Path) -> serde_json::Value {
    let mut cmd = Command::new(exe);
    cmd.args(["build-info", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let Ok(mut child) = cmd.spawn() else {
        return serde_json::Value::Null;
    };
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() < Duration::from_secs(10) => {
                std::thread::sleep(Duration::from_millis(20))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return serde_json::Value::Null;
            }
        }
    }
    let mut text = String::new();
    if let Some(mut out) = child.stdout.take() {
        use std::io::Read;
        let _ = out.read_to_string(&mut text);
    }
    match serde_json::from_str::<serde_json::Value>(text.trim()) {
        Ok(v) if v.is_object() => v,
        _ => serde_json::Value::Null,
    }
}

/// デーモンの `PATH` にある `daihon`・`sakka`・`gekidan` のうち、`build-info --json` に答えたものの答え（名前がキー）。
fn path_tools() -> serde_json::Map<String, serde_json::Value> {
    let mut out = serde_json::Map::new();
    let Some(path) = std::env::var_os("PATH") else {
        return out;
    };
    for name in PATH_TOOLS {
        let Some(exe) = std::env::split_paths(&path)
            .map(|d| d.join(name))
            .find(|p| is_executable(p))
        else {
            continue;
        };
        let v = build_info(&exe);
        if !v.is_null() {
            out.insert(name.to_string(), v);
        }
    }
    out
}

fn is_executable(p: &Path) -> bool {
    let Ok(m) = std::fs::metadata(p) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        m.is_file() && m.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        m.is_file()
    }
}

/// 回の記録を `.kantoku/auto-fix/runs/<YYYYMMDD-HHMMSS>-<シナリオ>.json` に置き（前の回は上書きしない）、
/// 新しいものから [`KEEP_RUNS`] 個より古いものを消す。置いた場所（リポジトリのルートからの相対パス）を返す。
fn write_run_record(
    root: &Path,
    sc: &str,
    meta: &RunMeta,
    outcome: &str,
    branch: Option<&str>,
    fix: Option<serde_json::Value>,
) -> Option<String> {
    let dir = root.join(RUNS_DIR);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        log(&format!("{} を作れません: {e}", dir.display()));
        return None;
    }
    let base = format!("{}-{sc}", meta.stamp);
    let name = (1..)
        .map(|n| {
            if n == 1 {
                format!("{base}.json")
            } else {
                format!("{base}-{n}.json")
            }
        })
        .find(|n| !dir.join(n).exists())
        .unwrap_or_else(|| format!("{base}.json"));
    let record = serde_json::json!({
        "scenario": sc,
        "started_at": meta.started_at,
        "finished_at": now_rfc3339(),
        "outcome": outcome,
        "branch": branch,
        "head": meta.head,
        "fix": fix,
        "kantoku": meta.kantoku,
        "tools": meta.tools,
    });
    if let Err(e) = write_json(&dir.join(&name), &record) {
        log(&format!("回の記録を書けません: {e}"));
        return None;
    }
    prune_runs(&dir, KEEP_RUNS);
    Some(format!("{RUNS_DIR}/{name}"))
}

/// 書いた回の記録の結果を書き換える（置かれなかった回の発見を置けず、今までどおり数えたとき）。
fn set_run_outcome(root: &Path, record: &str, outcome: &str) {
    let path = root.join(record);
    let Some(mut v) = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok()) else {
        return;
    };
    v["outcome"] = serde_json::Value::String(outcome.to_string());
    if let Err(e) = write_json(&path, &v) {
        log(&format!("回の記録を書き換えられません: {e}"));
    }
}

/// 回の記録を、名前（始めた時刻が頭）の新しいものから `keep` 個だけ残す。
fn prune_runs(dir: &Path, keep: usize) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut names: Vec<String> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".json"))
        .collect();
    names.sort();
    let extra = names.len().saturating_sub(keep);
    for n in &names[..extra] {
        let _ = std::fs::remove_file(dir.join(n));
    }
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

/// 回した 1 本が、道具がいまのソースと違う（か比べられない）ことで、台本全体を見張り直さずに終わったか
/// （`rechecked` が `false` で、`tools` に `different` か `unknown` がある。開発役の CLI が 0 でない終了コードで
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

/// `kantoku fix --json` の `tools` のうち、いまのソースと違うか比べられない道具の名前
/// （比べられないときも、違うときと同じに扱う）。
fn stale_tools(v: &serde_json::Value) -> Vec<String> {
    v.get("tools")
        .and_then(|t| t.as_array())
        .map(|t| {
            t.iter()
                .filter(|x| x.get("source_check").and_then(|c| c.as_str()) != Some("same"))
                .filter_map(|x| x.get("name").and_then(|n| n.as_str()).map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// 作り直しのコマンドを、リポジトリのルートで `sh -c` で 1 回だけ走らせる（出力は
/// `.kantoku/auto-fix/rebuild.log` にも残す）。
fn run_rebuild(s: &Shared, work: &Path, ctl: &Ctl, cmd: &str, deadline: Instant) -> (RebuildStatus, String) {
    let run_dir = work.join(RUN_DIR);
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
    command.arg("-c").arg(cmd).current_dir(work).stdin(Stdio::null()).stdout(Stdio::from(f)).stderr(Stdio::from(f2));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    if ctl.stopped(s) {
        return (RebuildStatus::Interrupted, String::new());
    }
    let mut child = match command.spawn() {
        Ok(ch) => ch,
        Err(e) => return (RebuildStatus::SpawnFailed, format!("sh を起動できません: {e}")),
    };
    let pid = child.id();
    set_child(s, ctl, Some(pid));
    let status = loop {
        if let Ok(Some(st)) = child.try_wait() {
            break if ctl.stopped(s) && st.code().is_none() {
                RebuildStatus::Interrupted
            } else {
                RebuildStatus::Exited(st.code())
            };
        }
        if ctl.stopped(s) {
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
    set_child(s, ctl, None);
    (status, read_log())
}

/// `kantoku fix` を子のプロセスとして回して待つ。`rejudge` があれば、開発役を呼ばずに、
/// その前の判定（`kantoku fix --json` の出力）の判定だけを出し直す（`kantoku fix --rejudge`）。
fn spawn_and_wait(s: &Shared, c: &Candidate, work: &Path, ctl: &Ctl, deadline: Instant, rejudge: Option<&Path>) -> RunEnd {
    let _ = crate::watch::ensure_state_dir(&crate::watch::state_dir_for(work));
    let run_dir = work.join(RUN_DIR);
    let _ = std::fs::create_dir_all(&run_dir);
    let out_path = run_dir.join("fix.json");
    let err_path = run_dir.join("fix.log");
    let (out_f, err_f) = match (std::fs::File::create(&out_path), std::fs::File::create(&err_path)) {
        (Ok(o), Ok(e)) => (o, e),
        (Err(e), _) | (_, Err(e)) => return RunEnd::SpawnFailed(format!("{} に書けません: {e}", run_dir.display())),
    };
    let mut cmd = Command::new(&s.fix_exe);
    cmd.arg("fix").arg("--root").arg(work).arg("--scenario").arg(&c.scenario).arg("--yes").arg("--json");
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
    cmd.current_dir(work).stdin(Stdio::null()).stdout(Stdio::from(out_f)).stderr(Stdio::from(err_f));
    // 詰まりの知らせと発見は、回した 1 本の終わりにデーモンが出す（修正ループの中では出さない）。
    cmd.env(RUN_ENV, "1");
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    if ctl.stopped(s) {
        return RunEnd::Interrupted;
    }
    let mut child: Child = match cmd.spawn() {
        Ok(ch) => ch,
        Err(e) => return RunEnd::SpawnFailed(format!("{} を起動できません: {e}", s.fix_exe.display())),
    };
    let pid = child.id();
    set_child(s, ctl, Some(pid));
    write_running_file(s, &c.reg.root);
    // 止める合図が子を控える前に来ていたら、ここで止める。
    if ctl.stopped(s) {
        kill_tree(pid);
        let _ = child.wait();
        return RunEnd::Interrupted;
    }
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let stdout = std::fs::read_to_string(&out_path).unwrap_or_default();
                let stderr = std::fs::read_to_string(&err_path).unwrap_or_default();
                if ctl.stopped(s) && status.code().is_none() {
                    return RunEnd::Interrupted;
                }
                return RunEnd::Finished { code: status.code(), stdout, stderr };
            }
            Ok(None) => {}
            Err(_) => {}
        }
        if ctl.stopped(s) {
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

/// 試行のやりとりの、ある節（`## 標準エラー` など）の本文。
fn transcript_section(root: &Path, transcript: Option<&str>, heading: &str) -> String {
    let Some(t) = transcript else { return String::new() };
    let text = std::fs::read_to_string(root.join(t)).unwrap_or_default();
    let Some(i) = text.find(heading) else { return String::new() };
    let body = &text[i + heading.len()..];
    let end = body.find("\n## ").unwrap_or(body.len());
    body[..end].trim().to_string()
}

/// 上限の文に当たった試行。
struct LimitHit {
    pattern: String,
    code: i64,
    /// 当たった文があった所（「開発役の CLI がエラーとして出した文」など）。
    place: &'static str,
    /// 当たった文を含む出力の最後の数行。
    tail: String,
}

/// 回した 1 本の試行のどれかが上限の文に当たったか。開発役の CLI がエラーとして出した文と標準エラーには
/// 終了コードによらず当て、終了コードが 0 でない試行では残した出力の全部（`## 標準出力` から後ろ）にも当てる。
/// 返事の文（標準出力）だけに上限の話があっても、終了コードが 0 なら当てない。
fn agent_limit_hit(root: &Path, attempts: &[serde_json::Value], patterns: &[String]) -> Option<LimitHit> {
    if patterns.is_empty() {
        return None;
    }
    for a in attempts {
        let transcript = a.get("transcript").and_then(|t| t.as_str());
        let code = a.get("worker_exit_code").and_then(|c| c.as_i64());
        let shown_code = code.unwrap_or_default();
        let error_text = a.get("worker_error_text").and_then(|t| t.as_str()).unwrap_or_default();
        if let Some(p) = match_agent_limit(patterns, error_text) {
            return Some(LimitHit {
                pattern: p.to_string(),
                code: shown_code,
                place: "開発役の CLI がエラーとして出した文",
                tail: tail_lines(error_text, 5),
            });
        }
        let stderr = transcript_section(root, transcript, "## 標準エラー");
        if let Some(p) = match_agent_limit(patterns, &stderr) {
            return Some(LimitHit {
                pattern: p.to_string(),
                code: shown_code,
                place: "開発役の標準エラー",
                tail: tail_lines(&stderr, 5),
            });
        }
        if code.is_some_and(|c| c != 0) {
            let output = worker_output(root, transcript);
            if let Some(p) = match_agent_limit(patterns, &output) {
                return Some(LimitHit {
                    pattern: p.to_string(),
                    code: shown_code,
                    place: "開発役の出力",
                    tail: tail_lines(&output, 5),
                });
            }
        }
    }
    None
}

fn tail_lines(s: &str, n: usize) -> String {
    let lines: Vec<&str> = s.lines().filter(|l| !l.trim().is_empty() && !l.starts_with("## ")).collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

/// 回した 1 本の終わりの扱い（数え・直しの行き先・知らせ）。直しを残したブランチを返す。
/// `work` は修正ループを回した場所（作業場所で回したときは `wt` もある）。
#[allow(clippy::too_many_arguments)]
fn finish(
    s: &Shared,
    c: &Candidate,
    work: &Path,
    wt: Option<&WorkTree>,
    ctl: &Ctl,
    end: RunEnd,
    rebuild: Option<Rebuild>,
    before: &std::collections::BTreeSet<String>,
    meta: &RunMeta,
) -> Option<String> {
    let root = &c.root;
    let sc = c.scenario.as_str();
    // 作り直して、開発役を呼ばずに判定を出し直したか。
    let rebuilt = rebuild.as_ref().is_some_and(|r| r.rejudged);
    // (結果, 入れられずに終わった回に数えるか, デーモン全体を止める理由と詳しく, 判定の文)
    let mut global: Option<(String, String)> = None;
    let mut counted = false;
    let mut verdict = "merge しない".to_string();
    // 判定が「merge してよい」だったときの締めの一覧。
    let mut closing: Option<crate::auto_merge::ClosingList> = None;
    // 担当のシナリオで、再実行用スクリプトが置かれなかったので確かめられなかったチェック（判定の締めの一覧から）。
    let mut unplaced_items: Vec<Unplaced> = Vec::new();
    // その回の `kantoku fix --json` の出力（判定を出さずに終わったときは無し）。回の記録に残す。
    let mut fix_json: Option<serde_json::Value> = None;
    let outcome: String = match end {
        RunEnd::Interrupted => {
            // ほかの回でデーモン全体を止めたので止めた回は、前の回（止めた理由）を上書きしない。
            if ctl.abort.load(Ordering::SeqCst) && !s.stop.load(Ordering::SeqCst) {
                log(&format!("{sc} は、ほかの回でデーモン全体を止めたので途中で止めました（数えません。順番待ちに残ります）"));
                return None;
            }
            log(&format!("{sc} はデーモンを止めたので途中で止めました（数えません）"));
            let _ = update(&s.state_dir, |_, st| {
                let memo = st.repos.entry(c.reg.root.clone()).or_default();
                memo.last = Some(LastRun {
                    scenario: sc.into(),
                    outcome: "interrupted".into(),
                    branch: None,
                    at: Some(now_rfc3339()),
                    rebuilt: false,
                    unpassed: None,
                    doc_edits: Vec::new(),
                    merge_commit: None,
                });
            });
            return None;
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
                fix_json = Some(v.clone());
                unplaced_items = unplaced_of(&v, sc);
                if v.get("merge").and_then(|m| m.as_str()) == Some("ok") {
                    verdict = "merge してよい".into();
                }
                let attempts = v.get("attempts").and_then(|a| a.as_array()).cloned().unwrap_or_default();
                let failed_worker = attempts.iter().find(|a| {
                    a.get("worker_exit_code").and_then(|c| c.as_i64()).is_some_and(|c| c != 0)
                });
                let stale = stale_tools(&v);
                let patterns = load_limits(&s.state_dir).map(|l| l.agent_limit_patterns).unwrap_or_default();
                let limit_hit = agent_limit_hit(work, &attempts, &patterns);
                if let Some(h) = limit_hit {
                    global = Some((
                        "agent_limit".into(),
                        format!(
                            "{}に使用量の上限の文（{}）がありました（終了コード {}）:\n{}",
                            h.place, h.pattern, h.code, h.tail
                        ),
                    ));
                    "agent_limit".into()
                } else if let Some(a) = failed_worker {
                    let output = worker_output(work, a.get("transcript").and_then(|t| t.as_str()));
                    let code = a.get("worker_exit_code").and_then(|c| c.as_i64()).unwrap_or_default();
                    let tail = tail_lines(&output, 5);
                    global = Some((
                        "worker_failed".into(),
                        format!("開発役の CLI が終了コード {code} で終わりました。出力の最後:\n{tail}"),
                    ));
                    "worker_failed".into()
                } else if !stale.is_empty() {
                    let tried = rebuild.as_ref().map(|r| r.describe()).unwrap_or_default();
                    global = Some((
                        "tool_stale".into(),
                        format!(
                            "道具がいまのソースと違うか、比べられません: {}。{tried}\n作り直してから kantoku auto-fix --resume を打ちます。",
                            stale.join(", ")
                        ),
                    ));
                    "tool_stale".into()
                } else if verdict == "merge してよい" {
                    closing = Some(crate::auto_merge::ClosingList::from_fix_json(&v));
                    "merge_ok".into()
                } else {
                    counted = true;
                    "merge_blocked".into()
                }
            }
        },
    };

    let project = notice::open_project(work).ok();
    // 修正ループの終わりの台本の状態から、担当のシナリオの自動のチェックで通っていないものを数える
    // （判定の文は読まない）。1 つでもあれば（数えられなかったときも）、判定によらず dev に入れない。
    let unpassed: Option<Vec<String>> = project.as_ref().map(|p| unpassed_auto_checks(p, sc));
    let mut outcome = outcome;
    let mut blocked_by_unpassed = false;
    if outcome == "merge_ok" && unpassed.as_ref().is_none_or(|u| !u.is_empty()) {
        outcome = "merge_blocked".into();
        counted = true;
        blocked_by_unpassed = true;
        closing = None;
    }
    // 通っていないのが、置かれなかったので確かめられなかったチェックだけなら、製品を直しても通らない。
    // 既定では入れられずに終わった回に数えず、台本の側の詰まりの発見を 1 つ置いて、仕分けを待つ
    // （auto-fix.json の count_unplaced が true なら、今までどおり merge_blocked として数える）。
    let count_unplaced = load_limits(&s.state_dir).is_some_and(|l| l.count_unplaced);
    // 同じ理由で 2 回めになったら、3 回を待たずに止めるか（設定が無ければ止める）。
    let same_reason_stop = load_limits(&s.state_dir).is_none_or(|l| l.same_reason_stop);
    let only_unplaced = outcome == "merge_blocked"
        && global.is_none()
        && !unplaced_items.is_empty()
        && unpassed
            .as_ref()
            .is_some_and(|u| !u.is_empty() && u.iter().all(|id| unplaced_items.iter().any(|x| &x.check == id)));
    // 置かれなかったので詰まりの発見を置く回か（置けなかったときは、今までどおり数える）。
    let place_unplaced = only_unplaced && !count_unplaced;
    let def = project.as_ref().map(|p| scenario_def(p, sc)).unwrap_or_default();
    let dirty = project.as_ref().map(|p| dirty_files(work, &p.script.dir)).unwrap_or_default();
    // 直しが残ったら、どこへ持っていくか（dev に入れる・ブランチに残す・判断待ち・作業中のフォルダに残して待つ）。
    // 開発役が修正ループのあいだに commit して、HEAD が回し始めた時点から動いたか（動いたなら、その時点の commit）。
    // 動いた回は、作業中のフォルダに変更が残っていなくても、直しが残ったものとして扱う。
    let moved_from = meta.head.clone().filter(|h| git_head(work).is_some_and(|now| &now != h));
    // 作業場所で回したときの、回し始めたあとに dev が動いたか（dev に入れる前に見る）。
    let dev_moved = wt.map(|w| crate::auto_merge::rev_parse(&w.top, crate::auto_merge::DEV_BRANCH).as_deref() != Some(w.base.as_str()));
    let disposal = match wt {
        // デーモン全体を止める回は、作業場所を消し、ブランチに何も残さない。
        Some(_) if global.is_some() => Disposal::Nothing,
        Some(w) => {
            let merge = |b: &str, m: &str| merge_branch(s, root, sc, b, m, ctl);
            let script_dir = project.as_ref().map(|p| p.script.dir.clone()).unwrap_or_else(|| "daihon".into());
            dispose_wt(root, w, sc, &verdict, outcome == "merge_ok", closing.as_ref(), &script_dir, &merge)
        }
        None if dirty.is_empty() && moved_from.is_none() => Disposal::Nothing,
        None if global.is_some() => Disposal::Left(None),
        None => {
            let merge = |b: &str, m: &str| merge_branch(s, root, sc, b, m, ctl);
            dispose(root, sc, &verdict, outcome == "merge_ok", closing.as_ref(), before, moved_from.as_deref(), &merge)
        }
    };
    let branch = disposal.branch();
    // 回の記録の結果（知らせの data.reason と同じ名前）。数えた回・デーモン全体を止めた回・置かれなかった回は
    // その結果、ほかは直しの行き先の知らせの名前。
    let record_outcome = if place_unplaced {
        "script_unplaced".to_string()
    } else if counted || global.is_some() {
        outcome.clone()
    } else {
        match &disposal {
            Disposal::Nothing | Disposal::Kept { error: None, .. } => outcome.clone(),
            Disposal::Left(_) => "fix_left".into(),
            Disposal::Merged { .. } => "merged".into(),
            Disposal::Kept { error: Some(_), .. } => "merge_failed".into(),
            Disposal::Decision { .. } => "owner_decision".into(),
            Disposal::NotMerged { error, .. } => not_merged_notice(sc, "", error, "").0.into(),
        }
    };
    let run_record = write_run_record(root, sc, meta, &record_outcome, branch.as_deref(), fix_json);
    // デーモンが調べ役を呼ぶ時点（investigate.json が無ければ呼ばない）。調べるのは回の記録を書いてから
    // （その回の記録も材料に入る）。
    let triggers = crate::investigate::daemon_triggers(&s.state_dir);
    // 置かれなかったので発見を置く前に回した調べ（置けなかったときは、1 回めの調べとして使い回す）。
    let mut pre_inv: Option<crate::investigate::DaemonResult> = None;
    let mut unplaced_finding: Option<String> = None;
    if place_unplaced {
        if triggers.is_some_and(|t| t.stop) {
            pre_inv = Some(investigate_in_daemon(s, root, sc));
        }
        match place_unplaced_finding(root, sc, &unplaced_items, pre_inv.as_ref().map(|i| &i.summary)) {
            Ok(fid) => {
                unplaced_finding = Some(fid);
                outcome = "script_unplaced".into();
                counted = false;
                blocked_by_unpassed = false;
            }
            Err(e) => {
                log(&format!("{sc} の、再実行用スクリプトが置かれなかった詰まりの発見を置けません（今までどおり数えます）: {e}"));
                if let Some(r) = &run_record {
                    set_run_outcome(root, r, &outcome);
                }
            }
        }
    }
    let shown_outcome = match &disposal {
        Disposal::Nothing => outcome.clone(),
        Disposal::Left(_) => "left".into(),
        Disposal::Merged { .. } => "merged".into(),
        Disposal::Kept { .. } => "kept".into(),
        Disposal::Decision { .. } => "decision".into(),
        Disposal::NotMerged { error, .. } => not_merged_notice(sc, "", error, "").0.into(),
    };
    let now = now_rfc3339();
    let mut notices: Vec<(String, String, String, serde_json::Value)> = Vec::new();
    // 止めたときの、数えた回の記録の場所（古い順）と、scenario_stopped の知らせの位置。
    let mut stopped_runs: Option<(Vec<String>, usize, String)> = None;
    // 数えが 0 に戻ってから 1 回めの回の知らせの位置（first_failure の調べの結果を付ける）。
    let mut first_idx: Option<usize> = None;
    // 同じ理由で（3 回を待たずに）止めたか。
    let mut stopped_by_same = false;
    // 前の回までに残した、1 回めの調べの要点。
    let mut prev_inv: Option<crate::investigate::Summary> = None;
    let result = update(&s.state_dir, |_, st| {
        let memo = st.repos.entry(c.reg.root.clone()).or_default();
        memo.last = Some(LastRun {
            scenario: sc.into(),
            outcome: shown_outcome.clone(),
            branch: branch.clone(),
            at: Some(now.clone()),
            rebuilt,
            unpassed: unpassed.clone(),
            doc_edits: match &disposal {
                Disposal::Merged { doc_edits, .. } => doc_edits.clone(),
                _ => Vec::new(),
            },
            merge_commit: match &disposal {
                Disposal::Merged { merge, .. } => Some(merge.clone()),
                _ => None,
            },
        });
        if counted {
            let sm = memo.scenario_mut(sc);
            sm.failures += 1;
            sm.def = def.clone();
            if let Some(r) = &run_record {
                sm.counted_runs.push(r.clone());
            }
            let n = sm.failures;
            // 前に数えた回と理由を比べる（結果の種類と、通っていない自動のチェックの集まり）。
            let mut reason = FailReason::new(&outcome, unpassed.as_deref(), &now);
            let prev_at = match &sm.last_reason {
                Some(p) if reason.same_as(p) => {
                    reason.streak = p.streak.max(1) + 1;
                    Some(p.at.clone())
                }
                _ => None,
            };
            let streak = reason.streak;
            sm.last_reason = Some(reason);
            let same_line = match &prev_at {
                Some(at) => format!("前の回（{at}）と同じ理由で {streak} 回めです。\n"),
                None => String::new(),
            };
            let kept = match &branch {
                Some(b) => format!("直しはブランチ {b} に残し、作業中のフォルダを dev の先頭に戻しました。"),
                None => String::new(),
            };
            let (title, body) = if outcome == "run_time" {
                (
                    format!("自動の修正ループ: {sc} が時間の上限で終わりました"),
                    format!(
                        "{sc} の修正ループが 1 本の時間の上限（run_time）を超えたので、開発役と修正ループを止めました。{kept}{same_line}入れられずに終わった回: {n}/{MAX_FAILURES}。次のシナリオに進みます。\n"
                    ),
                )
            } else {
                let left = match &unpassed {
                    Some(u) if !u.is_empty() => format!(
                        "担当のシナリオの自動のチェックで、通っていないもの:\n{}\n",
                        u.iter().map(|id| format!("  - {id}")).collect::<Vec<_>>().join("\n")
                    ),
                    Some(_) => String::new(),
                    None => "台本を開けなかったので、担当のシナリオの自動のチェックが全部通っているか数えられませんでした。\n".into(),
                };
                let left = format!("{left}{}", unplaced_section(&unplaced_items));
                if blocked_by_unpassed {
                    (
                        format!("自動の修正ループ: {sc} は自動のチェックが全部通っていないので入れませんでした"),
                        format!(
                            "{sc} の修正ループの判定は「merge してよい」でしたが、担当のシナリオの自動のチェックが全部通っていないので、dev に入れませんでした。\n{left}{kept}{same_line}入れられずに終わった回: {n}/{MAX_FAILURES}。次のシナリオに進みます。\n"
                        ),
                    )
                } else {
                    (
                        format!("自動の修正ループ: {sc} は「merge しない」でした"),
                        format!(
                            "{sc} の修正ループの判定は「merge しない」でした（詰まりと台本の側の食い違いを含む）。\n{left}{kept}{same_line}入れられずに終わった回: {n}/{MAX_FAILURES}。次のシナリオに進みます。\n"
                        ),
                    )
                }
            };
            let mut extra = serde_json::json!({ "failures": n });
            if outcome == "merge_blocked" {
                extra["verdict"] = serde_json::Value::String(verdict.clone());
                extra["unpassed"] = serde_json::json!(unpassed);
                if !unplaced_items.is_empty() {
                    extra["unplaced"] = serde_json::json!(unplaced_items.iter().map(|u| &u.check).collect::<Vec<_>>());
                }
            }
            if let Some(b) = &branch {
                extra["branch"] = serde_json::Value::String(b.clone());
            }
            if let Some(at) = &prev_at {
                extra["same_reason"] = serde_json::Value::Bool(true);
                extra["same_reason_count"] = serde_json::json!(streak);
                extra["previous_at"] = serde_json::Value::String(at.clone());
            }
            notices.push((outcome.clone(), title, body, extra));
            if n == 1 {
                first_idx = Some(notices.len() - 1);
            }
            prev_inv = sm.investigation.clone();
            let stop_same = same_reason_stop && prev_at.is_some() && streak >= 2;
            if (n >= MAX_FAILURES || stop_same) && !sm.stopped {
                sm.stopped = true;
                let why = if stop_same && n < MAX_FAILURES {
                    format!(
                        "前の回（{}）と同じ理由で {streak} 回め入れられずに終わった",
                        prev_at.as_deref().unwrap_or_default()
                    )
                } else {
                    format!("{n} 回入れられずに終わった")
                };
                // scenario_stopped の知らせは、すぐ下で notices の末尾に足す。
                stopped_runs = Some((sm.counted_runs.clone(), notices.len(), why));
                stopped_by_same = stop_same && n < MAX_FAILURES;
                let body = if stop_same && n < MAX_FAILURES {
                    format!(
                        "{sc} が前の回（{}）と同じ理由で {streak} 回め入れられずに終わったので、{MAX_FAILURES} 回を待たずに止めました。このシナリオはもう選びません。チェックの定義が変わるか、kantoku auto-fix --release {sc} を打つと、数えが 0 に戻って止めも外れます（同じ理由で止めずに {MAX_FAILURES} 回まで数えるには、auto-fix.json に \"same_reason_stop\": false を書きます）。\n",
                        prev_at.as_deref().unwrap_or_default()
                    )
                } else {
                    format!(
                        "{sc} が {n} 回入れられずに終わったので、このシナリオはもう選びません。{same_line}チェックの定義が変わるか、kantoku auto-fix --release {sc} を打つと、数えが 0 に戻って止めも外れます。\n"
                    )
                };
                let mut data = serde_json::json!({ "failures": n });
                if let Some(at) = &prev_at {
                    data["same_reason"] = serde_json::Value::Bool(true);
                    data["same_reason_count"] = serde_json::json!(streak);
                    data["previous_at"] = serde_json::Value::String(at.clone());
                }
                notices.push(("scenario_stopped".into(), format!("自動の修正ループ: {sc} を止めました"), body, data));
            }
        }
        if let Some(fid) = &unplaced_finding {
            let sm = memo.scenario_mut(sc);
            sm.unplaced_finding = Some(fid.clone());
            sm.def = def.clone();
            let kept = match &branch {
                Some(b) => format!("直しはブランチ {b} に残し、作業中のフォルダを dev の先頭に戻しました。"),
                None => String::new(),
            };
            notices.push((
                "script_unplaced".into(),
                format!("自動の修正ループ: {sc} は再実行用スクリプトが置かれなかったので確かめられませんでした"),
                format!(
                    "{sc} の修正ループの判定は「merge しない」でしたが、担当のシナリオの自動のチェックで通っていないのは、どれも{UNPLACED_PHRASE}ので確かめられなかったものです（落ちたのではありません）。\n{}{kept}製品を直しても通らないので、この回は数えていません。台本の側の詰まりとして発見 {fid} を置きました。残した下書きを見て、チェックの文（台本）と置く前の検査（道具）のどちらを直すかを決め、triage.md で仕分けてください（相談: sakka consult --finding {fid}）。仕分けるまで、このシナリオは選びません。\n",
                    unplaced_section(&unplaced_items)
                ),
                serde_json::json!({
                    "verdict": verdict,
                    "unpassed": unpassed,
                    "unplaced": unplaced_items.iter().map(|u| &u.check).collect::<Vec<_>>(),
                    "drafts": unplaced_items.iter().filter_map(|u| u.draft.as_deref()).collect::<Vec<_>>(),
                    "finding": fid,
                }),
            ));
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
        match &disposal {
            Disposal::Left(why) => {
                memo.fix_left = Some(FixLeft { scenario: sc.into(), verdict: verdict.clone(), files: dirty.clone() });
                memo.notified = Some("fix_left".into());
                let why_line = why.as_ref().map(|(_, w)| format!("{w}。\n")).unwrap_or_default();
                let mut extra = serde_json::json!({ "verdict": verdict, "files": dirty });
                if let Some((code, w)) = why {
                    extra["not_merged"] = serde_json::Value::String(code.clone());
                    extra["not_merged_reason"] = serde_json::Value::String(w.clone());
                }
                notices.push((
                    "fix_left".into(),
                    format!("自動の修正ループ: {sc} の直しが残っています（判定: {verdict}）"),
                    format!(
                        "判定: {verdict}\nシナリオ: {sc}\n残っている変更:\n{}\n{why_line}デーモンは commit も merge もしません。入れる（commit する）か戻すかは人がします。commit されたか戻されたら、次に見るときから自動で続けます。\n",
                        dirty.iter().map(|f| format!("  - {f}")).collect::<Vec<_>>().join("\n")
                    ),
                    extra,
                ));
            }
            Disposal::Merged { branch, merge, doc_edits } if doc_edits.is_empty() => {
                notices.push((
                    "merged".into(),
                    format!("自動の修正ループ: {sc} の直しを dev に入れました"),
                    format!(
                        "判定: {verdict}\nシナリオ: {sc}\n締めの一覧に何も出なかったので、直しをブランチ {branch} に commit して、dev に早送りでない merge で入れました（merge の commit: {}）。push も main への merge もしていません。ブランチは消していません。\n",
                        short(merge)
                    ),
                    serde_json::json!({ "verdict": verdict, "branch": branch, "merge_commit": merge, "doc_edits": [] }),
                ));
            }
            Disposal::Merged { branch, merge, doc_edits } => {
                let m = short(merge);
                notices.push((
                    "merged".into(),
                    format!("自動の修正ループ: {sc} の直しを、判断を待たずに dev に入れました（文書とテストの変更あり）"),
                    format!(
                        "判断を待たずに {sc} の直しを dev に入れました（merge の commit {m}。{}）。\n判定: {verdict}\n締めの一覧に出たのは「開発役が変えた前からある文書とテスト」だけで、どれも聞かずに入れてよいもの（必ず聞く文書ではない文書と、行を足しただけのテスト）だったので、直しをブランチ {branch} に commit して、dev に早送りでない merge で入れました。push も main への merge もしていません。ブランチは消していません。\n差分は git diff {m}^1 {m} で読めます。今までどおり判断を待つようにするには、.daihon.toml の [auto_merge] に doc_edits = false を書きます。\n",
                        doc_edits.iter().map(|d| d.short_line()).collect::<Vec<_>>().join("、")
                    ),
                    serde_json::json!({ "verdict": verdict, "branch": branch, "merge_commit": merge, "doc_edits": doc_edits }),
                ));
            }
            Disposal::Kept { branch, error: Some(e) } => {
                let sm = memo.scenario_mut(sc);
                sm.stopped = true;
                notices.push((
                    "merge_failed".into(),
                    format!("自動の修正ループ: {sc} の直しを dev に入れられませんでした"),
                    format!(
                        "判定: {verdict}\nシナリオ: {sc}\n直しはブランチ {branch} に残し、作業中のフォルダを dev の先頭に戻しました。{e}\nこのシナリオは止めました（kantoku auto-fix --release {sc} で外れます）。入れるかどうかは人が決めます。\n"
                    ),
                    serde_json::json!({ "verdict": verdict, "branch": branch, "error": e }),
                ));
            }
            Disposal::Kept { .. } | Disposal::Nothing => {
                if let Some((reason, _)) = &global {
                    memo.notified = Some(reason.clone());
                }
            }
            Disposal::NotMerged { branch, error } => {
                let (reason, title, body, mut extra) =
                    not_merged_notice(sc, branch, error, &format!("判定: {verdict}\nシナリオ: {sc}\n締めの一覧から、聞かずに dev に入れる直しでしたが、"));
                extra["verdict"] = serde_json::Value::String(verdict.clone());
                notices.push((reason.into(), title, body, extra));
            }
            Disposal::Decision { branch, finding, items } => {
                memo.decisions.retain(|d| d.scenario != sc);
                memo.decisions.push(Decision {
                    scenario: sc.into(),
                    finding: finding.clone(),
                    branch: branch.clone(),
                    merges_cleanly: None,
                    conflicts: Vec::new(),
                    conflict_notified: false,
                    triaged: false,
                });
                notices.push((
                    "owner_decision".into(),
                    format!("自動の修正ループ: {sc} の直しは、あなたの判断を待っています"),
                    format!(
                        "判定: {verdict}\nシナリオ: {sc}\n締めの一覧に出たものがあるので、dev に入れていません:\n{}\n直しはブランチ {branch} に残し、作業中のフォルダを dev の先頭に戻しました。ページ（daihon view --serve）の「あなたがやること」で、{}・{}・{} のどれかを選んでください（発見 {finding}）。決まるまで、このシナリオは回しません。\n",
                        items.iter().map(|l| format!("  - {l}")).collect::<Vec<_>>().join("\n"),
                        crate::auto_merge::CHOICE_MERGE,
                        crate::auto_merge::CHOICE_REQUEUE,
                        crate::auto_merge::CHOICE_STOP,
                    ),
                    serde_json::json!({ "verdict": verdict, "branch": branch, "finding": finding, "items": items }),
                ));
            }
        }
    });
    if let Err(e) = result {
        log(&e);
    }
    // デーモン全体を止める理由が起きたら、ほかに回している回も止める（数えず、順番待ちに残す）。
    if global.is_some() {
        abort_others(s, ctl.id);
    }
    // 置かれなかったので置いた発見の知らせに、調べの結果を付ける。
    if unplaced_finding.is_some() {
        if let Some(inv) = pre_inv.take() {
            if let Some(n) = notices.iter_mut().find(|n| n.0 == "script_unplaced") {
                attach_investigation(n, &inv, root);
            }
        }
    }
    // 数えが 0 に戻ってから 1 回めの回は、調べ終えてから知らせを書く（first_failure）。
    if let Some(idx) = first_idx.filter(|_| triggers.is_some_and(|t| t.first_failure)) {
        let inv = pre_inv.take().unwrap_or_else(|| investigate_in_daemon(s, root, sc));
        if let Some(n) = notices.get_mut(idx) {
            attach_investigation(n, &inv, root);
        }
        if inv.summary.is_ok() {
            let summary = inv.summary.clone();
            if let Err(e) = update(&s.state_dir, |_, st| {
                st.repos.entry(c.reg.root.clone()).or_default().scenario_mut(sc).investigation = Some(summary);
            }) {
                log(&e);
            }
        }
    }
    // シナリオを止めたら、数えた回ごとの記録の場所をまとめた詰まりの発見を 1 つ置き、知らせに id を入れる。
    if let Some((runs, idx, why)) = stopped_runs {
        // 調べ終えてから発見を置く（stop）。同じ理由で 2 回めで止めたときは、1 回めの調べが ok なら呼び直さない。
        let inv = triggers.filter(|t| t.stop).map(|_| match prev_inv.as_ref() {
            Some(p) if stopped_by_same && p.is_ok() => crate::investigate::DaemonResult::reused(p.clone()),
            _ => investigate_in_daemon(s, root, sc),
        });
        if let (Some(i), Some(n)) = (&inv, notices.get_mut(idx).filter(|n| n.0 == "scenario_stopped")) {
            attach_investigation(n, i, root);
        }
        match place_stopped_finding(root, sc, &runs, &why, inv.as_ref().map(|i| &i.summary)) {
            Ok(fid) => {
                if let Some(n) = notices.get_mut(idx).filter(|n| n.0 == "scenario_stopped") {
                    n.3["finding"] = serde_json::Value::String(fid.clone());
                    n.2.push_str(&format!(
                        "数えた回の記録の場所を、詰まりの発見 {fid} にまとめました（相談: sakka consult --finding {fid}）。\n"
                    ));
                }
            }
            Err(e) => log(&format!("{sc} を止めたときの詰まりの発見を置けません: {e}")),
        }
    }
    for (reason, title, body, mut extra) in notices {
        if let Some(o) = extra.as_object_mut() {
            o.insert("rebuilt".into(), serde_json::Value::Bool(rebuilt));
            // 作業場所で回した回は、元の commit と、回し始めたあとに dev が動いたかを添える。
            if let (Some(w), Some(moved)) = (wt, dev_moved) {
                o.insert("base".into(), serde_json::Value::String(w.base.clone()));
                o.insert("dev_moved".into(), serde_json::Value::Bool(moved));
                o.insert("worktree".into(), serde_json::Value::Bool(true));
            }
        }
        let body = if wt.is_some() {
            body.replace(
                "に残し、作業中のフォルダを dev の先頭に戻しました",
                "に残しました（行ごとの作業場所で回したので、登録したフォルダには触っていません）",
            )
        } else {
            body
        };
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
    } else if matches!(disposal, Disposal::Left(_)) {
        waiting("fix_left")
    } else {
        idle()
    };
    set_live(s, &c.reg.root, live);
    log(&format!("{sc}: {shown_outcome}{}", branch.as_ref().map(|b| format!("（{b}）")).unwrap_or_default()));
    branch
}

/// デーモンから調べ役を回す（daemon-investigate）。調べているあいだも鍵（gate）を持ったままなので、
/// 次の修正ループは始まらない。`kantoku daemon stop` は調べ役も止める。
fn investigate_in_daemon(s: &Shared, root: &Path, sc: &str) -> crate::investigate::DaemonResult {
    log(&format!("{sc} の原因を調べ役に調べてもらいます"));
    let r = crate::investigate::run_for_daemon(root, &s.state_dir, sc, &s.stop);
    log(&format!("{sc} の調べ: {}", r.summary.status));
    r
}

/// 知らせ（種類・題・本文・data）に、調べの結果の節と `data.investigation` を付ける。
fn attach_investigation(
    n: &mut (String, String, String, serde_json::Value),
    inv: &crate::investigate::DaemonResult,
    root: &Path,
) {
    n.3["investigation"] = inv.summary.to_json();
    n.2.push_str(&inv.notice_section(root));
}

/// 発見の詳しい説明と定義していないキーに、調べの結果（Kantoku が決まった文で書くものだけ）を足す。
fn add_investigation_to_finding(
    detail: &mut String,
    extra: &mut serde_json::Map<String, serde_json::Value>,
    inv: Option<&crate::investigate::Summary>,
    project: &daihon_core::Project,
) {
    if let Some(i) = inv {
        detail.push('\n');
        detail.push_str(&i.finding_line());
        let mut v = i.to_json();
        // 同じ細かい種類の前の発見があれば、1 行と repeat を足す（stuck-cause-repeat の r1・r2）。
        if i.is_ok() {
            if let Some(k) = &i.kind {
                let prev = crate::investigate::same_kind_findings(project, k);
                if let Some(line) = crate::investigate::repeat_line(&prev) {
                    detail.push('\n');
                    detail.push_str(&line);
                    v["repeat"] = serde_json::json!(prev.len() + 1);
                }
            }
        }
        extra.insert(crate::investigate::FINDING_KEY.into(), v);
    }
}

/// 再実行用スクリプトが置かれなかったことを言う言葉。
const UNPLACED_PHRASE: &str = "再実行用スクリプトが置かれなかった";

/// 担当のシナリオで、再実行用スクリプトが置かれなかったので確かめられなかったチェック 1 つ
/// （`kantoku fix --json` の `unverified` の `unplaced: true` の項目）。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Unplaced {
    /// `<シナリオ>/<チェック>`。
    check: String,
    /// 残した下書きの場所（リポジトリのルートからの相対パス）。
    draft: Option<String>,
    /// 絶対パスで置かれなかったときの、当たった行（伏せ字）。
    hit_lines: Vec<String>,
}

impl Unplaced {
    /// `<シナリオ>/<チェック>: 確かめられなかった（再実行用スクリプトが置かれなかった。残した下書き: … 。当たった行（伏せ字）: …）`。
    fn line(&self) -> String {
        let mut parts = vec![UNPLACED_PHRASE.to_string()];
        match &self.draft {
            Some(d) => parts.push(format!("残した下書き: {d} ")),
            None => parts.push("下書きは残せなかった".into()),
        }
        if !self.hit_lines.is_empty() {
            parts.push(format!("絶対パスが当たった行（伏せ字）: {}", self.hit_lines.join(" / ")));
        }
        format!("{}: 確かめられなかった（{}）", self.check, parts.join("。"))
    }
}

/// `kantoku fix --json` の締めの `unverified` から、担当のシナリオ `sc` の置かれなかったチェックを拾う。
fn unplaced_of(v: &serde_json::Value, sc: &str) -> Vec<Unplaced> {
    let prefix = format!("{sc}/");
    v.get("unverified")
        .and_then(|u| u.as_array())
        .map(|a| {
            a.iter()
                .filter(|u| u.get("unplaced").and_then(|b| b.as_bool()) == Some(true))
                .filter_map(|u| {
                    let check = u.get("check")?.as_str()?.to_string();
                    check.starts_with(&prefix).then(|| Unplaced {
                        check,
                        draft: u.get("draft").and_then(|d| d.as_str()).map(str::to_string),
                        hit_lines: u
                            .get("hit_lines")
                            .and_then(|h| h.as_array())
                            .map(|h| h.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                            .unwrap_or_default(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// 知らせの本文に入れる、置かれなかったチェックの節（無ければ空）。
fn unplaced_section(items: &[Unplaced]) -> String {
    if items.is_empty() {
        return String::new();
    }
    format!(
        "{UNPLACED_PHRASE}ので確かめられなかったもの（落ちたのではない）:\n{}\n",
        items.iter().map(|u| format!("  - {}", u.line())).collect::<Vec<_>>().join("\n")
    )
}

/// 置かれなかったので確かめられなかった回の、台本の側の詰まりの発見（`kind: stuck`・`from: watcher`）を
/// 台本の `state/findings/` に置く。置いた発見の id を返す。詳しい説明は 1 行にする。
fn place_unplaced_finding(
    root: &Path,
    sc: &str,
    items: &[Unplaced],
    inv: Option<&crate::investigate::Summary>,
) -> Result<String, String> {
    use crate::redact::RedactedWrites;
    let mut project = notice::open_project(root)?;
    let today = chrono::Local::now().format("%Y%m%d").to_string();
    let fid = notice::stuck::next_finding_id(&project, Some(sc), &today);
    let ids = items.iter().map(|u| u.check.as_str()).collect::<Vec<_>>().join(", ");
    let lines = items.iter().map(Unplaced::line).collect::<Vec<_>>().join(" / ");
    let mut extra = serde_json::Map::new();
    extra.insert(
        "kantoku_auto_fix_unplaced".into(),
        serde_json::json!({ "scenario": sc, "checks": items.iter().map(|u| &u.check).collect::<Vec<_>>() }),
    );
    let check = match items {
        [one] => one.check.split_once('/').map(|(_, c)| c.to_string()),
        _ => None,
    };
    let mut detail = format!(
        "Kantoku のデーモンが回した {sc} の修正ループで、担当のシナリオの自動のチェックのうち通っていないのは、{UNPLACED_PHRASE}ので確かめられなかったものだけでした: {lines}。入れられずに終わった回には数えていません。残した下書きを見て、チェックの文（台本）と置く前の検査（道具）のどちらを直すかを決め、triage.md で仕分けてください。仕分けるまで、デーモンはこのシナリオを選びません。相談: sakka consult --finding {fid}"
    );
    add_investigation_to_finding(&mut detail, &mut extra, inv, &project);
    let finding = daihon_core::Finding {
        daihon: 2,
        id: fid.clone(),
        at: chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, false),
        from: daihon_core::FindingFrom::Watcher,
        kind: "stuck".into(),
        summary: format!(
            "{UNPLACED_PHRASE}: {ids} は確かめられなかった（落ちたのではない。製品を直しても通らないので、台本か道具の側の詰まり）"
        ),
        detail: Some(detail),
        suggestion: None,
        scenario: Some(sc.into()),
        check,
        spike: None,
        persona: None,
        rehearsal: None,
        extra,
    };
    project.add_finding_redacted(finding).map_err(|e| e.to_string())?;
    Ok(fid)
}

/// 止めたときの詰まりの発見に付ける、定義していないキー（`scenario` と、数えた回の記録の場所の並び `runs`）。
pub const STOPPED_MARK: &str = "kantoku_auto_fix_stopped";

/// 数えた回 1 つを、回の記録（[`RUNS_DIR`]）から読んで、詳しい説明の節にする。
fn stopped_run_section(root: &Path, sc: &str, n: usize, record: &str) -> String {
    let v: serde_json::Value = std::fs::read_to_string(root.join(record))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(serde_json::Value::Null);
    let at = v
        .get("started_at")
        .and_then(|x| x.as_str())
        .unwrap_or("時刻不明");
    let outcome = v.get("outcome").and_then(|x| x.as_str()).unwrap_or("不明");
    let fix = v.get("fix").filter(|f| f.is_object());
    let verdict = match fix {
        Some(f) => {
            let word = if f.get("merge").and_then(|m| m.as_str()) == Some("ok") {
                "merge してよい"
            } else {
                "merge しない"
            };
            match f
                .get("merge_reason")
                .and_then(|r| r.as_str())
                .map(|r| crate::agent_runs::one_line(r, 200))
                .filter(|r| !r.is_empty())
            {
                Some(r) => format!("{word}（{r}）"),
                None => word.to_string(),
            }
        }
        None => "判定なし（kantoku fix が判定を出さずに終わった）".to_string(),
    };
    let mut o = format!(
        "{n}. {at} 結果: {outcome}（{}） 判定: {verdict}\n",
        reason_ja(outcome)
    );
    o.push_str(&format!("   - 回の記録: {record} \n"));
    let mut tasks: Vec<String> = Vec::new();
    let mut logs: Vec<String> = Vec::new();
    if let Some(f) = fix {
        let attempts = f
            .get("attempts")
            .and_then(|a| a.as_array())
            .cloned()
            .unwrap_or_default();
        for a in &attempts {
            if let Some(t) = a
                .get("task")
                .and_then(|t| t.as_str())
                .filter(|t| !t.is_empty())
            {
                if !tasks.iter().any(|x| x == t) {
                    tasks.push(t.to_string());
                }
            }
            if let Some(t) = a
                .get("transcript")
                .and_then(|t| t.as_str())
                .filter(|t| !t.is_empty())
            {
                if !logs.iter().any(|x| x == t) {
                    logs.push(t.to_string());
                }
            }
        }
        if let Some(t) = f
            .pointer("/task/path")
            .and_then(|t| t.as_str())
            .filter(|t| !t.is_empty())
        {
            if !tasks.iter().any(|x| x == t) {
                tasks.push(t.to_string());
            }
        }
    }
    for t in &tasks {
        o.push_str(&format!("   - 修正ループのタスク: {t} \n"));
    }
    for t in &logs {
        o.push_str(&format!("   - 開発役とのやりとりの記録: {t} \n"));
    }
    if tasks.is_empty() && logs.is_empty() {
        o.push_str("   - 修正ループのタスクとやりとりの記録: なし（開発役を呼ぶ前に終わった）\n");
    }
    if let Some(f) = fix {
        for u in unplaced_of(f, sc) {
            match &u.draft {
                Some(d) => o.push_str(&format!("   - 置かれなかった下書き（{}）: {d} \n", u.check)),
                None => o.push_str(&format!(
                    "   - 置かれなかった下書き（{}）: 残せなかった\n",
                    u.check
                )),
            }
        }
    }
    let commit_of = |x: Option<&serde_json::Value>| {
        x.and_then(|b| b.get("commit"))
            .and_then(|c| c.as_str())
            .filter(|c| !c.is_empty())
            .map(short)
    };
    let mut tools = vec![format!(
        "kantoku {}",
        commit_of(v.get("kantoku")).unwrap_or_else(|| "（分からない）".into())
    )];
    if let Some(t) = v.get("tools").and_then(|t| t.as_object()) {
        for (name, b) in t {
            tools.push(format!(
                "{name} {}",
                commit_of(Some(b)).unwrap_or_else(|| "（分からない）".into())
            ));
        }
    }
    o.push_str(&format!(
        "   - 使った道具（名前と作ったときの commit）: {}\n",
        tools.join("、")
    ));
    o
}

/// シナリオを止めたときの詰まりの発見（`kind: stuck`・`from: watcher`）を台本の `state/findings/` に置く。
/// 詳しい説明に、数えた回ごとの時刻・結果・判定と記録の場所、使った道具を並べる。置いた発見の id を返す。
fn place_stopped_finding(
    root: &Path,
    sc: &str,
    runs: &[String],
    why: &str,
    inv: Option<&crate::investigate::Summary>,
) -> Result<String, String> {
    use crate::redact::RedactedWrites;
    let mut project = notice::open_project(root)?;
    let today = chrono::Local::now().format("%Y%m%d").to_string();
    let fid = notice::stuck::next_finding_id(&project, Some(sc), &today);
    let sections = runs
        .iter()
        .enumerate()
        .map(|(i, r)| stopped_run_section(root, sc, i + 1, r))
        .collect::<Vec<_>>()
        .join("\n");
    let sections = if sections.is_empty() {
        "（回の記録は残っていません）\n".to_string()
    } else {
        sections
    };
    let mut extra = serde_json::Map::new();
    extra.insert(
        STOPPED_MARK.into(),
        serde_json::json!({ "scenario": sc, "runs": runs }),
    );
    let mut detail = format!(
        "Kantoku のデーモンが自動で回した {sc} の修正ループを止めました（{why}）。数えが 0 に戻ってから止まるまでに数えた回ごとに、時刻・結果・判定と、調べるのに要る記録の場所（リポジトリのルートから）を並べます。\n\n{sections}\n止めを外すには kantoku auto-fix --release {sc} を打ちます。相談: sakka consult --finding {fid}"
    );
    add_investigation_to_finding(&mut detail, &mut extra, inv, &project);
    let finding = daihon_core::Finding {
        daihon: 2,
        id: fid.clone(),
        at: chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, false),
        from: daihon_core::FindingFrom::Watcher,
        kind: "stuck".into(),
        summary: format!(
            "Kantoku のデーモンが {sc} を止めました（{why}）。調べるのに要る、数えた {} 回の記録の場所を詳しい説明に並べています",
            runs.len()
        ),
        detail: Some(detail),
        suggestion: None,
        scenario: Some(sc.into()),
        check: None,
        spike: None,
        persona: None,
        rehearsal: None,
        extra,
    };
    project
        .add_finding_redacted(finding)
        .map_err(|e| e.to_string())?;
    Ok(fid)
}

fn short(sha: &str) -> String {
    sha.chars().take(7).collect()
}

/// 直しの行き先。
enum Disposal {
    /// 直しが残っていない。
    Nothing,
    /// 作業中のフォルダに残して待つ（git を書き換えなかったわけの印と文）。
    Left(Option<(String, String)>),
    /// dev に入れた（締めの一覧に出た文書とテストを聞かずに入れたときは、そのファイル）。
    Merged { branch: String, merge: String, doc_edits: Vec<crate::auto_merge::DocEdit> },
    /// ブランチに残した（dev に入れようとして入れられなかったときは、その誤り）。
    Kept { branch: String, error: Option<String> },
    /// オーナーの判断待ちにした。
    Decision { branch: String, finding: String, items: Vec<String> },
    /// 入れようとしたが、製品のファイルがぶつかったか、入れたあとの中身で見張り直すと通らなかったので、
    /// 入れずにブランチに残した（行は止めず、順番待ちのまま）。
    NotMerged { branch: String, error: crate::auto_merge::MergeError },
}

impl Disposal {
    fn branch(&self) -> Option<String> {
        match self {
            Disposal::Nothing | Disposal::Left(_) => None,
            Disposal::Merged { branch, .. }
            | Disposal::Kept { branch, .. }
            | Disposal::Decision { branch, .. }
            | Disposal::NotMerged { branch, .. } => Some(branch.clone()),
        }
    }
}

/// 台本全体の自動のチェックのうち、状態が `want` のもの（`<シナリオ>/<チェック>`）。
fn auto_checks_in(project: &daihon_core::Project, want: daihon_core::CheckStatus) -> std::collections::BTreeSet<String> {
    use daihon_core::{status_report, Mode};
    let report = status_report(&project.script);
    let mut set = std::collections::BTreeSet::new();
    for v in &report.scenarios {
        for c in v.steps.iter().flat_map(|s| &s.checks) {
            if c.mode == Mode::Auto && c.status == want {
                set.insert(format!("{}/{}", v.id, c.id));
            }
        }
    }
    set
}

/// 見張り直しの `kantoku watch` の時間の上限。
const RECHECK_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// 入れたあとの中身（一時の作業コピーの台本のルート `wroot`）で、モデルを使わずに台本全体を見張り直す
/// （`kantoku watch --once --no-model --force --ignore-dependencies`。記録はその作業コピーの台本に書かれる）。
fn run_recheck_watch(s: &Shared, wroot: &Path, ctl: &Ctl) -> Result<(), String> {
    let log_dir = wroot.join(".kantoku");
    let _ = std::fs::create_dir_all(&log_dir);
    let log_path = log_dir.join("merge-recheck.log");
    let err_f = std::fs::File::create(&log_path).map_err(|e| format!("{} に書けません: {e}", log_path.display()))?;
    let mut cmd = Command::new(&s.fix_exe);
    // 担当のシナリオが after で待つシナリオが通っていなくても、担当のシナリオを走らせる（--ignore-dependencies）。
    cmd.arg("watch").arg("--root").arg(wroot).args(["--once", "--no-model", "--force", "--ignore-dependencies"]);
    cmd.current_dir(wroot).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::from(err_f));
    // 詰まりの知らせと発見は出さない（入れる前の確かめなので）。
    cmd.env(RUN_ENV, "1");
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    if s.stop.load(Ordering::SeqCst) {
        return Err("デーモンを止めたので、見張り直しをしませんでした".into());
    }
    let mut child = cmd.spawn().map_err(|e| format!("{} を起動できません: {e}", s.fix_exe.display()))?;
    let pid = child.id();
    // dev に入れる前の見張り直しは、デーモンを止めたときだけ止める（ほかの回が止まっても最後まで回す）。
    set_child(s, ctl, Some(pid));
    let started = Instant::now();
    let result = loop {
        if let Ok(Some(status)) = child.try_wait() {
            break match status.code() {
                Some(0) | Some(1) => Ok(()),
                code => Err(format!(
                    "見張り直しの kantoku watch が終了コード {} で終わりました: {}",
                    code.map(|c| c.to_string()).unwrap_or_else(|| "なし".into()),
                    tail_lines(&std::fs::read_to_string(&log_path).unwrap_or_default(), 5)
                )),
            };
        }
        if s.stop.load(Ordering::SeqCst) {
            kill_tree(pid);
            let _ = child.wait();
            break Err("デーモンを止めたので、見張り直しを途中で止めました".into());
        }
        if started.elapsed() >= RECHECK_TIMEOUT {
            kill_tree(pid);
            let _ = child.wait();
            break Err("見張り直しが時間の上限を超えました".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    set_child(s, ctl, None);
    result
}

/// 直しのブランチ `branch` を dev に入れる。状態の記録は文字で merge せず、入れたあとの中身で台本全体を
/// 見張り直して付け直す（[`crate::auto_merge::merge_with_recheck`]）。見張り直して、担当のシナリオ `sc` の
/// 自動のチェックが通らないか、dev で通っていたチェックが落ちたら入れない。
fn merge_branch(s: &Shared, root: &Path, sc: &str, branch: &str, message: &str, ctl: &Ctl) -> Result<String, crate::auto_merge::MergeError> {
    use crate::auto_merge::{self as am, MergeError};
    // dev に入れるのは 1 本ずつ（登録したフォルダで）。ほかの回が入れ終えるのを待つ。
    let _merging = s.merging.lock();
    let top = am::eligibility(root).map_err(|ne| MergeError::Other(ne.describe()))?;
    let project = notice::open_project(root).map_err(MergeError::Other)?;
    let root_c = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let root_rel = root_c.strip_prefix(&top).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    let prefix = am::state_prefix(&root_rel, &project.script.dir);
    let passed_before = auto_checks_in(&project, daihon_core::CheckStatus::Passed);
    let recheck = |w: &Path| -> Result<am::Recheck, String> {
        let wroot = if root_rel.is_empty() { w.to_path_buf() } else { w.join(&root_rel) };
        log(&format!("{sc}: {branch} を入れたあとの中身で、台本全体を見張り直します"));
        run_recheck_watch(s, &wroot, ctl)?;
        let p = notice::open_project(&wroot)?;
        let failed = auto_checks_in(&p, daihon_core::CheckStatus::Failed);
        Ok(am::Recheck {
            unpassed: unpassed_auto_checks(&p, sc),
            regressed: passed_before.intersection(&failed).cloned().collect(),
        })
    };
    let r = am::merge_with_recheck(&top, branch, &prefix, message, &recheck);
    if r.is_ok() {
        refresh_merged_baseline(root, sc);
    }
    r
}

/// ぶつかったか見張り直しで通らなかったので、入れずに順番待ちに戻したときの知らせ（種類・題・本文・data）。
/// `lead` は本文の頭に置く文。
fn not_merged_notice(sc: &str, branch: &str, e: &crate::auto_merge::MergeError, lead: &str) -> (&'static str, String, String, serde_json::Value) {
    use crate::auto_merge::MergeError;
    match e {
        MergeError::Conflict(files) => (
            "merge_conflict",
            format!("自動の修正ループ: {sc} の直しは dev とぶつかったので、入れずに順番待ちに戻しました"),
            format!(
                "{lead}ブランチ {branch} を dev に入れようとしましたが、製品のファイルが dev とぶつかったので、入れていません（merge はやめ、dev も作業中のフォルダも入れる前のままです）。\nぶつかったファイル:\n{}\n行は止めずに、{sc} を修正ループの順番待ちに戻しました。次の回で、いまの dev から作り直します。ブランチ {branch} は残っています。入れられずに終わった回には数えません。\n",
                files.iter().map(|f| format!("  - {f}")).collect::<Vec<_>>().join("\n")
            ),
            serde_json::json!({ "branch": branch, "conflicts": files }),
        ),
        MergeError::Recheck { unpassed, regressed } => {
            let mut all: Vec<String> = unpassed.clone();
            for r in regressed {
                if !all.contains(r) {
                    all.push(r.clone());
                }
            }
            let mut lines = String::new();
            if !unpassed.is_empty() {
                lines.push_str(&format!(
                    "担当のシナリオの自動のチェックで、通っていないもの:\n{}\n",
                    unpassed.iter().map(|id| format!("  - {id}")).collect::<Vec<_>>().join("\n")
                ));
            }
            if !regressed.is_empty() {
                lines.push_str(&format!(
                    "dev で通っていて、入れたあとの中身で落ちたチェック:\n{}\n",
                    regressed.iter().map(|id| format!("  - {id}")).collect::<Vec<_>>().join("\n")
                ));
            }
            (
                "merge_recheck_failed",
                format!("自動の修正ループ: {sc} の直しは、入れたあとの中身で通らないので、入れずに順番待ちに戻しました"),
                format!(
                    "{lead}ブランチ {branch} を dev に入れたあとの中身で、モデルを使わずに台本全体を見張り直すと、通らないチェックがあったので、入れていません（dev も作業中のフォルダも入れる前のままです）。\n{lines}行は止めずに、{sc} を修正ループの順番待ちに戻しました。次の回で、いまの dev から作り直します。ブランチ {branch} は残っています。入れられずに終わった回には数えません。\n"
                ),
                serde_json::json!({ "branch": branch, "unpassed": all, "regressed": regressed }),
            )
        }
        MergeError::Other(e) => ("merge_failed", format!("自動の修正ループ: {sc} の直しを dev に入れられませんでした"), e.clone(), serde_json::json!({ "branch": branch, "error": e })),
    }
}

/// 判断待ちを見直す（git は書き換えない）。
///
/// * 判断待ちのブランチの先頭が、いまの `dev` の先頭の祖先なら（人が手で `dev` に入れた）、その判断待ちを外し、
///   `dev` に入ったものとして扱う（前の回は `merged`。また回す対象にも止めた行にもしない）。知らせ
///   （`merged_by_hand`）は外したときに 1 回だけ書く。
/// * 判断待ちの発見が `triage.md` で仕分けられていて、ページで選ばれた記録が無ければ `triaged` を立てる
///   （カードがページに出ないので、`kantoku auto-fix --release <シナリオ>` で外す）。
fn sweep_decisions(s: &Shared, regs: &Repos) {
    for reg in &regs.repos {
        sweep_repo_decisions(&s.state_dir, &reg.root);
    }
}

/// 登録したフォルダ `key` 1 つの判断待ちを見直す（[`sweep_decisions`]）。
fn sweep_repo_decisions(state_dir: &Path, key: &str) {
    let st = load_state(state_dir);
    {
        let Some(memo) = st.repos.get(key) else { return };
        if memo.decisions.is_empty() {
            return;
        }
        let root = PathBuf::from(key);
        let top = crate::auto_merge::toplevel(&root);
        let project = notice::open_project(&root).ok();
        // (発見, 手で dev に入ったか, 仕分けたか)
        let mut seen: Vec<(String, bool, bool)> = Vec::new();
        for d in &memo.decisions {
            let in_dev = top.as_deref().and_then(|t| crate::auto_merge::branch_in_dev(t, &d.branch)) == Some(true);
            let triaged = project.as_ref().is_some_and(|p| {
                p.script.triage.iter().any(|t| t.finding == d.finding) && owner_choice(p, &d.finding).is_none()
            });
            seen.push((d.finding.clone(), in_dev, triaged));
        }
        let dev_head = top.as_deref().and_then(|t| crate::auto_merge::rev_parse(t, "refs/heads/dev"));
        let r = update(state_dir, |_, st| {
            let memo = st.repos.entry(key.to_string()).or_default();
            let mut merged: Vec<Decision> = Vec::new();
            for (fid, in_dev, triaged) in &seen {
                let Some(i) = memo.decisions.iter().position(|d| &d.finding == fid) else { continue };
                if *in_dev {
                    merged.push(memo.decisions.remove(i));
                } else {
                    memo.decisions[i].triaged = *triaged;
                }
            }
            for d in &merged {
                memo.last = Some(LastRun {
                    scenario: d.scenario.clone(),
                    outcome: "merged".into(),
                    branch: Some(d.branch.clone()),
                    at: Some(now_rfc3339()),
                    rebuilt: false,
                    unpassed: None,
                    doc_edits: Vec::new(),
                    merge_commit: None,
                });
            }
            merged
        });
        let merged = match r {
            Ok(m) => m,
            Err(e) => {
                log(&e);
                return;
            }
        };
        for d in merged {
            let sc = d.scenario.as_str();
            refresh_merged_baseline(&root, sc);
            notify(
                &root,
                "merged_by_hand",
                Some(sc),
                format!("自動の修正ループ: 判断待ちの {sc} の直しは、手で dev に入ったので、判断待ちを外しました"),
                format!(
                    "判断待ちのブランチ {} の先頭が、いまの dev の先頭（{}）の祖先になっていました。手で dev に入ったものとして、判断待ちを外しました（発見 {}）。デーモンは git を書き換えていません。{sc} はまた回す対象にも止めた行にもしていません。\n",
                    d.branch,
                    dev_head.as_deref().map(short).unwrap_or_default(),
                    d.finding
                ),
                serde_json::json!({ "branch": d.branch, "finding": d.finding, "dev": dev_head }),
            );
            log(&format!("{sc}: 判断待ちのブランチ {} が手で dev に入ったので、判断待ちを外しました", d.branch));
        }
    }
}

/// 判断待ちのブランチが、いまの dev にきれいに入るかを確かめて控え、入らなくなったら判断待ちごとに 1 回だけ知らせる
/// （作業中のフォルダは変えない）。
fn check_decisions(s: &Shared, regs: &Repos) {
    use crate::auto_merge as am;
    let st = load_state(&s.state_dir);
    for reg in &regs.repos {
        let Some(memo) = st.repos.get(&reg.root) else { continue };
        if memo.decisions.is_empty() {
            continue;
        }
        let root = PathBuf::from(&reg.root);
        let Ok(top) = am::eligibility(&root) else { continue };
        let Ok(project) = notice::open_project(&root) else { continue };
        let root_c = std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
        let root_rel = root_c.strip_prefix(&top).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        let prefix = am::state_prefix(&root_rel, &project.script.dir);
        let mut found: Vec<(String, Vec<String>)> = Vec::new();
        for d in &memo.decisions {
            match am::product_conflicts(&top, &d.branch, &prefix) {
                Ok(c) => found.push((d.finding.clone(), c)),
                Err(e) => log(&format!("{}: {e}", d.scenario)),
            }
        }
        let mut notices: Vec<Decision> = Vec::new();
        let r = update(&s.state_dir, |_, st| {
            let memo = st.repos.entry(reg.root.clone()).or_default();
            for (fid, conflicts) in &found {
                let Some(d) = memo.decisions.iter_mut().find(|d| &d.finding == fid) else { continue };
                d.merges_cleanly = Some(conflicts.is_empty());
                d.conflicts = conflicts.clone();
                if !conflicts.is_empty() && !d.conflict_notified {
                    d.conflict_notified = true;
                    notices.push(d.clone());
                }
            }
        });
        if let Err(e) = r {
            log(&e);
            continue;
        }
        for d in notices {
            notify(
                &root,
                "decision_conflict",
                Some(&d.scenario),
                format!("自動の修正ループ: 判断待ちの {} のブランチが dev にきれいに入らなくなりました", d.scenario),
                format!(
                    "判断待ちのブランチ {} は、いまの dev と次のファイルでぶつかるので、dev にきれいに入りません（台本の state/ の記録は文字で merge しないので数えません）:\n{}\nこのまま「{}」を選ぶと、入れずに行を修正ループの順番待ちに戻し、次の回でいまの dev から作り直します（発見 {}）。\n",
                    d.branch,
                    d.conflicts.iter().map(|f| format!("  - {f}")).collect::<Vec<_>>().join("\n"),
                    am::CHOICE_MERGE,
                    d.finding
                ),
                serde_json::json!({ "branch": d.branch, "finding": d.finding, "conflicts": d.conflicts }),
            );
        }
    }
}

/// 残った直しをブランチに残し、`merge_ok` で締めの一覧が空なら dev に入れ、出たものがあれば判断待ちにする。
#[allow(clippy::too_many_arguments)]
fn dispose(
    root: &Path,
    sc: &str,
    verdict: &str,
    merge_ok: bool,
    closing: Option<&crate::auto_merge::ClosingList>,
    before: &std::collections::BTreeSet<String>,
    moved_from: Option<&str>,
    merge: &dyn Fn(&str, &str) -> Result<String, crate::auto_merge::MergeError>,
) -> Disposal {
    use crate::auto_merge as am;
    let top = match am::eligibility(root) {
        Ok(t) => t,
        Err(ne) => return Disposal::Left(Some((ne.code().into(), ne.describe()))),
    };
    let root_c = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let root_rel = root_c.strip_prefix(&top).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    let keep = am::paths_to_keep(&top, before, &root_rel);
    let message = format!("auto-fix: {sc}（判定: {verdict}）\n\nkantoku のデーモンが回した修正ループの直し。");
    // 開発役が dev に commit していたら、その commit ごとブランチに残し、dev を回し始めた時点に戻す。
    let kept = match moved_from {
        Some(base) => am::keep_commits_off_dev(&top, sc, base, &keep, &message).map_err(|(b, e)| match b {
            Some(branch) => Disposal::Kept { branch, error: Some(e) },
            None => {
                log(&format!("{sc} の直しをブランチに残せません: {e}"));
                Disposal::Left(Some(("keep_failed".into(), format!("直しをシナリオごとのブランチに残せませんでした（{e}）"))))
            }
        }),
        None => am::keep_on_branch(&top, sc, &keep, &message).map_err(|e| {
            log(&format!("{sc} の直しをブランチに残せません: {e}"));
            Disposal::Left(Some(("keep_failed".into(), format!("直しをシナリオごとのブランチに残せませんでした（{e}）"))))
        }),
    };
    let branch = match kept {
        Ok(b) => b,
        Err(d) => return d,
    };
    route_branch(root, sc, merge_ok, closing, branch, moved_from, false, merge)
}

/// 作業場所で回した 1 本の直しを、作業場所のブランチに commit し、`merge_ok` で締めの一覧が空なら dev に入れ、
/// 出たものがあれば判断待ちにする。製品の変更も開発役の commit も無ければ（「merge してよい」で状態の記録だけが
/// 変わったときを除く）、何も残さない。
#[allow(clippy::too_many_arguments)]
fn dispose_wt(
    root: &Path,
    w: &WorkTree,
    sc: &str,
    verdict: &str,
    merge_ok: bool,
    closing: Option<&crate::auto_merge::ClosingList>,
    script_dir: &str,
    merge: &dyn Fn(&str, &str) -> Result<String, crate::auto_merge::MergeError>,
) -> Disposal {
    use crate::auto_merge as am;
    let paths = am::paths_to_keep(&w.dir, &std::collections::BTreeSet::new(), &w.root_rel);
    let state = am::state_prefix(&w.root_rel, script_dir);
    let moved = am::rev_parse(&w.dir, "HEAD").as_deref() != Some(w.base.as_str());
    let product = paths.iter().any(|p| !p.starts_with(&state));
    if !moved && !product && !(merge_ok && !paths.is_empty()) {
        return Disposal::Nothing;
    }
    let message = format!("auto-fix: {sc}（判定: {verdict}）\n\nkantoku のデーモンが行ごとの作業場所で回した修正ループの直し。");
    if let Err(e) = am::commit_in_worktree(&w.dir, &paths, &message) {
        log(&format!("{sc} の直しをブランチ {} に残せません: {e}", w.branch));
        return Disposal::Kept { branch: w.branch.clone(), error: Some(format!("直しをブランチ {} に残せませんでした（{e}）", w.branch)) };
    }
    route_branch(root, sc, merge_ok, closing, w.branch.clone(), moved.then_some(w.base.as_str()), true, merge)
}

/// 直しを残したブランチ `branch` を、`merge_ok` で締めの一覧が空なら dev に入れ、出たものがあれば判断待ちにする。
#[allow(clippy::too_many_arguments)]
fn route_branch(
    root: &Path,
    sc: &str,
    merge_ok: bool,
    closing: Option<&crate::auto_merge::ClosingList>,
    branch: String,
    moved_from: Option<&str>,
    in_worktree: bool,
    merge: &dyn Fn(&str, &str) -> Result<String, crate::auto_merge::MergeError>,
) -> Disposal {
    use crate::auto_merge as am;
    if !merge_ok {
        return Disposal::Kept { branch, error: None };
    }
    let mut closing = closing.cloned().unwrap_or_default();
    // HEAD が動いたのに締めの一覧に git の動きが無ければ（修正ループの外で動いたときなど）、足して聞く。
    if let Some(base) = moved_from {
        if closing.git_moves.is_empty() {
            closing.git_moves.push(format!("ルート（HEAD {} から動いた）", base.chars().take(7).collect::<String>()));
        }
    }
    // 設定（.daihon.toml の [auto_merge]）は回ごとに読み直す（書き換えたら、次の回から効く）。
    let items = match closing.route(&am::Policy::load(root)) {
        am::Route::Merge(doc_edits) => {
            let message = if doc_edits.is_empty() {
                format!("Merge {branch} into dev（kantoku auto-fix: {sc}）")
            } else {
                format!(
                    "Merge {branch} into dev（kantoku auto-fix: {sc}。判断を待たずに入れた文書とテスト: {}）",
                    doc_edits.iter().map(|d| d.short_line()).collect::<Vec<_>>().join(", ")
                )
            };
            return match merge(&branch, &message) {
                Ok(merge) => Disposal::Merged { branch, merge, doc_edits },
                Err(am::MergeError::Other(e)) => Disposal::Kept { branch, error: Some(e) },
                Err(error) => Disposal::NotMerged { branch, error },
            };
        }
        am::Route::Ask(mut items) => {
            if let (Some(base), true) = (moved_from, in_worktree) {
                items.push(format!(
                    "開発役が作業場所で commit していたので、その commit もブランチ {branch} に残しました（元の commit {}）",
                    base.chars().take(7).collect::<String>()
                ));
            } else if let Some(base) = moved_from {
                items.push(format!(
                    "開発役が dev に commit していたので、その commit もブランチ {branch} に残し、dev を回し始めた時点の commit {} に戻しました",
                    base.chars().take(7).collect::<String>()
                ));
            }
            items
        }
    };
    match place_decision(root, sc, &branch, &items) {
        Ok(finding) => Disposal::Decision { branch, finding, items },
        Err(e) => Disposal::Kept { branch, error: Some(format!("判断待ちの発見を置けませんでした: {e}")) },
    }
}

/// 直しのブランチを dev に入れたあと、最後に merge した時点の控えを入れた時点に新しくする
/// （書けなければ記録だけ残して進む）。
fn refresh_merged_baseline(root: &Path, sc: &str) {
    if let Err(e) = crate::agent_runs::recheck::refresh_merged_baseline(root) {
        log(&format!("{sc} の直しを dev に入れたあと、最後に merge した時点の控えを新しくできません: {e}"));
    }
}

/// 判断待ちの発見に付ける目印のキー。
pub const DECISION_MARK: &str = "kantoku_auto_fix_decision";

/// 判断待ちの発見（`kind: stuck`。選択肢つき）を台本の `state/findings/` に置く。置いた発見の id を返す。
fn place_decision(root: &Path, sc: &str, branch: &str, items: &[String]) -> Result<String, String> {
    use crate::redact::RedactedWrites;
    let mut project = notice::open_project(root)?;
    let today = chrono::Local::now().format("%Y%m%d").to_string();
    let fid = notice::stuck::next_finding_id(&project, Some(sc), &today);
    let mut extra = serde_json::Map::new();
    extra.insert(crate::agent_runs::script_stop::CHOICES_KEY.into(), crate::auto_merge::decision_choices(branch));
    extra.insert(DECISION_MARK.into(), serde_json::json!({ "scenario": sc, "branch": branch }));
    let finding = daihon_core::Finding {
        daihon: 2,
        id: fid.clone(),
        at: chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, false),
        from: daihon_core::FindingFrom::Watcher,
        kind: "stuck".into(),
        summary: format!(
            "判断待ち: {sc} の直しは判定が「merge してよい」でしたが、締めの一覧に出たものがあるので dev に入れていません（{}）。直しはブランチ {branch} に残っています",
            items.join("。")
        ),
        detail: Some(format!(
            "Kantoku のデーモンが自動で回した修正ループの直しです。判定は「merge してよい」でしたが、締めの一覧に次のものが出たので、自動では dev に入れていません。\n{}\n直しはブランチ {branch} に残し、作業中のフォルダを dev の先頭に戻しました。差分は git diff dev...{branch} で読めます。{}・{}・{} のどれかを選ぶと、デーモンが次に見るときに反映します。決まるまで、このシナリオは回しません。",
            items.iter().map(|l| format!("- {l}")).collect::<Vec<_>>().join("\n"),
            crate::auto_merge::CHOICE_MERGE,
            crate::auto_merge::CHOICE_REQUEUE,
            crate::auto_merge::CHOICE_STOP,
        )),
        suggestion: None,
        scenario: Some(sc.into()),
        check: None,
        spike: None,
        persona: None,
        rehearsal: None,
        extra,
    };
    project.add_finding_redacted(finding).map_err(|e| e.to_string())?;
    Ok(fid)
}

/// オーナーが判断待ちの発見 `finding` に、ページで選んだ選択肢の文（一番新しいもの）。
fn owner_choice(project: &daihon_core::Project, finding: &str) -> Option<String> {
    project
        .script
        .state
        .findings
        .iter()
        .filter(|f| f.from == daihon_core::FindingFrom::Human)
        .filter(|f| f.extra.get("answers").and_then(|v| v.as_str()) == Some(finding))
        .filter_map(|f| f.extra.get("choice").and_then(|v| v.as_str()).map(|c| (f.at.clone(), c.trim().to_string())))
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, c)| c)
}

/// ページで選ばれた判断待ちを反映する（`dev に入れる`・`修正ループの順番待ちに戻す`・`このシナリオを止める`）。
fn apply_decisions(s: &Shared, regs: &Repos) {
    use crate::auto_merge as am;
    let st = load_state(&s.state_dir);
    for reg in &regs.repos {
        let Some(memo) = st.repos.get(&reg.root) else { continue };
        if memo.decisions.is_empty() {
            continue;
        }
        let root = PathBuf::from(&reg.root);
        let Ok(project) = notice::open_project(&root) else { continue };
        for d in &memo.decisions {
            let Some(choice) = owner_choice(&project, &d.finding) else { continue };
            let sc = d.scenario.as_str();
            let branch = d.branch.as_str();
            // (知らせの理由, 題, 本文, data, シナリオを止めるか, 前の回に残す結果)
            let (reason, title, body, extra, stop, last): (&str, String, String, serde_json::Value, bool, Option<&str>) =
                match choice.as_str() {
                    am::CHOICE_MERGE => {
                        // 見張り直しのあいだは、1 本を回すときと同じ鍵を持つ（デーモンが起き直さないように）。
                        let r = {
                            let _gate = s.gate.lock();
                            merge_branch(s, &root, sc, branch, &format!("Merge {branch} into dev（kantoku auto-fix: {sc}。オーナーの判断）"), &Ctl::side())
                        };
                        match r {
                            Ok(merge) => (
                                "merged",
                                format!("自動の修正ループ: {sc} の直しを dev に入れました（あなたの判断）"),
                                format!(
                                    "ページで「{}」が選ばれたので、ブランチ {branch} を dev に早送りでない merge で入れました（merge の commit: {}）。push も main への merge もしていません。ブランチは消していません。\n",
                                    am::CHOICE_MERGE,
                                    short(&merge)
                                ),
                                serde_json::json!({ "branch": branch, "finding": d.finding, "choice": choice, "merge_commit": merge }),
                                false,
                                Some("merged"),
                            ),
                            Err(e @ (am::MergeError::Conflict(_) | am::MergeError::Recheck { .. })) => {
                                let (reason, title, body, mut extra) = not_merged_notice(
                                    sc,
                                    branch,
                                    &e,
                                    &format!("ページで「{}」が選ばれたので、", am::CHOICE_MERGE),
                                );
                                extra["finding"] = serde_json::Value::String(d.finding.clone());
                                extra["choice"] = serde_json::Value::String(choice.clone());
                                (reason, title, body, extra, false, Some(reason))
                            }
                            Err(am::MergeError::Other(e)) => (
                                "merge_failed",
                                format!("自動の修正ループ: {sc} の直しを dev に入れられませんでした"),
                                format!(
                                    "ページで「{}」が選ばれましたが、ブランチ {branch} を dev に入れられませんでした（{e}）。ブランチは残っています。このシナリオは止めました（kantoku auto-fix --release {sc} で外れます）。\n",
                                    am::CHOICE_MERGE
                                ),
                                serde_json::json!({ "branch": branch, "finding": d.finding, "choice": choice, "error": e }),
                                true,
                                None,
                            ),
                        }
                    }
                    am::CHOICE_REQUEUE => (
                        "requeued",
                        format!("自動の修正ループ: {sc} を修正ループの順番待ちに戻しました（あなたの判断）"),
                        format!(
                            "ページで「{}」が選ばれたので、{sc} をまた回す対象に戻しました。ブランチ {branch} は残っています。\n",
                            am::CHOICE_REQUEUE
                        ),
                        serde_json::json!({ "branch": branch, "finding": d.finding, "choice": choice }),
                        false,
                        None,
                    ),
                    am::CHOICE_STOP => (
                        "scenario_stopped",
                        format!("自動の修正ループ: {sc} を止めました（あなたの判断）"),
                        format!(
                            "ページで「{}」が選ばれたので、{sc} はもう選びません。ブランチ {branch} は残っています。kantoku auto-fix --release {sc} を打つと止めが外れます。\n",
                            am::CHOICE_STOP
                        ),
                        serde_json::json!({ "branch": branch, "finding": d.finding, "choice": choice }),
                        true,
                        None,
                    ),
                    // 「Sakka と相談する」など、デーモンが反映しない選択肢は、判断待ちのまま残す。
                    _ => continue,
                };
            let finding = d.finding.clone();
            let r = update(&s.state_dir, |_, st| {
                let memo = st.repos.entry(reg.root.clone()).or_default();
                memo.decisions.retain(|x| x.finding != finding);
                if stop {
                    memo.scenario_mut(sc).stopped = true;
                }
                if let Some(o) = last {
                    memo.last = Some(LastRun {
                        scenario: sc.into(),
                        outcome: o.into(),
                        branch: Some(branch.into()),
                        at: Some(now_rfc3339()),
                        rebuilt: false,
                        unpassed: None,
                        doc_edits: Vec::new(),
                        merge_commit: None,
                    });
                }
            });
            if let Err(e) = r {
                log(&e);
                continue;
            }
            notify(&root, reason, Some(sc), title, body, extra);
            log(&format!("{sc}: 判断待ちを反映しました（{choice}）"));
        }
    }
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
        let unknown = r#"{"merge":"blocked","rechecked":false,"attempts":[{"worker_exit_code":0}],"tools":[{"name":"daihon","source_check":"unknown"}]}"#;
        assert!(needs_rebuild(unknown), "比べられないときも、違うときと同じに作り直す");
        assert_eq!(stale_tools(&serde_json::from_str(unknown).unwrap()), ["daihon"]);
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
    fn count_unplaced_defaults_to_false_and_can_be_turned_on() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(CONFIG_FILE), r#"{"runs_per_day":5,"run_time":"40s"}"#).unwrap();
        let l = load_limits(dir.path()).unwrap();
        assert!(!l.count_unplaced);
        assert!(serde_json::to_value(&l).unwrap().get("count_unplaced").is_none());
        std::fs::write(dir.path().join(CONFIG_FILE), r#"{"runs_per_day":5,"run_time":"40s","count_unplaced":true}"#).unwrap();
        assert!(load_limits(dir.path()).unwrap().count_unplaced);
    }

    #[test]
    fn same_reason_stop_defaults_to_true_and_can_be_turned_off() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(CONFIG_FILE), r#"{"runs_per_day":5,"run_time":"40s"}"#).unwrap();
        assert!(load_limits(dir.path()).unwrap().same_reason_stop);
        std::fs::write(dir.path().join(CONFIG_FILE), r#"{"runs_per_day":5,"run_time":"40s","same_reason_stop":false}"#)
            .unwrap();
        assert!(!load_limits(dir.path()).unwrap().same_reason_stop);
    }

    #[test]
    fn same_reason_compares_the_outcome_and_the_set_of_unpassed_checks() {
        let ab = vec!["a/s1-c1".to_string(), "a/s2-c1".to_string()];
        let ba = vec!["a/s2-c1".to_string(), "a/s1-c1".to_string()];
        let first = FailReason::new("merge_blocked", Some(&ab), "2026-12-10T10:00:00+09:00");
        // 並びは問わない。
        assert!(FailReason::new("merge_blocked", Some(&ba), "t").same_as(&first));
        // 集まりが違えば違う。
        assert!(!FailReason::new("merge_blocked", Some(&ab[..1]), "t").same_as(&first));
        // 結果の種類が違えば違う。
        assert!(!FailReason::new("run_time", Some(&ab), "t").same_as(&first));
        // run_time は時間の上限で終わったことそのものが理由（通っていないチェックは見ない）。
        let rt = FailReason::new("run_time", Some(&ab), "t");
        assert!(FailReason::new("run_time", Some(&ab[..1]), "t").same_as(&rt));
        // 数えられなかった（台本を開けなかった）ときは同じと言わない。
        let none = FailReason::new("merge_blocked", None, "t");
        assert!(!FailReason::new("merge_blocked", None, "t").same_as(&none));
    }

    #[test]
    fn release_clears_the_previous_reason() {
        let dir = tempfile::tempdir().unwrap();
        let root = Path::new("/r");
        update(dir.path(), |_, st| {
            let sm = st.repos.entry("/r".into()).or_default().scenario_mut("a");
            sm.failures = 2;
            sm.stopped = true;
            sm.last_reason = Some(FailReason::new("run_time", None, "2026-12-10T10:00:00+09:00"));
        })
        .unwrap();
        release(dir.path(), root, "a").unwrap();
        let st = load_state(dir.path());
        let sm = st.repos["/r"].scenario("a").unwrap();
        assert_eq!(sm.failures, 0);
        assert!(sm.last_reason.is_none());
    }

    #[test]
    fn release_forgets_the_counted_runs() {
        let dir = tempfile::tempdir().unwrap();
        update(dir.path(), |_, st| {
            let sm = st.repos.entry("/r".into()).or_default().scenario_mut("a");
            sm.failures = 2;
            sm.stopped = true;
            sm.counted_runs = vec![
                format!("{RUNS_DIR}/x-a.json"),
                format!("{RUNS_DIR}/y-a.json"),
            ];
        })
        .unwrap();
        release(dir.path(), Path::new("/r"), "a").unwrap();
        assert!(load_state(dir.path()).repos["/r"]
            .scenario("a")
            .unwrap()
            .counted_runs
            .is_empty());
    }

    fn meta(stamp: &str) -> RunMeta {
        let mut tools = serde_json::Map::new();
        tools.insert(
            "daihon".into(),
            serde_json::json!({ "name": "daihon", "commit": "abcdef0123456789" }),
        );
        RunMeta {
            started_at: "2026-12-10T10:00:00+09:00".into(),
            stamp: stamp.into(),
            head: Some("1111111111111111111111111111111111111111".into()),
            kantoku: serde_json::json!({ "name": "kantoku", "commit": "0123456789abcdef" }),
            tools,
        }
    }

    #[test]
    fn run_records_are_not_overwritten_and_keep_the_newest() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let fix = serde_json::json!({ "merge": "blocked", "scenario": "a" });
        let a = write_run_record(
            root,
            "a",
            &meta("20261210-100000"),
            "merge_blocked",
            None,
            Some(fix.clone()),
        )
        .unwrap();
        let b = write_run_record(
            root,
            "a",
            &meta("20261210-100000"),
            "merge_blocked",
            None,
            None,
        )
        .unwrap();
        assert_eq!(a, format!("{RUNS_DIR}/20261210-100000-a.json"));
        assert_ne!(a, b);
        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(root.join(&a)).unwrap()).unwrap();
        assert_eq!(v["scenario"], "a");
        assert_eq!(v["outcome"], "merge_blocked");
        assert_eq!(v["fix"], fix);
        assert_eq!(v["kantoku"]["commit"], "0123456789abcdef");
        assert_eq!(v["tools"]["daihon"]["commit"], "abcdef0123456789");
        let w: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(root.join(&b)).unwrap()).unwrap();
        assert!(w["fix"].is_null());

        let runs = root.join(RUNS_DIR);
        for i in 0..5 {
            std::fs::write(runs.join(format!("20261209-00000{i}-z.json")), "{}").unwrap();
        }
        prune_runs(&runs, 3);
        let mut left: Vec<String> = std::fs::read_dir(&runs)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(
            left,
            vec![
                "20261209-000004-z.json",
                "20261210-100000-a-2.json",
                "20261210-100000-a.json"
            ]
        );
    }

    #[test]
    fn stopped_section_lists_the_record_task_log_drafts_and_tools() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let fix = serde_json::json!({
            "merge": "blocked",
            "merge_reason": "担当の a が通っていない",
            "attempts": [{ "task": ".kantoku/tasks/t-a.md", "transcript": ".kantoku/tasks/t-a-attempt1.log" }],
            "unverified": [{ "check": "a/s1-c1", "unplaced": true, "draft": ".kantoku/verify/unplaced/a/s1-c1.sh" }],
        });
        let rec = write_run_record(
            root,
            "a",
            &meta("20261210-100000"),
            "merge_blocked",
            None,
            Some(fix),
        )
        .unwrap();
        let s = stopped_run_section(root, "a", 1, &rec);
        for want in [
            rec.as_str(),
            ".kantoku/tasks/t-a.md ",
            ".kantoku/tasks/t-a-attempt1.log ",
            ".kantoku/verify/unplaced/a/s1-c1.sh ",
            "merge しない（担当の a が通っていない）",
            "kantoku 0123456",
            "daihon abcdef0",
        ] {
            assert!(s.contains(want), "{want} が無い: {s}");
        }
    }

    #[test]
    fn unplaced_checks_are_read_from_the_closing_list_of_the_scenario_only() {
        let v = serde_json::json!({ "unverified": [
            { "check": "a/s1-c3", "unplaced": true, "draft": ".kantoku/verify/unplaced/a/s1-c3-1.sh", "hit_lines": ["5 行目: P=~/w"] },
            { "check": "a/s1-c4", "reason": "モデルが要る" },
            { "check": "b/s1-c1", "unplaced": true, "draft": ".kantoku/verify/unplaced/b/s1-c1-1.sh" }
        ]});
        let u = unplaced_of(&v, "a");
        assert_eq!(u.len(), 1);
        assert_eq!(u[0].check, "a/s1-c3");
        let line = u[0].line();
        assert!(line.starts_with("a/s1-c3: 確かめられなかった（再実行用スクリプトが置かれなかった。"), "{line}");
        assert!(line.contains(".kantoku/verify/unplaced/a/s1-c3-1.sh") && line.contains("P=~/w"), "{line}");
        assert!(!line.contains("落ち") && !line.contains("検証待ち"), "{line}");
        assert!(unplaced_section(&[]).is_empty());
        assert!(unplaced_of(&serde_json::json!({}), "a").is_empty());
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
        assert_eq!(l.agent_limit_patterns_source, "config");
        std::fs::write(dir.path().join(CONFIG_FILE), r#"{"runs_per_day":5,"run_time":"40s"}"#).unwrap();
        let l = load_limits(dir.path()).unwrap();
        assert_eq!(l.poll_duration(), DEFAULT_POLL);
        assert_eq!(l.agent_limit_patterns, DEFAULT_AGENT_LIMIT_PATTERNS.map(String::from).to_vec());
        assert_eq!(l.agent_limit_patterns_source, "default");
        std::fs::write(dir.path().join(CONFIG_FILE), r#"{"runs_per_day":5,"run_time":"40s","agent_limit_patterns":[]}"#).unwrap();
        let l = load_limits(dir.path()).unwrap();
        assert!(l.agent_limit_patterns.is_empty());
        assert_eq!(l.agent_limit_patterns_source, "config");
        let st = AutoFixStatus { limits: Some(l), day: String::new(), runs_today: 0, stopped: None, repos: vec![] };
        assert!(st.render_text().contains("使用量の上限の文（設定）: なし"));
    }

    #[test]
    fn agent_limit_matches_error_text_and_stderr_regardless_of_exit_code() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let write = |name: &str, stdout: &str, stderr: &str| {
            std::fs::write(
                root.join(name),
                format!("# x\n\n## プロンプト\n\np\n\n## 標準出力\n\n{stdout}\n\n## 標準エラー\n\n{stderr}\n\n## CLI のエラー\n\n\n"),
            )
            .unwrap();
        };
        let pats: Vec<String> = DEFAULT_AGENT_LIMIT_PATTERNS.map(String::from).to_vec();
        let att = |t: &str, code: i64, err: &str| serde_json::json!({"transcript": t, "worker_exit_code": code, "worker_error_text": err});
        // エラーとして出した文（終了コード 0）。大文字と小文字は区別しない。
        write("a.md", "ok", "");
        let h = agent_limit_hit(root, &[att("a.md", 0, "FAKE-1: Hit Your Session Limit")], &pats).unwrap();
        assert_eq!(h.pattern, "hit your session limit");
        assert_eq!(h.code, 0);
        assert!(h.tail.contains("FAKE-1"));
        // 標準エラー（終了コード 0）。
        write("b.md", "KANTOKU_SUMMARY: x", "FAKE-2: Usage Limit Reached");
        let h = agent_limit_hit(root, &[att("b.md", 0, "")], &pats).unwrap();
        assert_eq!(h.pattern, "usage limit reached");
        // 返事の文だけ（終了コード 0）は当てない。エラーの文が上限でなくても当てない。
        write("c.md", "hit your session limit の話を書いた", "");
        assert!(agent_limit_hit(root, &[att("c.md", 0, "something else")], &pats).is_none());
        // 終了コードが 0 でなければ、標準出力にも当てる。
        assert_eq!(agent_limit_hit(root, &[att("c.md", 1, "")], &pats).unwrap().code, 1);
        // 空の設定ならどれにも当てない。
        assert!(agent_limit_hit(root, &[att("a.md", 0, "hit your session limit")], &[]).is_none());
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

#[cfg(test)]
mod decision_sweep_tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// 台本（判断待ちの発見つき）のある git のリポジトリと、判断待ちのブランチを作る。
    fn repo_with_decision(dir: &Path, state_dir: &Path) -> String {
        std::fs::write(dir.join(".daihon.toml"), "script_dir = \"daihon\"\n").unwrap();
        std::fs::create_dir_all(dir.join("daihon/state/findings")).unwrap();
        std::fs::write(dir.join("daihon/spec.md"), "# 試し\n").unwrap();
        std::fs::write(dir.join("daihon/scenarios.md"), "# シナリオ一覧\n\n## シナリオ\n\n- `a` [P1] @p: 試し\n").unwrap();
        std::fs::write(
            dir.join("daihon/state/findings/f-20261212-a-1.json"),
            r#"{"daihon":2,"id":"f-20261212-a-1","at":"2026-12-12T00:00:00+09:00","from":"watcher","kind":"stuck","scenario":"a","summary":"判断待ち"}"#,
        )
        .unwrap();
        std::fs::write(dir.join(".gitignore"), ".kantoku/\n").unwrap();
        git(dir, &["init", "-q", "-b", "dev"]);
        git(dir, &["config", "user.name", "t"]);
        git(dir, &["config", "user.email", "t@example.invalid"]);
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-qm", "base"]);
        git(dir, &["checkout", "-q", "-b", "auto-fix/a"]);
        std::fs::write(dir.join("fixed.txt"), "x\n").unwrap();
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-qm", "fix"]);
        git(dir, &["checkout", "-q", "dev"]);
        let key = std::fs::canonicalize(dir).unwrap().to_string_lossy().into_owned();
        update(state_dir, |_, st| {
            st.repos.entry(key.clone()).or_default().decisions.push(Decision {
                scenario: "a".into(),
                finding: "f-20261212-a-1".into(),
                branch: "auto-fix/a".into(),
                merges_cleanly: None,
                conflicts: Vec::new(),
                conflict_notified: false,
                triaged: false,
            });
        })
        .unwrap();
        key
    }

    fn merged_by_hand_lines(dir: &Path) -> Vec<serde_json::Value> {
        std::fs::read_to_string(dir.join(".kantoku/notifications.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .filter(|v| v["data"]["reason"] == "merged_by_hand")
            .collect()
    }

    #[test]
    fn a_decision_merged_into_dev_by_hand_is_dropped_once_without_touching_git() {
        let repo = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let key = repo_with_decision(repo.path(), state.path());
        sweep_repo_decisions(state.path(), &key);
        let memo = load_state(state.path()).repos[&key].clone();
        assert_eq!(memo.decisions.len(), 1, "まだ dev に入っていない判断待ちは残す");
        assert!(!memo.decisions[0].triaged);
        assert!(merged_by_hand_lines(repo.path()).is_empty());

        git(repo.path(), &["merge", "--no-ff", "--no-edit", "auto-fix/a"]);
        let m = git(repo.path(), &["rev-parse", "dev"]);
        sweep_repo_decisions(state.path(), &key);
        sweep_repo_decisions(state.path(), &key);
        assert_eq!(git(repo.path(), &["rev-parse", "dev"]), m, "git は書き換えない");
        let memo = load_state(state.path()).repos[&key].clone();
        assert!(memo.decisions.is_empty());
        let last = memo.last.clone().unwrap();
        assert_eq!(last.outcome, "merged");
        assert_eq!(last.branch.as_deref(), Some("auto-fix/a"));
        assert!(memo.scenario("a").is_none_or(|s| !s.stopped));
        let lines = merged_by_hand_lines(repo.path());
        assert_eq!(lines.len(), 1, "知らせは 1 回だけ");
        assert_eq!(lines[0]["data"]["branch"], "auto-fix/a");
        assert_eq!(lines[0]["data"]["scenario"], "a");
        assert!(lines[0]["body"].as_str().unwrap_or_default().contains("手で dev に入った"), "{}", lines[0]);
    }

    #[test]
    fn a_triaged_decision_is_marked_and_release_drops_it_keeping_the_branch() {
        let repo = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let key = repo_with_decision(repo.path(), state.path());
        std::fs::write(repo.path().join("daihon/triage.md"), "# 発見の仕分け\n\n- `f-20261212-a-1` [declined]: 試しの仕分け\n").unwrap();
        sweep_repo_decisions(state.path(), &key);
        let status = offline_status(state.path());
        // 登録していないので status の repos には出ない。状態のファイルで確かめる。
        assert!(status.repos.is_empty());
        let memo = load_state(state.path()).repos[&key].clone();
        assert!(memo.decisions[0].triaged);
        let view = RepoStatus {
            root: key.clone(),
            state: "idle".into(),
            reason: None,
            running: None,
            runs: Vec::new(),
            last: None,
            scenarios: Vec::new(),
            decisions: memo.decisions.clone(),
            after_decision: Vec::new(),
        };
        let text = AutoFixStatus { limits: None, day: String::new(), runs_today: 0, stopped: None, repos: vec![view] }.render_text();
        assert!(text.lines().any(|l| l.contains("判断待ち: a") && l.contains("kantoku auto-fix --release a")), "{text}");

        let (_, released) = release_with_decisions(state.path(), Path::new(&key), "a").unwrap();
        assert_eq!(released.len(), 1);
        assert_eq!(released[0].branch, "auto-fix/a");
        assert!(load_state(state.path()).repos[&key].decisions.is_empty());
        git(repo.path(), &["rev-parse", "--verify", "-q", "auto-fix/a"]);
    }
}

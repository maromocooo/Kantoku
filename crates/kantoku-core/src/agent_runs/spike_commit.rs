//! `kantoku spike run` が結果を記録したあとで、Kantoku が書いたもの（先行調査の結果・置いた発見・
//! 試作の箱）だけをその場で commit する（Issue #77）。
//!
//! `.daihon.toml` の `[commit]` の表に `spikes = true` があるプロジェクトだけで動く（既定は commit しない）。
//! 形は Daihon の `daihon approve` の commit（approve-commit）に合わせる: 使う人の index（`git add` で
//! 積んだもの）と作業中のフォルダのほかの変更には触らない。一時的な index に HEAD の木を読み込み、
//! 結果・発見・試作の箱だけを足して木と commit を作り、ブランチを進める。進められたときだけ、
//! 使う人の index の、commit に入れたパスの行を、作った commit と同じ中身にそろえる。
//! 試作の箱の中の無視に当たるファイル（箱の `.gitignore` など）は入れない（`git add -f` はしない）。
//!
//! commit しない・できないときは、先行調査の結果は失敗にせず、理由と自分で打つコマンドを返す。

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde::Serialize;

/// 設定の表とキー（`.daihon.toml` の `[commit]` の `spikes`）。
pub const SETTING_TABLE: &str = "commit";
pub const SETTING_KEY: &str = "spikes";

/// 有効にする書き方（締めの行に出す）。
pub const ENABLE_HINT: &str = "有効にするなら .daihon.toml に `[commit]` の表と `spikes = true` の 1 行を書く";

/// `[commit] spikes` の読み取り結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Setting {
    /// 表もキーも無い（既定）。
    Unset,
    /// 真偽値。
    Bool(bool),
    /// 真偽値でない値（無効として扱う）。
    NotBool,
}

impl Setting {
    pub fn enabled(&self) -> bool {
        matches!(self, Setting::Bool(true))
    }
}

/// `.daihon.toml` の中身から `[commit] spikes` を読む。読めない中身は既定として扱う。
pub fn parse_setting(text: &str) -> Setting {
    let Ok(value) = toml::from_str::<toml::Value>(text) else { return Setting::Unset };
    match value.get(SETTING_TABLE) {
        None => Setting::Unset,
        Some(toml::Value::Table(t)) => match t.get(SETTING_KEY) {
            None => Setting::Unset,
            Some(toml::Value::Boolean(b)) => Setting::Bool(*b),
            Some(_) => Setting::NotBool,
        },
        Some(_) => Setting::NotBool,
    }
}

/// `root` の `.daihon.toml` から `[commit] spikes` を読む。
pub fn load_setting(root: &Path) -> Setting {
    match std::fs::read_to_string(root.join(daihon_core::config::CONFIG_FILE)) {
        Ok(text) => parse_setting(&text),
        Err(_) => Setting::Unset,
    }
}

/// commit の結果（`--json` の `commit`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpikeCommit {
    pub made: bool,
    /// 作った commit の id（40 桁）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// 作った commit の短い id（先頭 7 文字）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub short: Option<String>,
    /// commit したブランチ。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// commit に入れたファイル（リポジトリのルートからの相対パス）。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// commit しなかった理由。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// 自分で commit するときのコマンド。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// コマンドの前にすること（名義の設定、ブランチへの切り替え、設定の書き方など）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

impl SpikeCommit {
    fn skipped(reason: impl Into<String>, command: String, hint: Option<String>) -> SpikeCommit {
        SpikeCommit {
            made: false,
            id: None,
            short: None,
            branch: None,
            files: Vec::new(),
            reason: Some(reason.into()),
            command: Some(command),
            hint,
        }
    }

    /// 締めに出す行（先頭の字下げつき、改行で終わる）。結果を記録したとき。
    pub fn render_text(&self) -> String {
        self.render("Kantoku が書いた結果・発見・試作の箱だけ", "結果は記録済みです。")
    }

    /// 締めに出す行。決められなかった（結果を記録していない）ときに、試作の箱だけを commit したとき。
    pub fn render_text_box_only(&self) -> String {
        self.render("試作の箱だけ。結果は記録していません", "試作の箱は作業中のフォルダに残っています。")
    }

    fn render(&self, made_what: &str, skipped_tail: &str) -> String {
        if self.made {
            format!(
                "  commit: {}（ブランチ {}。{made_what}。push はしていません）\n",
                self.short.as_deref().or(self.id.as_deref()).unwrap_or(""),
                self.branch.as_deref().unwrap_or("?"),
            )
        } else {
            let mut o = format!(
                "  commit していません: {}。{skipped_tail}\n",
                self.reason.as_deref().unwrap_or("理由不明")
            );
            if let Some(h) = &self.hint {
                o.push_str(&format!("    {h}\n"));
            }
            if let Some(c) = &self.command {
                o.push_str(&format!("    自分で commit するコマンド: {c}\n"));
            }
            o
        }
    }
}

/// commit に入れる候補（リポジトリ = Kantoku のルートからの相対パス）。
#[derive(Debug, Clone)]
pub struct SpikeWrites {
    pub spike: String,
    /// `go`・`conditional`・`no_go`・`undecided`。
    pub result: String,
    /// `<台本>/state/spikes/<id>.json`。決められなかった回（[`SpikeWrites::undecided_box`]）は
    /// 結果を記録しないので空の文字列（commit にもコマンドにも並べない）。
    pub state_file: String,
    /// `<台本>/state/findings/<発見の id>.json`（不可・条件つき可のとき）。
    pub finding_file: Option<String>,
    /// `prototypes/<id>/`（末尾の `/` つき）。
    pub box_dir: String,
}

impl SpikeWrites {
    /// 決められなかった回に残した試作の箱だけを commit するときの候補（結果・発見は無い）。
    pub fn undecided_box(spike: &str, box_dir: &str) -> Self {
        SpikeWrites {
            spike: spike.to_string(),
            result: "undecided".into(),
            state_file: String::new(),
            finding_file: None,
            box_dir: box_dir.to_string(),
        }
    }

    /// 結果を記録した回か（決められなかった回は `false`）。
    fn records_result(&self) -> bool {
        !self.state_file.is_empty()
    }

    /// Kantoku が台本に書いたファイル（結果と発見。決められなかった回は無い）。
    fn recorded_files(&self) -> Vec<&str> {
        let mut v: Vec<&str> = Vec::new();
        if self.records_result() {
            v.push(self.state_file.as_str());
        }
        v.extend(self.finding_file.as_deref());
        v
    }

    fn subject(&self) -> String {
        format!("kantoku spike run {}: {}", self.spike, self.result)
    }

    /// コマンドに並べるパス（試作の箱は、作業中のフォルダにあるときだけ）。
    fn paths(&self, root: &Path) -> Vec<String> {
        let mut v: Vec<String> = self.recorded_files().into_iter().map(String::from).collect();
        if root.join(&self.box_dir).is_dir() {
            v.push(self.box_dir.clone());
        }
        v
    }

    /// 自分で commit するときのコマンド（Kantoku が書いたものだけを commit する）。
    pub fn manual_command(&self, root: &Path) -> String {
        let paths = self.paths(root).iter().map(|p| shell_quote(p)).collect::<Vec<_>>().join(" ");
        format!("git add -- {paths} && git commit -m \"{}\" -- {paths}", self.subject())
    }
}

fn shell_quote(s: &str) -> String {
    if s.chars().all(|c| c.is_ascii_alphanumeric() || "-_./@:+=".contains(c)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// 先行調査の結果を記録したあとに呼ぶ。`root` は Kantoku のルート（台本の `.daihon.toml` がある所）。
pub fn commit_spike(root: &Path, w: &SpikeWrites) -> SpikeCommit {
    let command = w.manual_command(root);
    let setting = load_setting(root);
    if !setting.enabled() {
        let reason = match setting {
            Setting::NotBool => "`.daihon.toml` の `[commit] spikes` が真偽値でないので、無効として扱いました",
            Setting::Bool(false) => "`.daihon.toml` の `[commit] spikes` が false です",
            _ => "`.daihon.toml` に `[commit]` の表の `spikes = true` がありません",
        };
        return SpikeCommit::skipped(reason, command, Some(ENABLE_HINT.to_string()));
    }
    if let Some(what) = fix_loop_running(root) {
        return SpikeCommit::skipped(
            format!("{what}が回っているあいだは commit しません"),
            command,
            Some("修正ループが回し終わってから、下のコマンドを打ってください".into()),
        );
    }
    let git = Git { dir: root.to_path_buf() };
    match git.run(&["rev-parse", "--is-inside-work-tree"]) {
        Some(o) if o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "true" => {}
        _ => return SpikeCommit::skipped("git のリポジトリの中ではありません", command, None),
    }
    let ignored: Vec<&str> = w.recorded_files().into_iter().filter(|p| git.ignored(p)).collect();
    if !ignored.is_empty() {
        return SpikeCommit::skipped(
            format!("{} が .gitignore に当たっています", ignored.join("・")),
            command,
            Some("git に載せるなら .gitignore から外してから（.gitignore のまま入れるなら git add -f）".into()),
        );
    }
    let branch = match git.run(&["symbolic-ref", "-q", "--short", "HEAD"]) {
        Some(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
        _ => {
            return SpikeCommit::skipped(
                "HEAD がブランチを指していません",
                command,
                Some("ブランチに切り替えてから（git switch <ブランチ>）".into()),
            );
        }
    };
    match git.commit_only(w) {
        Ok(Some((id, short, files))) => SpikeCommit {
            made: true,
            id: Some(id),
            short: Some(short),
            branch: Some(branch),
            files,
            reason: None,
            command: None,
            hint: None,
        },
        Ok(None) => SpikeCommit::skipped("commit に入れる変更がありません（HEAD と同じ中身です）", command, None),
        Err(Failure::Identity(detail)) => SpikeCommit::skipped(
            format!("git の名義が無くて commit できませんでした: {detail}"),
            command,
            Some("git config user.name \"<名前>\" と git config user.email \"<メールアドレス>\" で名義を設定してから".into()),
        ),
        Err(Failure::Other(detail)) => SpikeCommit::skipped(format!("commit に失敗しました: {detail}"), command, None),
    }
}

/// 修正ループが回っているなら、その名前。
fn fix_loop_running(root: &Path) -> Option<&'static str> {
    if let Ok(text) = std::fs::read_to_string(root.join(crate::auto_fix::RUNNING_FILE)) {
        let pid = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|v| v.get("pid").and_then(|p| p.as_u64()));
        if pid.is_some_and(pid_alive) {
            return Some("デーモンの修正ループ");
        }
    }
    if crate::watch::lock::holder(&root.join(super::fix::FIX_RUNNING_MARK)).is_some() {
        return Some("修正ループ");
    }
    None
}

/// `pid` のプロセスが動いているか（権限が無くて送れないのも、プロセスがある印）。
pub(crate) fn pid_alive(pid: u64) -> bool {
    if pid == 0 || pid > i32::MAX as u64 {
        return false;
    }
    match Command::new("kill").arg("-0").arg(pid.to_string()).stdout(Stdio::null()).output() {
        Ok(o) if o.status.success() => true,
        Ok(o) => {
            let e = String::from_utf8_lossy(&o.stderr).to_ascii_lowercase();
            e.contains("not permitted") || e.contains("eperm")
        }
        // 確かめられないときは、回っているとみなして commit しない（元に戻しやすいほう）。
        Err(_) => true,
    }
}

enum Failure {
    Identity(String),
    Other(String),
}

struct Git {
    dir: PathBuf,
}

impl Git {
    fn cmd(&self) -> Command {
        let mut c = Command::new("git");
        c.current_dir(&self.dir).stdin(Stdio::null());
        c
    }

    fn run(&self, args: &[&str]) -> Option<Output> {
        self.cmd().args(args).output().ok()
    }

    fn ignored(&self, rel: &str) -> bool {
        self.run(&["check-ignore", "-q", "--", rel]).is_some_and(|o| o.status.success())
    }

    fn with_index(&self, index: &Path, args: &[&str]) -> Result<Output, Failure> {
        self.cmd()
            .env("GIT_INDEX_FILE", index)
            .args(args)
            .output()
            .map_err(|e| Failure::Other(format!("git を実行できません: {e}")))
    }

    fn temp_index(&self) -> Result<PathBuf, Failure> {
        let name = format!("kantoku-spike-index-{}", std::process::id());
        let o = self.run(&["rev-parse", "--git-path", &name]).ok_or_else(|| Failure::Other("git を実行できません".into()))?;
        if !o.status.success() {
            return Err(Failure::Other(stderr_line(&o)));
        }
        let p = PathBuf::from(String::from_utf8_lossy(&o.stdout).trim());
        let abs = if p.is_absolute() { p } else { self.dir.join(p) };
        let _ = std::fs::remove_file(&abs);
        Ok(abs)
    }

    /// 一時的な index で Kantoku が書いたものだけの commit を作り、ブランチを進める。
    /// 戻り値は（commit の id、短い id、入れたファイル）。入れる変更が無ければ `None`。
    fn commit_only(&self, w: &SpikeWrites) -> Result<Option<(String, String, Vec<String>)>, Failure> {
        let index = self.temp_index()?;
        let result = self.commit_with_index(&index, w);
        let _ = std::fs::remove_file(&index);
        let Some((commit, parent, files)) = result? else { return Ok(None) };
        // 使う人の index の、commit に入れたパスの行だけを作った commit と同じ中身にする（ほかの行には触らない）。
        if let Some(top) = self.toplevel() {
            let git_top = Git { dir: top };
            let changed = git_top.changed_paths(parent.as_deref(), &commit);
            if !changed.is_empty() {
                let mut args = vec!["update-index", "--add", "--remove", "--"];
                args.extend(changed.iter().map(String::as_str));
                let _ = git_top.run(&args);
            }
        }
        let short = self
            .run(&["rev-parse", "--short=7", &commit])
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_else(|| commit.chars().take(7).collect());
        Ok(Some((commit, short, files)))
    }

    fn toplevel(&self) -> Option<PathBuf> {
        self.run(&["rev-parse", "--show-toplevel"])
            .filter(|o| o.status.success())
            .map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()))
    }

    /// `parent` と `commit` のあいだで変わったパス（リポジトリのトップからの相対パス）。
    fn changed_paths(&self, parent: Option<&str>, commit: &str) -> Vec<String> {
        let o = match parent {
            Some(p) => self.run(&["diff-tree", "-r", "--no-commit-id", "--name-only", "-z", p, commit]),
            None => self.run(&["ls-tree", "-r", "--name-only", "-z", commit]),
        };
        o.filter(|o| o.status.success())
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .split('\0')
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    }

    #[allow(clippy::type_complexity)]
    fn commit_with_index(&self, index: &Path, w: &SpikeWrites) -> Result<Option<(String, Option<String>, Vec<String>)>, Failure> {
        let parent = self
            .run(&["rev-parse", "-q", "--verify", "HEAD^{commit}"])
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
        if let Some(parent) = &parent {
            ok(self.with_index(index, &["read-tree", parent])?)?;
        }
        let files: Vec<&str> = w.recorded_files();
        let mut add = vec!["add", "-A", "--"];
        add.extend(files.iter().copied());
        // 試作の箱: 作業中のフォルダにあるか、HEAD に載っているときだけ。箱そのものが無視に当たるなら入れない。
        let box_dir = w.box_dir.as_str();
        let box_tracked = parent.is_some()
            && self
                .with_index(index, &["ls-files", "--", box_dir])
                .ok()
                .is_some_and(|o| o.status.success() && !o.stdout.is_empty());
        if (self.dir.join(box_dir).is_dir() || box_tracked) && !self.ignored(box_dir.trim_end_matches('/')) {
            add.push(box_dir);
        }
        if add.len() > 3 {
            ok(self.with_index(index, &add)?)?;
        }
        // 入れたファイル（HEAD との違い）。
        let mut diff = vec!["diff", "--cached", "--name-only", "-z"];
        let empty_tree;
        match &parent {
            Some(p) => diff.push(p.as_str()),
            None => {
                empty_tree = ok(self.with_index(index, &["hash-object", "-t", "tree", "--stdin"])?)?;
                diff.push(empty_tree.as_str());
            }
        }
        diff.push("--");
        let o = ok_raw(self.with_index(index, &diff)?)?;
        let changed: Vec<String> =
            String::from_utf8_lossy(&o.stdout).split('\0').filter(|s| !s.is_empty()).map(str::to_string).collect();
        if changed.is_empty() {
            return Ok(None);
        }
        let tree = ok(self.with_index(index, &["write-tree"])?)?;
        let subject = w.subject();
        let body = if w.records_result() {
            format!(
                "{subject}\n\nkantoku spike run が先行調査 `{}` の結果（{}）を記録したときに書いたもの\n（結果・発見・試作の箱。箱の中の無視に当たるファイルは入れていない）。\n",
                w.spike, w.result
            )
        } else {
            format!(
                "{subject}\n\nkantoku spike run の強いモデルが先行調査 `{}` を決められなかった（{}）ときに残した試作の箱。\n結果は記録していない（箱を見た人が daihon check spike で記録する）。箱の中の無視に当たるファイルは入れていない。\n",
                w.spike, w.result
            )
        };
        let mut args = vec!["commit-tree", tree.as_str()];
        if let Some(parent) = &parent {
            args.extend(["-p", parent.as_str()]);
        }
        let mut c = self.cmd();
        c.args(&args).env("GIT_INDEX_FILE", index).arg("-m").arg(&body);
        let o = c.output().map_err(|e| Failure::Other(format!("git を実行できません: {e}")))?;
        if !o.status.success() {
            let msg = stderr_line(&o);
            let all = String::from_utf8_lossy(&o.stderr).to_string();
            let identity = ["user.email", "user.name", "identity", "who you are", "auto-detection", "empty ident", "useConfigOnly"];
            if identity.iter().any(|k| all.contains(k)) {
                return Err(Failure::Identity(msg));
            }
            return Err(Failure::Other(msg));
        }
        let commit = String::from_utf8_lossy(&o.stdout).trim().to_string();
        // ブランチを進める（その間にほかが進めていたら、進めずに失敗にする）。
        let old = parent.clone().unwrap_or_else(|| "0".repeat(40));
        ok(self.with_index(index, &["update-ref", "-m", &subject, "HEAD", &commit, &old])?)?;
        Ok(Some((commit, parent, changed)))
    }
}

fn ok_raw(o: Output) -> Result<Output, Failure> {
    if o.status.success() { Ok(o) } else { Err(Failure::Other(stderr_line(&o))) }
}

fn ok(o: Output) -> Result<String, Failure> {
    ok_raw(o).map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
}

fn stderr_line(o: &Output) -> String {
    let s = String::from_utf8_lossy(&o.stderr);
    let lines: Vec<&str> = s.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    if lines.is_empty() { format!("終了コード {:?}", o.status.code()) } else { lines.join(" / ") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_setting() {
        assert_eq!(parse_setting("script_dir = \"daihon\"\n"), Setting::Unset);
        assert_eq!(parse_setting("[commit]\nspikes = true\n"), Setting::Bool(true));
        assert_eq!(parse_setting("[commit]\nspikes = false\n"), Setting::Bool(false));
        assert_eq!(parse_setting("[commit]\nspikes = \"yes\"\n"), Setting::NotBool);
        assert_eq!(parse_setting("[commit]\napprovals = true\n"), Setting::Unset);
        assert_eq!(parse_setting("commit = 1\n"), Setting::NotBool);
        assert!(parse_setting("[commit]\napprovals = true\nspikes = true\n").enabled());
    }

    #[test]
    fn manual_command_names_the_paths_and_git_commit() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("prototypes/x")).unwrap();
        let w = SpikeWrites {
            spike: "x".into(),
            result: "no_go".into(),
            state_file: "daihon/state/spikes/x.json".into(),
            finding_file: Some("daihon/state/findings/f-1.json".into()),
            box_dir: "prototypes/x/".into(),
        };
        let c = w.manual_command(dir.path());
        assert!(c.contains("git commit"), "{c}");
        assert!(c.contains("daihon/state/spikes/x.json"), "{c}");
        assert!(c.contains("daihon/state/findings/f-1.json"), "{c}");
        assert!(c.contains("prototypes/x/"), "{c}");
        assert!(c.contains("kantoku spike run x: no_go"), "{c}");
    }

    #[test]
    fn undecided_box_command_names_only_the_box() {
        // 決められなかった回: 結果ファイルは無く、試作の箱だけ。
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("prototypes/x")).unwrap();
        let u = SpikeWrites::undecided_box("x", "prototypes/x/");
        let c = u.manual_command(dir.path());
        assert!(c.contains("git commit") && c.contains("prototypes/x/") && c.contains("undecided"), "{c}");
        assert!(!c.contains("daihon/"), "{c}");
    }
}

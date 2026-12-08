//! `kantoku build-info` and the tool check the fix loop runs before its
//! verdict.
//!
//! The binary carries the commit, the source folder and the source hash it
//! was built from (`build.rs`). `build-info` hashes the source now with the
//! same rule (`source_hash.rs`) and says whether they are the same — by
//! contents, never by file times. `KANTOKU_BUILD_SOURCE` points the check at
//! another folder.
//!
//! Before the whole-script recheck of `kantoku fix`, [`tool_checks`] looks at
//! this kantoku and at the `daihon` / `sakka` / `gekidan` on `PATH` (asked
//! with `build-info --json`). Only tools whose source lies inside the fix
//! loop's repository root are compared; the rest say nothing. `gekidan`
//! (Gekidan's front door) is reported as cannot-compare (not on `PATH`, not
//! answering, or built from a source outside the root) only when the root
//! holds its source (`gekidan/Cargo.toml`), so projects without it see the
//! same closing lines as before.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use clap::Args;
use kantoku_core::agent_runs::recheck::ToolCheck;
use serde_json::{json, Value};

use crate::source_hash;
use crate::EXIT_OK;

/// Environment variable naming the folder to compare as the source now.
pub const BUILD_SOURCE_ENV: &str = "KANTOKU_BUILD_SOURCE";

/// How long a tool may take to answer `build-info --json`.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(60);

/// Tools asked on `PATH` besides this kantoku.
const PATH_TOOLS: [&str; 3] = ["daihon", "sakka", "gekidan"];

/// The front door: its source sits in `gekidan/` of the Gekidan repository.
const GEKIDAN: &str = "gekidan";

#[derive(Debug, Args)]
pub(crate) struct BuildInfoArgs {
    /// Print one JSON object (name, version, commit, source, source_hash,
    /// source_hash_now, source_check).
    #[arg(long)]
    json: bool,
}

/// Whether the binary matches the source now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceCheck {
    Same,
    Different,
    Unknown,
}

impl SourceCheck {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Same => "same",
            Self::Different => "different",
            Self::Unknown => "unknown",
        }
    }
}

/// The build information of this kantoku.
#[derive(Debug, Clone)]
pub struct BuildInfo {
    pub version: String,
    pub commit: Option<String>,
    /// The source folder built from.
    pub built_source: String,
    /// The folder compared as the source now (`KANTOKU_BUILD_SOURCE`, else `built_source`).
    pub source: String,
    pub source_hash: String,
    pub source_hash_now: Option<String>,
    pub source_check: SourceCheck,
}

impl BuildInfo {
    /// This binary, compared with the source now.
    pub fn current() -> Self {
        let built_source = env!("KANTOKU_BUILT_SOURCE").to_string();
        let source_hash = env!("KANTOKU_BUILT_SOURCE_HASH").to_string();
        let commit = Some(env!("KANTOKU_BUILT_COMMIT").to_string()).filter(|c| !c.is_empty());
        let source = match std::env::var_os(BUILD_SOURCE_ENV).filter(|v| !v.is_empty()) {
            Some(v) => absolute(Path::new(&v)).display().to_string(),
            None => built_source.clone(),
        };
        let source_hash_now = source_hash::source_hash(Path::new(&source));
        let source_check = match &source_hash_now {
            None => SourceCheck::Unknown,
            Some(_) if source_hash.is_empty() => SourceCheck::Unknown,
            Some(now) if *now == source_hash => SourceCheck::Same,
            Some(_) => SourceCheck::Different,
        };
        Self {
            version: env!("CARGO_PKG_VERSION").to_string(),
            commit,
            built_source,
            source,
            source_hash,
            source_hash_now,
            source_check,
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "name": "kantoku",
            "version": self.version,
            "commit": self.commit,
            "source": self.source,
            "source_hash": self.source_hash,
            "source_hash_now": self.source_hash_now,
            "source_check": self.source_check.as_str(),
        })
    }

    pub fn render_text(&self) -> String {
        let mut o = String::new();
        o.push_str(&format!("kantoku {}\n", self.version));
        o.push_str(&format!(
            "作ったときの commit: {}\n",
            self.commit.as_deref().unwrap_or("分からない（git が無かった）")
        ));
        o.push_str(&format!("作ったときのソースの場所: {}\n", self.built_source));
        o.push_str(&format!("作ったときのソースのハッシュ: {}\n", self.source_hash));
        if self.source != self.built_source {
            o.push_str(&format!("いまのソースの場所（{BUILD_SOURCE_ENV}）: {}\n", self.source));
        }
        o.push_str(&format!(
            "いまのソースのハッシュ: {}\n",
            self.source_hash_now.as_deref().unwrap_or("分からない（ソースの場所が無い・読めない）")
        ));
        let verdict = match self.source_check {
            SourceCheck::Same => "同じ".to_string(),
            SourceCheck::Different => "違う（作り直すと、いまのソースの中身になる）".to_string(),
            SourceCheck::Unknown => format!("比べられない（{} を読めない）", self.source),
        };
        o.push_str(&format!("いまのソースと: {verdict}\n"));
        o
    }
}

pub(crate) fn run(a: &BuildInfoArgs, out: &mut dyn Write, _err: &mut dyn Write) -> i32 {
    let info = BuildInfo::current();
    if a.json {
        let _ = writeln!(out, "{}", serde_json::to_string_pretty(&info.to_json()).unwrap_or_default());
    } else {
        let _ = write!(out, "{}", info.render_text());
    }
    EXIT_OK
}

/// The tool check before the fix loop's verdict (see the module docs).
/// Order: kantoku, daihon, sakka, gekidan.
pub fn tool_checks(root: &Path) -> Vec<ToolCheck> {
    let root = real(root);
    let mut v = Vec::new();
    let me = BuildInfo::current();
    if real(Path::new(&me.source)).starts_with(&root) {
        v.push(ToolCheck {
            name: "kantoku".into(),
            commit: me.commit.clone(),
            source: Some(me.source.clone()),
            source_check: me.source_check.as_str().into(),
        });
    }
    for name in PATH_TOOLS {
        let Some(exe) = find_on_path(name) else {
            // daihon and sakka off PATH say nothing; gekidan does when the root holds its source.
            if name == GEKIDAN && holds_gekidan_source(&root) {
                v.push(no_answer(name));
            }
            continue;
        };
        match ask_build_info(&exe) {
            Some(answer) => {
                let Some(source) = answer.get("source").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
                    if reports_silence(name, &root) {
                        v.push(no_answer(name));
                    }
                    continue;
                };
                if !real(Path::new(source)).starts_with(&root) {
                    // Outside the root: daihon and sakka say nothing; gekidan, when
                    // the root holds its source, cannot be compared (whatever it says).
                    if name == GEKIDAN && holds_gekidan_source(&root) {
                        v.push(ToolCheck {
                            name: name.into(),
                            commit: answer.get("commit").and_then(Value::as_str).map(str::to_string),
                            source: Some(source.to_string()),
                            source_check: "unknown".into(),
                        });
                    }
                    continue;
                }
                let check = match answer.get("source_check").and_then(Value::as_str) {
                    Some(c @ ("same" | "different")) => c.to_string(),
                    _ => "unknown".to_string(),
                };
                v.push(ToolCheck {
                    name: name.into(),
                    commit: answer.get("commit").and_then(Value::as_str).map(str::to_string),
                    source: Some(source.to_string()),
                    source_check: check,
                });
            }
            None => {
                if reports_silence(name, &root) {
                    v.push(no_answer(name));
                }
            }
        }
    }
    v
}

/// Whether a tool on `PATH` that does not answer `build-info --json` gets a
/// "cannot compare" line: always for daihon and sakka, and for gekidan only
/// when the fix loop's root holds its source.
fn reports_silence(name: &str, root: &Path) -> bool {
    name != GEKIDAN || holds_gekidan_source(root)
}

/// The fix loop's root holds gekidan's source (`gekidan/Cargo.toml`).
fn holds_gekidan_source(root: &Path) -> bool {
    root.join(GEKIDAN).join("Cargo.toml").is_file()
}

fn no_answer(name: &str) -> ToolCheck {
    ToolCheck {
        name: name.into(),
        commit: None,
        source: None,
        source_check: "unknown".into(),
    }
}

/// `<exe> build-info --json` → its JSON object, or `None` when it does not
/// answer (fails, times out, prints no JSON object).
fn ask_build_info(exe: &Path) -> Option<Value> {
    let mut child = Command::new(exe)
        .args(["build-info", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        buf
    });
    let deadline = Instant::now() + ANSWER_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let buf = reader.join().ok()?;
    if !status?.success() {
        return None;
    }
    let v: Value = serde_json::from_slice(&buf).ok()?;
    v.is_object().then_some(v)
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(name)).find(|p| is_executable(p))
}

#[cfg(unix)]
fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(p: &Path) -> bool {
    p.is_file()
}

fn absolute(p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().map(|d| d.join(p)).unwrap_or_else(|_| p.to_path_buf())
    }
}

/// The real location of `p`: the deepest existing ancestor resolved, the rest
/// appended (so a folder that does not exist yet still compares right).
fn real(p: &Path) -> PathBuf {
    let p = absolute(p);
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = p.as_path();
    loop {
        if let Ok(c) = cur.canonicalize() {
            let mut out = c;
            for r in rest.iter().rev() {
                out.push(r);
            }
            return out;
        }
        match (cur.parent(), cur.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_os_string());
                cur = parent;
            }
            _ => return p.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_build_matches_its_own_source_shape() {
        let i = BuildInfo::current();
        let j = i.to_json();
        let mut keys: Vec<&String> = j.as_object().unwrap().keys().collect();
        keys.sort();
        assert_eq!(keys, ["commit", "name", "source", "source_check", "source_hash", "source_hash_now", "version"]);
        assert!(i.source_hash.starts_with("sha256:") && i.source_hash.len() == 71, "{}", i.source_hash);
        assert!(Path::new(&i.built_source).join("Cargo.toml").is_file());
    }

    #[test]
    fn gekidan_silence_counts_only_with_its_source_in_the_root() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        assert!(reports_silence("daihon", root));
        assert!(reports_silence("sakka", root));
        assert!(!reports_silence("gekidan", root));
        std::fs::create_dir_all(root.join("gekidan")).unwrap();
        std::fs::write(root.join("gekidan/lib.rs"), "\n").unwrap();
        assert!(!reports_silence("gekidan", root));
        std::fs::write(root.join("gekidan/Cargo.toml"), "[package]\nname = \"gekidan\"\n").unwrap();
        assert!(reports_silence("gekidan", root));
        assert_eq!(PATH_TOOLS, ["daihon", "sakka", "gekidan"]);
    }

    #[test]
    fn real_resolves_missing_tails() {
        let d = tempfile::tempdir().unwrap();
        let base = d.path().canonicalize().unwrap();
        assert_eq!(real(&d.path().join("a/b")), base.join("a/b"));
        assert!(real(&d.path().join("a")).starts_with(&base));
    }
}

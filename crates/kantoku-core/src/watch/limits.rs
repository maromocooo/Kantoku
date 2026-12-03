//! Time limits for re-run scripts, and the mark of a script that calls a real
//! model.
//!
//! - **Before placing** ([`ScriptLimits::pre_place`], default 60 seconds): a
//!   script the strong model wrote is run twice in a row before it is placed;
//!   when either run takes longer than this, it is not placed and the model is
//!   asked to rewrite it.
//! - **Per script** ([`ScriptLimits::per_script`], default 300 seconds): every
//!   run of a re-run script (before placing, the re-run of a watch,
//!   `--no-record`) is stopped when it takes longer than this, and fails with
//!   the reason "時間切れ（上限 N 秒）".
//!
//! Both come from the environment (`KANTOKU_PRE_PLACE_TIMEOUT_SECS`,
//! `KANTOKU_SCRIPT_TIMEOUT_SECS`), else `<repo>/.kantoku/scripts.json`
//! (`{"pre_place_timeout_secs": 60, "script_timeout_secs": 300}`), else the
//! defaults. 【仮決め】 the defaults; they can be changed in either place.
//!
//! A script that calls a real model carries [`REAL_MODEL_MARK`] on a line of
//! its own: it is run only once (not twice in a row) before it is placed, so
//! the model is not called twice.

use std::path::Path;
use std::time::Duration;

use serde::Deserialize;

/// The settings file, relative to the repository root.
pub const CONFIG_FILE: &str = ".kantoku/scripts.json";
/// Environment variable: the time limit of each run before placing (seconds).
pub const PRE_PLACE_TIMEOUT_ENV: &str = "KANTOKU_PRE_PLACE_TIMEOUT_SECS";
/// Environment variable: the time limit of one re-run script (seconds).
pub const SCRIPT_TIMEOUT_ENV: &str = "KANTOKU_SCRIPT_TIMEOUT_SECS";
pub const DEFAULT_PRE_PLACE_TIMEOUT_SECS: u64 = 60;
pub const DEFAULT_SCRIPT_TIMEOUT_SECS: u64 = 300;
/// The line that marks a re-run script calling a real model.
pub const REAL_MODEL_MARK: &str = "# kantoku: real-model";

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct LimitsFile {
    pre_place_timeout_secs: Option<u64>,
    script_timeout_secs: Option<u64>,
}

/// The time limits in effect for one repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScriptLimits {
    pub pre_place: Duration,
    pub per_script: Duration,
}

impl Default for ScriptLimits {
    fn default() -> Self {
        Self {
            pre_place: Duration::from_secs(DEFAULT_PRE_PLACE_TIMEOUT_SECS),
            per_script: Duration::from_secs(DEFAULT_SCRIPT_TIMEOUT_SECS),
        }
    }
}

impl ScriptLimits {
    /// Environment, else `<root>/.kantoku/scripts.json`, else the defaults.
    /// Zero, negative or unreadable values are ignored.
    pub fn load_for_root(root: &Path) -> Self {
        let file: LimitsFile = std::fs::read_to_string(root.join(CONFIG_FILE))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        Self::resolve(
            std::env::var(PRE_PLACE_TIMEOUT_ENV).ok().as_deref(),
            std::env::var(SCRIPT_TIMEOUT_ENV).ok().as_deref(),
            &file,
        )
    }

    fn resolve(pre_env: Option<&str>, per_env: Option<&str>, file: &LimitsFile) -> Self {
        let pick = |env: Option<&str>, file: Option<u64>, default: u64| {
            let secs = env
                .and_then(|v| v.trim().parse::<u64>().ok())
                .filter(|n| *n > 0)
                .or(file.filter(|n| *n > 0))
                .unwrap_or(default);
            Duration::from_secs(secs)
        };
        Self {
            pre_place: pick(pre_env, file.pre_place_timeout_secs, DEFAULT_PRE_PLACE_TIMEOUT_SECS),
            per_script: pick(per_env, file.script_timeout_secs, DEFAULT_SCRIPT_TIMEOUT_SECS),
        }
    }
}

/// True when `text` carries [`REAL_MODEL_MARK`] on a line of its own.
pub fn calls_real_model(text: &str) -> bool {
    text.lines().any(|l| l.trim() == REAL_MODEL_MARK)
}

/// Seconds for people: `4.0 秒`.
pub fn secs_ja(d: Duration) -> String {
    format!("{:.1} 秒", d.as_secs_f64())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn environment_wins_over_the_file_and_defaults_fill_the_rest() {
        let file = LimitsFile { pre_place_timeout_secs: Some(5), script_timeout_secs: Some(9) };
        let l = ScriptLimits::resolve(Some("2"), None, &file);
        assert_eq!(l.pre_place, Duration::from_secs(2));
        assert_eq!(l.per_script, Duration::from_secs(9));
        let l = ScriptLimits::resolve(Some("0"), Some("x"), &LimitsFile::default());
        assert_eq!(l, ScriptLimits::default());
    }

    #[test]
    fn the_file_is_read_from_the_repository() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".kantoku")).unwrap();
        std::fs::write(dir.path().join(CONFIG_FILE), r#"{"pre_place_timeout_secs": 2, "script_timeout_secs": 3}"#).unwrap();
        let file: LimitsFile =
            serde_json::from_str(&std::fs::read_to_string(dir.path().join(CONFIG_FILE)).unwrap()).unwrap();
        let l = ScriptLimits::resolve(None, None, &file);
        assert_eq!(l.pre_place, Duration::from_secs(2));
        assert_eq!(l.per_script, Duration::from_secs(3));
    }

    #[test]
    fn the_mark_is_a_line_of_its_own() {
        assert!(calls_real_model("#!/usr/bin/env bash\n# kantoku: real-model\necho hi\n"));
        assert!(!calls_real_model("echo '# kantoku: real-model'\n"));
        assert_eq!(secs_ja(Duration::from_millis(4049)), "4.0 秒");
    }
}

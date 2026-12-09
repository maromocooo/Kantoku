//! Sakka が台本を書いているあいだの印（`.kantoku/sakka-writing.json`）を読む。
//!
//! 印は Sakka が置いて消す（形は Sakka が決める: `pid`・`command`・`started_at`）。Kantoku は読むだけで、
//! 消したり書き換えたりしない。印の `pid` のプロセスが動いているあいだだけ「書いている」とみなす
//! （無い・読めない・プロセスが動いていない古い印は、書いていないのと同じ）。

use std::path::Path;

use serde::Deserialize;

/// 印のファイル（リポジトリのルートからの相対パス）。
pub const WRITING_FILE: &str = ".kantoku/sakka-writing.json";

/// 印の中身。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SakkaWriting {
    pub pid: u64,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub started_at: String,
}

/// `root` の印を読む（無い・読めないときは `None`。プロセスが動いているかは見ない）。
pub fn read(root: &Path) -> Option<SakkaWriting> {
    let text = std::fs::read_to_string(root.join(WRITING_FILE)).ok()?;
    serde_json::from_str(&text).ok()
}

/// `root` に生きている印があれば返す（`pid` のプロセスが動いているときだけ）。
pub fn live(root: &Path) -> Option<SakkaWriting> {
    read(root).filter(|w| crate::agent_runs::spike_commit::pid_alive(w.pid))
}

impl SakkaWriting {
    /// 手で打つ修正ループの、始める前の注意（1 行）。
    pub fn warning_line(&self) -> String {
        format!(
            "注意: Sakka がこのリポジトリで台本を書いている最中です（{WRITING_FILE}: command {}、started_at {}、pid {}）。修正ループは断らずに回しますが、開発役が読むチェックと締めに見張り直すチェックが食い違うことがあります。",
            if self.command.is_empty() { "不明" } else { &self.command },
            if self.started_at.is_empty() { "不明" } else { &self.started_at },
            self.pid
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(dir: &Path, body: &str) {
        std::fs::create_dir_all(dir.join(".kantoku")).unwrap();
        std::fs::write(dir.join(WRITING_FILE), body).unwrap();
    }

    #[test]
    fn live_mark_is_seen_and_left_untouched() {
        let d = tempfile::tempdir().unwrap();
        let body = format!("{{\"pid\":{},\"command\":\"brief\",\"started_at\":\"2026-12-09T10:00:00+09:00\"}}\n", std::process::id());
        put(d.path(), &body);
        let w = live(d.path()).expect("自分のプロセスは動いている");
        assert_eq!(w.command, "brief");
        let line = w.warning_line();
        assert!(line.contains("Sakka") && line.contains("書いている") && line.contains("brief") && line.contains("10:00"));
        assert!(!line.contains('\n'));
        assert_eq!(std::fs::read_to_string(d.path().join(WRITING_FILE)).unwrap(), body);
    }

    #[test]
    fn missing_broken_or_stale_mark_is_not_live() {
        let d = tempfile::tempdir().unwrap();
        assert!(live(d.path()).is_none());
        put(d.path(), "{not json");
        assert!(live(d.path()).is_none());
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        put(d.path(), &format!("{{\"pid\":{pid},\"command\":\"brief\",\"started_at\":\"x\"}}"));
        assert!(read(d.path()).is_some());
        assert!(live(d.path()).is_none());
    }
}

//! 見本の写しの先行調査の期限が、近い日付になっていないことを確かめる。
//!
//! 見本（Daihon の `examples/`）とその写しの先行調査の期限が近いと、日付が進んだだけで「期限切れ」になり、
//! 見本の期限内を前提にしたテストや台本のチェックが落ちる。壊れたのか時間が過ぎただけなのかを見分けられなく
//! なるので、期限は遠い日付（`2099-12-31`）にしておき、境目より前の期限が書かれたら、ここで落とす。
//! 期限切れの動きは、テストの中で写しの期限を過ぎた日付に書き換えて確かめる。

use std::path::{Path, PathBuf};

/// これより前の期限は「近い」とみなす（境目は仮決め。`YYYY-MM-DD` の文字列で比べる）。
const EARLIEST_ALLOWED: &str = "2090-01-01";

/// リポジトリのルートからの相対パスで、見本か見本の写しを置いているフォルダ。
const EXAMPLE_DIRS: &[&str] = &["crates/kantoku-cli/tests/fixtures", "crates/kantoku-core/tests/fixtures"];

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

fn spike_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<PathBuf> = entries.map(|e| e.unwrap().path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            spike_files(&p, out);
        } else if p.extension().is_some_and(|e| e == "md")
            && p.parent().and_then(|d| d.file_name()).is_some_and(|n| n == "spikes")
        {
            out.push(p);
        }
    }
}

fn is_date(v: &str) -> bool {
    let b = v.as_bytes();
    b.len() == 10
        && b.iter().enumerate().all(|(i, c)| if i == 4 || i == 7 { *c == b'-' } else { c.is_ascii_digit() })
}

#[test]
fn example_spike_deadlines_are_far_in_the_future() {
    let root = repo_root();
    let mut files = Vec::new();
    for d in EXAMPLE_DIRS {
        spike_files(&root.join(d), &mut files);
    }
    let mut checked = 0;
    let mut bad = Vec::new();
    for f in &files {
        let rel = f.strip_prefix(&root).unwrap_or(f).to_string_lossy().replace('\\', "/");
        let text = std::fs::read_to_string(f).unwrap();
        for line in text.lines() {
            let Some(v) = line.strip_prefix("deadline:") else { continue };
            checked += 1;
            let v = v.trim().trim_matches(|c| c == '"' || c == '\'');
            if !is_date(v) {
                bad.push(format!("{rel}: 期限 {v} を日付（YYYY-MM-DD）として読めない"));
            } else if v < EARLIEST_ALLOWED {
                bad.push(format!("{rel}: 期限 {v} が {EARLIEST_ALLOWED} より前（見本の先行調査の期限は遠い日付にする）"));
            }
        }
    }
    assert!(checked > 0, "見本に先行調査の期限が 1 つも見つからない（探す場所: {EXAMPLE_DIRS:?}）");
    assert!(bad.is_empty(), "見本の先行調査の期限が近い（{} 件）:\n{}", bad.len(), bad.join("\n"));
}

//! 原本の場所（試験台・見本の原本を置く場所）の指紋。
//!
//! 見張りがチェックを「通った」と記録するとき、そのときの原本の場所のファイルの指紋を、
//! 記録の根拠の `evidence.originals` に残す。指紋は Daihon の共通クレートの
//! `daihon_core::originals`（`OriginalsStamp::capture`）で作る。比べる側（`daihon status` と
//! ページ）と同じ部品で作るので、読み方が食い違って、変わっていないのに検証待ちと出ることがない。
//!
//! ```json
//! "originals": { "dirs": ["testbed"], "files": { "testbed/sample-cli": "sha256:…" } }
//! ```
//!
//! `daihon status` とページ（`daihon view`）は、記録のときから原本の場所のファイルが変わった
//! 「通った」を、見張りを待たずに検証待ちとして見せる（理由として変わったファイルも出す）。
//! 原本の場所は、修正ループと同じ決め方（`.kantoku-guard.json` の `original_dirs`。
//! [`crate::agent_runs::original_dirs`]）を使う。原本の場所がないときは何も残さない。

use std::path::Path;

use daihon_core::originals::OriginalsStamp;
use serde_json::Value;

/// 記録の根拠の中で、原本の場所の指紋を置くキー。
pub const EVIDENCE_KEY: &str = daihon_core::originals::EVIDENCE_KEY;

/// `root` の原本の場所の今の指紋。原本の場所がない・設定が読めないときは `None`。
pub fn stamp(root: &Path) -> Option<Value> {
    let dirs = crate::agent_runs::original_dirs(root).ok()?;
    if dirs.is_empty() {
        return None;
    }
    Some(OriginalsStamp::capture(root, &dirs).to_value())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn no_original_place_leaves_no_stamp() {
        let dir = tempfile::tempdir().unwrap();
        assert!(stamp(dir.path()).is_none());
        std::fs::write(dir.path().join(".kantoku-guard.json"), r#"{"original_dirs": []}"#).unwrap();
        assert!(stamp(dir.path()).is_none());
    }

    #[test]
    fn the_stamp_lists_the_files_of_the_original_place_with_their_hashes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join(".kantoku-guard.json"), r#"{"original_dirs": ["testbed/"]}"#).unwrap();
        std::fs::create_dir_all(root.join("testbed/sub")).unwrap();
        std::fs::write(root.join("testbed/sample-cli"), "abc").unwrap();
        std::fs::write(root.join("testbed/sub/x"), [0xffu8, 0x00]).unwrap();
        std::fs::write(root.join("notes.txt"), "outside").unwrap();
        let v = stamp(root).unwrap();
        assert_eq!(v["dirs"], json!(["testbed"]));
        let files = v["files"].as_object().unwrap();
        assert_eq!(files.keys().cloned().collect::<Vec<_>>(), vec!["testbed/sample-cli", "testbed/sub/x"]);
        assert_eq!(
            files["testbed/sample-cli"],
            json!("sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"),
            "中身のバイト列の SHA-256"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_file_is_stamped_with_the_target_contents() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join(".kantoku-guard.json"), r#"{"original_dirs": ["testbed"]}"#).unwrap();
        std::fs::create_dir_all(root.join("testbed")).unwrap();
        std::fs::write(root.join("testbed/sample-cli"), "abc").unwrap();
        std::os::unix::fs::symlink("sample-cli", root.join("testbed/link")).unwrap();
        let v = stamp(root).unwrap();
        let files = v["files"].as_object().unwrap();
        assert_eq!(files.keys().cloned().collect::<Vec<_>>(), vec!["testbed/link", "testbed/sample-cli"]);
        assert_eq!(files["testbed/link"], files["testbed/sample-cli"]);
    }

    #[test]
    fn the_stamp_matches_what_daihon_compares_against() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join(".kantoku-guard.json"), r#"{"original_dirs": ["testbed"]}"#).unwrap();
        std::fs::create_dir_all(root.join("testbed/sub")).unwrap();
        std::fs::write(root.join("testbed/sub/notes.txt"), "メモ\n").unwrap();
        let v = stamp(root).unwrap();
        let back: OriginalsStamp = serde_json::from_value(v).unwrap();
        assert_eq!(back, OriginalsStamp::capture(root, &["testbed".to_string()]));
    }
}

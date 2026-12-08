//! 原本の場所（試験台・見本の原本を置く場所）の指紋。
//!
//! 見張りがチェックを「通った」と記録するとき、そのときの原本の場所のファイルの指紋を、
//! 記録の根拠の `evidence.originals` に残す。形は Daihon の共通クレートの
//! `daihon_core::originals`（`OriginalsStamp`）と同じ:
//!
//! ```json
//! "originals": { "dirs": ["testbed"], "files": { "testbed/sample-cli": "sha256:…" } }
//! ```
//!
//! `daihon status` とページ（`daihon view`）は、記録のときから原本の場所のファイルが変わった
//! 「通った」を、見張りを待たずに検証待ちとして見せる（理由として変わったファイルも出す）。
//! 原本の場所は、修正ループと同じ決め方（`.kantoku-guard.json` の `original_dirs`。
//! [`crate::agent_runs::original_dirs`]）を使う。原本の場所がないときは何も残さない。

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// 記録の根拠の中で、原本の場所の指紋を置くキー（`daihon_core::originals::EVIDENCE_KEY` と同じ）。
pub const EVIDENCE_KEY: &str = "originals";

/// `root` の原本の場所の今の指紋。原本の場所がない・設定が読めないときは `None`。
pub fn stamp(root: &Path) -> Option<Value> {
    let dirs = crate::agent_runs::original_dirs(root).ok()?;
    if dirs.is_empty() {
        return None;
    }
    let mut files = BTreeMap::new();
    for d in &dirs {
        scan(root, d, &mut files);
    }
    Some(json!({ "dirs": dirs, "files": files }))
}

fn hash_file(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let digest = Sha256::digest(&bytes);
    let mut out = String::with_capacity(7 + 64);
    out.push_str("sha256:");
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    Some(out)
}

/// `rel`（ファイルかフォルダ）の下のファイルを読んで `out` に足す。`.git` は読まない。
/// フォルダへのシンボリックリンクはたどらない（ファイルへのリンクは、指す先の中身を読む）。
/// 読み方は `daihon_core::originals` と同じにする（違うと、変わっていないのに検証待ちと出る）。
fn scan(root: &Path, rel: &str, out: &mut BTreeMap<String, String>) {
    let path = root.join(rel);
    let Ok(meta) = std::fs::symlink_metadata(&path) else { return };
    if meta.is_dir() {
        let Ok(entries) = std::fs::read_dir(&path) else { return };
        let mut names: Vec<String> =
            entries.filter_map(Result::ok).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        for name in names {
            if name == ".git" {
                continue;
            }
            scan(root, &format!("{rel}/{name}"), out);
        }
    } else if (meta.file_type().is_symlink() && path.is_file()) || meta.is_file() {
        if let Some(h) = hash_file(&path) {
            out.insert(rel.to_string(), h);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}

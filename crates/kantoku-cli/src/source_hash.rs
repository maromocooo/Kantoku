//! The source hash of `kantoku build-info`: one rule, shared by the build
//! script (`build.rs` includes this file) and the binary, so the hash put
//! into the binary and the hash of the source now are made the same way.
//!
//! Files: everything under the source folder except `.git`, `target/` and
//! what git ignores (`git ls-files -co --exclude-standard`). Outside a git
//! work tree: everything except `.git` and `target/`. The hash covers each
//! file's path (relative to the source folder, `/`-separated) and contents —
//! never its time or permissions.
//!
//! Std only (the build script has no dependencies).

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;

/// The files of the source folder as (relative path with `/`, absolute path),
/// sorted by the relative path. `None` when the folder is not a directory.
pub fn source_files(dir: &Path) -> Option<Vec<(String, PathBuf)>> {
    if !dir.is_dir() {
        return None;
    }
    let mut rels: Vec<String> = match git_files(dir) {
        Some(list) => list,
        None => {
            let mut v = Vec::new();
            walk(dir, "", &mut v);
            v
        }
    };
    rels.retain(|r| !excluded(r));
    rels.sort();
    rels.dedup();
    Some(
        rels.into_iter()
            .map(|r| {
                let abs = dir.join(&r);
                (r, abs)
            })
            .filter(|(_, abs)| abs.is_file())
            .collect(),
    )
}

/// `sha256:<64 hex>` of the source folder, or `None` when it is not a
/// directory or a file could not be read.
pub fn source_hash(dir: &Path) -> Option<String> {
    let files = source_files(dir)?;
    let mut h = Sha256::new();
    for (rel, abs) in &files {
        let data = std::fs::read(abs).ok()?;
        h.update(rel.as_bytes());
        h.update(&[0]);
        h.update(&(data.len() as u64).to_be_bytes());
        h.update(&data);
    }
    Some(format!("sha256:{}", hex(&h.finish())))
}

/// The commit checked out in `dir` (40 hex digits), or `None` without git.
pub fn git_commit(dir: &Path) -> Option<String> {
    let out = Command::new("git").arg("-C").arg(dir).args(["rev-parse", "HEAD"]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())).then_some(s)
}

/// The git directory of the work tree holding `dir` (absolute), if any.
pub fn git_dir(dir: &Path) -> Option<PathBuf> {
    let out = Command::new("git").arg("-C").arg(dir).args(["rev-parse", "--absolute-git-dir"]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!s.is_empty()).then(|| PathBuf::from(s))
}

/// Paths (relative, `/`-separated) under `dir` left out of the hash because
/// git ignores them or they are `.git` / `target` (for the build script: the
/// folders holding them are not watched as a whole).
pub fn left_out(dir: &Path) -> Vec<String> {
    let mut v = Vec::new();
    if inside_work_tree(dir) {
        if let Ok(out) = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["ls-files", "-o", "-i", "--exclude-standard", "--directory", "-z"])
            .output()
        {
            if out.status.success() {
                v.extend(split_z(&out.stdout));
            }
        }
    }
    walk_left_out(dir, "", &mut v);
    v
}

fn inside_work_tree(dir: &Path) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--is-inside-work-tree"])
        .output()
        .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "true")
        .unwrap_or(false)
}

/// `git ls-files -co --exclude-standard` in `dir` (paths relative to `dir`),
/// or `None` when `dir` is not in a git work tree (or git is missing).
fn git_files(dir: &Path) -> Option<Vec<String>> {
    if !inside_work_tree(dir) {
        return None;
    }
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["ls-files", "-co", "--exclude-standard", "-z"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(split_z(&out.stdout))
}

fn split_z(bytes: &[u8]) -> Vec<String> {
    bytes
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).trim_end_matches('/').to_string())
        .collect()
}

/// `.git` anywhere, or a `target` folder anywhere on the path.
fn excluded(rel: &str) -> bool {
    let parts: Vec<&str> = rel.split('/').collect();
    let last = parts.len().saturating_sub(1);
    parts.iter().enumerate().any(|(i, p)| *p == ".git" || (i < last && *p == "target"))
}

fn walk(dir: &Path, prefix: &str, out: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let rel = if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            if name == ".git" || name == "target" {
                continue;
            }
            walk(&e.path(), &rel, out);
        } else if name != ".git" {
            // Files and symlinks to files (symlinks to folders are skipped by
            // `is_file` in `source_files`).
            out.push(rel);
        }
    }
}

fn walk_left_out(dir: &Path, prefix: &str, out: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let rel = if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
        let Ok(ft) = e.file_type() else { continue };
        if name == ".git" || (ft.is_dir() && name == "target") {
            out.push(rel);
        } else if ft.is_dir() && !matches!(name.as_str(), "node_modules") {
            walk_left_out(&e.path(), &rel, out);
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A small SHA-256 (FIPS 180-4), std only.
pub struct Sha256 {
    state: [u32; 8],
    buf: Vec<u8>,
    len: u64,
}

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01,
    0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc,
    0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147,
    0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08,
    0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208,
    0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

impl Sha256 {
    pub fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
            ],
            buf: Vec::with_capacity(64),
            len: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.len = self.len.wrapping_add(data.len() as u64);
        if !self.buf.is_empty() {
            let take = (64 - self.buf.len()).min(data.len());
            self.buf.extend_from_slice(&data[..take]);
            data = &data[take..];
            if self.buf.len() == 64 {
                let block: [u8; 64] = self.buf[..].try_into().unwrap();
                self.compress(&block);
                self.buf.clear();
            }
        }
        while data.len() >= 64 {
            let block: [u8; 64] = data[..64].try_into().unwrap();
            self.compress(&block);
            data = &data[64..];
        }
        self.buf.extend_from_slice(data);
    }

    pub fn finish(mut self) -> [u8; 32] {
        let bits = self.len.wrapping_mul(8);
        let mut pad = vec![0x80u8];
        let rem = (self.buf.len() + 1) % 64;
        let zeros = if rem <= 56 { 56 - rem } else { 120 - rem };
        pad.extend(std::iter::repeat(0u8).take(zeros));
        pad.extend_from_slice(&bits.to_be_bytes());
        let len = self.len;
        self.update(&pad);
        self.len = len;
        debug_assert!(self.buf.is_empty());
        let mut out = [0u8; 32];
        for (i, w) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&w.to_be_bytes());
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([block[i * 4], block[i * 4 + 1], block[i * 4 + 2], block[i * 4 + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (s, v) in self.state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *s = s.wrapping_add(v);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha(data: &[u8]) -> String {
        let mut h = Sha256::new();
        h.update(data);
        hex(&h.finish())
    }

    #[test]
    fn sha256_known_vectors() {
        assert_eq!(sha(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(sha(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(
            sha(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        let million = vec![b'a'; 1_000_000];
        assert_eq!(sha(&million), "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0");
        // Fed in uneven pieces.
        let mut h = Sha256::new();
        for chunk in million.chunks(37) {
            h.update(chunk);
        }
        assert_eq!(hex(&h.finish()), "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0");
    }

    #[test]
    fn hash_ignores_time_and_sees_contents_and_paths() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("target/release")).unwrap();
        std::fs::write(root.join("src/lib.rs"), "fn a() {}\n").unwrap();
        std::fs::write(root.join("Cargo.toml"), "[package]\n").unwrap();
        std::fs::write(root.join("target/release/x"), "built").unwrap();
        let h1 = source_hash(root).unwrap();
        assert!(h1.starts_with("sha256:") && h1.len() == 7 + 64, "{h1}");
        // target/ is left out.
        std::fs::write(root.join("target/release/x"), "built again").unwrap();
        assert_eq!(source_hash(root).unwrap(), h1);
        // Rewriting the same contents (new time) keeps the hash.
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(root.join("src/lib.rs"), "fn a() {}\n").unwrap();
        assert_eq!(source_hash(root).unwrap(), h1);
        // A non-.rs file counts.
        std::fs::write(root.join("Cargo.toml"), "[package]\n# x\n").unwrap();
        let h2 = source_hash(root).unwrap();
        assert_ne!(h2, h1);
        std::fs::write(root.join("Cargo.toml"), "[package]\n").unwrap();
        assert_eq!(source_hash(root).unwrap(), h1);
        // A renamed file counts.
        std::fs::rename(root.join("src/lib.rs"), root.join("src/main.rs")).unwrap();
        assert_ne!(source_hash(root).unwrap(), h1);
        assert!(source_hash(&root.join("none")).is_none());
    }

    #[test]
    fn excluded_paths() {
        assert!(excluded(".git"));
        assert!(excluded("a/.git"));
        assert!(excluded("target/x"));
        assert!(excluded("a/target/x"));
        assert!(!excluded("target"));
        assert!(!excluded("src/targets/x.rs"));
    }
}

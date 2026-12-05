//! Puts the build information of `kantoku build-info` into the binary: the
//! commit, the source folder (the Kantoku workspace) and the source hash made
//! with the same rule as the check at run time (`src/source_hash.rs`).
//!
//! Cargo reruns this script when a hashed file changes (any file, not only
//! `.rs`), when a file is added to a folder that holds only hashed files, and
//! when git's HEAD or index moves — so every rebuild carries the hash of the
//! source it was built from.

#[path = "src/source_hash.rs"]
mod source_hash;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    // crates/kantoku-cli → the workspace root (the folder with the workspace Cargo.toml).
    let root = manifest.join("../..");
    let root = root.canonicalize().unwrap_or(root);

    let hash = source_hash::source_hash(&root).unwrap_or_default();
    let commit = source_hash::git_commit(&root).unwrap_or_default();
    println!("cargo:rustc-env=KANTOKU_BUILT_SOURCE={}", root.display());
    println!("cargo:rustc-env=KANTOKU_BUILT_SOURCE_HASH={hash}");
    println!("cargo:rustc-env=KANTOKU_BUILT_COMMIT={commit}");

    rerun_triggers(&root);
}

fn rerun_triggers(root: &Path) {
    println!("cargo:rerun-if-changed=build.rs");
    let files = source_hash::source_files(root).unwrap_or_default();
    for (_, abs) in &files {
        println!("cargo:rerun-if-changed={}", abs.display());
    }
    // Folders that hold nothing left out of the hash are watched as a whole
    // (cargo scans them recursively), so a new file there reruns the script.
    let left_out = source_hash::left_out(root);
    let dirty = |dir: &str| left_out.iter().any(|l| l == dir || l.starts_with(&format!("{dir}/")));
    let mut dirs: BTreeSet<String> = BTreeSet::new();
    for (rel, _) in &files {
        let mut acc = String::new();
        for part in rel.split('/').collect::<Vec<_>>().split_last().map(|(_, d)| d.to_vec()).unwrap_or_default() {
            acc = if acc.is_empty() { part.to_string() } else { format!("{acc}/{part}") };
            if !dirty(&acc) {
                dirs.insert(acc.clone());
                break;
            }
        }
    }
    for d in dirs {
        println!("cargo:rerun-if-changed={}", root.join(d).display());
    }
    // Commits, checkouts and `git add` (a new file in a folder not watched as a whole).
    if let Some(git_dir) = source_hash::git_dir(root) {
        for f in ["HEAD", "logs/HEAD", "index"] {
            let p = git_dir.join(f);
            if p.exists() {
                println!("cargo:rerun-if-changed={}", p.display());
            }
        }
    }
}

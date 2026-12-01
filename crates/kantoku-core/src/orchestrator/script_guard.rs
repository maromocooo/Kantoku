//! Work agents cannot check (Gekidan scenario `agent-cannot-check`).
//!
//! The Daihon script is written only by Sakka (content) and by Kantoku's
//! watcher (state); a check is marked passed only when the watcher actually
//! followed its steps (design memo 5.1). A work agent that edits the script —
//! its content (steps, expectations) or its `state/` (marking a check passed,
//! leaving a re-run script) — would grade its own work, so such a branch is
//! not integrated: [`check_agent_change`] is called on every part merge
//! (`workers::worktree::merge_part_worktree`).
//!
//! This sits next to the existing invariants of [`super::capabilities`]
//! (Daihon is the source of truth; merging only reaches "verify pending";
//! a merge after a pass reverts to "verify pending"), which stay as they are.

use std::path::{Component, Path, PathBuf};

/// The script directories of `root` that work agents must not change:
/// the v2 script directory (`daihon/` by default, content and `state/`), or
/// for a v1 script its scenario directory and its state directory
/// (`scenarios/`, `.daihon/`). Without a script: the v1 defaults.
pub fn protected_script_dirs(root: &Path) -> Vec<PathBuf> {
    let src = daihon_core::FsSource::new(root);
    let cfg = daihon_core::CoreConfig::load(&src);
    let dirs: Vec<String> = match daihon_core::detect(&src, &cfg) {
        daihon_core::Detected::V2 { dir } => vec![dir],
        daihon_core::Detected::V1 { dir } => vec![dir, cfg.state_dir.clone()],
        daihon_core::Detected::None => vec![cfg.script_dir.clone(), cfg.scenarios_dir.clone(), cfg.state_dir.clone()],
    };
    let mut out: Vec<PathBuf> = Vec::new();
    for d in dirs {
        let p: PathBuf = Path::new(&d).components().filter(|c| !matches!(c, Component::CurDir)).collect();
        // A script at the repository root itself cannot be told apart from the
        // code by directory; nothing is protected by path then.
        if !p.as_os_str().is_empty() && !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

/// The paths (relative to `root`) among `changed` that are inside a
/// protected script directory.
pub fn script_paths_in(root: &Path, changed: &[String]) -> Vec<String> {
    let dirs = protected_script_dirs(root);
    changed
        .iter()
        .filter(|f| {
            let p = Path::new(f.trim());
            dirs.iter().any(|d| p.starts_with(d))
        })
        .cloned()
        .collect()
}

/// `Err(reason)` when a work agent's change touches the script, so the part
/// must not be integrated.
pub fn check_agent_change(root: &Path, changed: &[String]) -> Result<(), String> {
    let touched = script_paths_in(root, changed);
    if touched.is_empty() {
        return Ok(());
    }
    Err(format!(
        "作業エージェントの変更に台本（{}）が含まれているため取り込みません。台本の中身は Sakka が、状態（チェックの結果）は Kantoku の見張りだけが書きます（agent-cannot-check）: {}",
        protected_script_dirs(root)
            .iter()
            .map(|d| format!("{}/", d.display()))
            .collect::<Vec<_>>()
            .join("・"),
        touched.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v2_root() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().join("daihon");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("spec.md"), "---\ndaihon: 2\nproject: x\n---\n\n# x\n\n## 目的\nx\n").unwrap();
        dir
    }

    #[test]
    fn v2_script_content_and_state_are_both_protected() {
        let dir = v2_root();
        let changed = vec![
            "src/main.rs".to_string(),
            "daihon/state/scenarios/hello.json".to_string(),
            "daihon/scenarios/hello.md".to_string(),
            "daihonx/other.md".to_string(),
        ];
        assert_eq!(
            script_paths_in(dir.path(), &changed),
            vec!["daihon/state/scenarios/hello.json", "daihon/scenarios/hello.md"]
        );
        let err = check_agent_change(dir.path(), &changed).unwrap_err();
        assert!(err.contains("agent-cannot-check"), "{err}");
        assert!(check_agent_change(dir.path(), &["src/lib.rs".to_string(), "README.md".to_string()]).is_ok());
    }

    #[test]
    fn v2_custom_script_dir_from_config() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".daihon.toml"), "script_dir = \"docs/daihon\"\n").unwrap();
        let d = dir.path().join("docs/daihon");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("spec.md"), "---\ndaihon: 2\nproject: x\n---\n\n# x\n\n## 目的\nx\n").unwrap();
        assert_eq!(protected_script_dirs(dir.path()), vec![PathBuf::from("docs/daihon")]);
        assert!(check_agent_change(dir.path(), &["docs/daihon/state/scripts/a/s1-c1.sh".into()]).is_err());
        assert!(check_agent_change(dir.path(), &["docs/guide.md".into()]).is_ok());
    }

    #[test]
    fn v1_scenarios_and_state_dir_are_protected() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("scenarios")).unwrap();
        std::fs::write(dir.path().join("scenarios/01-a.md"), "---\nid: a\n---\n").unwrap();
        let dirs = protected_script_dirs(dir.path());
        assert!(dirs.contains(&PathBuf::from("scenarios")) && dirs.contains(&PathBuf::from(".daihon")), "{dirs:?}");
        assert!(check_agent_change(dir.path(), &["scenarios/01-a.md".into()]).is_err());
        assert!(check_agent_change(dir.path(), &[".daihon/runs/x.json".into()]).is_err());
        assert!(check_agent_change(dir.path(), &["src/a.rs".into()]).is_ok());
    }
}

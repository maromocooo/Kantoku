//! The copy ("写し") of the working folder that the watch, spikes and
//! rehearsals check.
//!
//! A watch (and a spike run or a rehearsal) copies the working folder as it is
//! when it starts — including uncommitted changes — to a folder of its own and
//! runs the re-run scripts and the strong model / Yakusha there. People (and
//! Sakka, the coordinator…) may change the working folder meanwhile: the
//! result is about the contents at the start, and it is written back to the
//! working folder (check records, re-run scripts, spike results and boxes,
//! rehearsal records). What the strong model or Yakusha changes in the copy
//! never reaches the working folder.
//!
//! Where: `$TMPDIR/kantoku-snapshots/<id>/` (or `$KANTOKU_SNAPSHOT_DIR/<id>/`),
//! next to `<id>.json` (whose copy it is) and `<id>.lock` (held while the copy
//! is in use). The copy is removed when its run ends; a copy whose lock is no
//! longer held (the run was killed) is removed by the next run that makes a
//! copy (any watch, spike run or rehearsal). `KANTOKU_SNAPSHOT=off` turns the
//! copy off (the run works in the working folder, as before).
//!
//! How (git): the copy is `git clone --shared --no-checkout` of the working
//! folder's repository, reset to its `HEAD`, with every tracked and untracked
//! (not ignored) file copied over from the working folder; nested repositories
//! (submodules) are copied the same way. Of the ignored entries, only the
//! build folders ([`BUILD_DIRS`]: `target/`, `node_modules/`, `.tools/`, at
//! any depth) are brought into the copy, as a symbolic link to the working
//! folder's entry (they are never read while copying). Every other ignored
//! entry (`.tmp/`, `out/`, logs…) is not in the copy at all: what the run
//! writes there in the copy stays in the copy and never appears in the
//! working folder. A Cargo build
//! folder (an ignored folder with cargo's `CACHEDIR.TAG`, such as `target/`) is
//! cloned copy-on-write instead (`cp -c` on APFS, `cp --reflink=always` on
//! btrfs / XFS…): what the working folder already built is used in the copy
//! as is (same files, same times, so cargo does not rebuild it), and what a
//! build or a test in the copy makes stays in the copy's own folder and goes
//! away with the copy — it never lands in the working folder's `target/`, where
//! a test built in the copy would keep the copy's (gone) paths (Issue #37).
//! Where cloning is not possible, or with `KANTOKU_SNAPSHOT_BUILD=link`, the
//! build folder is linked like the others (as before).
//! Nothing is added to the working folder's repository (no worktree, no
//! branch). Without git, the folder is walked and copied (build folders are
//! linked, Cargo build folders cloned as above; `.tmp/`, `.worktrees/`,
//! `.git/` and `.daihon/` are left out).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

use daihon_core::state::ScenarioState;
use daihon_core::Project;
use serde::{Deserialize, Serialize};

use super::lock::{self, FileLock};

/// Where the copies go instead of `$TMPDIR/kantoku-snapshots`.
pub const SNAPSHOT_DIR_ENV: &str = "KANTOKU_SNAPSHOT_DIR";
/// `off` (or `0` / `no` / `false`): no copy, work in the working folder.
pub const SNAPSHOT_MODE_ENV: &str = "KANTOKU_SNAPSHOT";
/// Folder name of the copies under the temporary folder.
pub const BASE_NAME: &str = "kantoku-snapshots";
/// `link`: link Cargo build folders into the copy instead of cloning them.
pub const SNAPSHOT_BUILD_ENV: &str = "KANTOKU_SNAPSHOT_BUILD";

/// Nesting limit for nested repositories (submodules).
const MAX_DEPTH: usize = 8;
/// Files copied at most from a folder that is not a git repository.
const MAX_WALK_FILES: usize = 50_000;
/// The ignored folders brought into the copy (linked, or cloned when a Cargo
/// build folder): what is slow to rebuild and heavy to copy. Matched by name
/// at any depth (`web/node_modules/` too). Other ignored entries are not in
/// the copy.
pub const BUILD_DIRS: &[&str] = &["target", "node_modules", ".tools"];
/// Top-level names left out when walking a folder without git.
const SKIPPED_WITHOUT_GIT: &[&str] = &[".git", ".daihon", ".tmp", ".worktrees"];

static COUNTER: AtomicU32 = AtomicU32::new(0);
/// The copies this process is using (the redactor turns them into `.` too).
static ACTIVE: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// The copies this process is using now.
pub fn active() -> Vec<PathBuf> {
    ACTIVE.lock().map(|v| v.clone()).unwrap_or_default()
}

/// The folder the copies go to.
pub fn base_dir() -> PathBuf {
    match std::env::var_os(SNAPSHOT_DIR_ENV).filter(|v| !v.is_empty()) {
        Some(d) => PathBuf::from(d),
        None => std::env::temp_dir().join(BASE_NAME),
    }
}

/// Whether runs use a copy (`KANTOKU_SNAPSHOT` is not `off`).
pub fn enabled() -> bool {
    !matches!(
        std::env::var(SNAPSHOT_MODE_ENV).unwrap_or_default().trim().to_ascii_lowercase().as_str(),
        "off" | "0" | "no" | "false"
    )
}

/// `<id>.json` next to a copy.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Meta {
    /// Always `1`: only folders with this file are ever removed by a sweep.
    kantoku_snapshot: u32,
    root: String,
    kind: String,
    pid: u32,
    started_at: String,
}

/// A copy of a working folder. Removed when dropped.
pub struct Snapshot {
    dir: PathBuf,
    meta: PathBuf,
    lock_path: PathBuf,
    lock: Option<FileLock>,
}

impl Snapshot {
    /// Copy `root` (the working folder) for a run of `kind` (`watch`,
    /// `spike`, `rehearse`). Removes the copies of runs that are gone first.
    pub fn create(root: &Path, kind: &str) -> Result<Self, String> {
        Self::create_in(&base_dir(), root, kind)
    }

    pub fn create_in(base: &Path, root: &Path, kind: &str) -> Result<Self, String> {
        std::fs::create_dir_all(base).map_err(|e| format!("写しの置き場所を作れません（{}）: {e}", base.display()))?;
        // The real path (`/private/var/…`, not `/var/…` on macOS): what `pwd` shows in the copy.
        let base = &std::fs::canonicalize(base).unwrap_or_else(|_| base.to_path_buf());
        sweep(base);
        let name: String = root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') { c } else { '_' })
            .take(40)
            .collect();
        let name = if name.trim_matches('_').is_empty() { "repo".to_string() } else { name };
        let id = format!(
            "{name}-{kind}-{}-{}-{}",
            std::process::id(),
            chrono::Utc::now().format("%Y%m%dT%H%M%S%3f"),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        );
        let lock_path = base.join(format!("{id}.lock"));
        let lock = FileLock::try_acquire(&lock_path)
            .map_err(|e| format!("写しの印を作れません（{}）: {e}", lock_path.display()))?
            .ok_or_else(|| format!("写しの印がすでに使われています（{}）", lock_path.display()))?;
        let meta = base.join(format!("{id}.json"));
        let snap = Snapshot { dir: base.join(&id), meta, lock_path, lock: Some(lock) };
        let info = Meta {
            kantoku_snapshot: 1,
            root: root.to_string_lossy().into_owned(),
            kind: kind.to_string(),
            pid: std::process::id(),
            started_at: chrono::Local::now().to_rfc3339(),
        };
        std::fs::write(&snap.meta, serde_json::to_string_pretty(&info).unwrap_or_default() + "\n")
            .map_err(|e| format!("写しの記録を書けません: {e}"))?;
        if let Ok(mut v) = ACTIVE.lock() {
            v.push(snap.dir.clone());
        }
        // On failure the half-made copy is removed when `snap` drops.
        copy_tree(root, &snap.dir, 0)?;
        let state = snap.dir.join(super::STATE_DIR_NAME);
        std::fs::create_dir_all(&state).map_err(|e| format!("写しに {} を作れません: {e}", super::STATE_DIR_NAME))?;
        let _ = std::fs::write(state.join(".gitignore"), "# Kantoku (copy of the working folder)\n*\n");
        Ok(snap)
    }

    /// The copy (use it as the repository root of the run).
    pub fn path(&self) -> &Path {
        &self.dir
    }
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        if let Ok(mut v) = ACTIVE.lock() {
            v.retain(|p| p != &self.dir);
        }
        // `remove_dir_all` removes symbolic links themselves, never what they point to.
        let _ = std::fs::remove_dir_all(&self.dir);
        let _ = std::fs::remove_file(&self.meta);
        drop(self.lock.take());
        let _ = std::fs::remove_file(&self.lock_path);
    }
}

/// A copy for a run of `kind`, or `None` when copies are turned off. When the
/// copy cannot be made, `note` gets one line and the run works in place.
pub fn for_run(root: &Path, kind: &str, note: &mut dyn FnMut(String)) -> Option<Snapshot> {
    if !enabled() {
        return None;
    }
    match Snapshot::create(root, kind) {
        Ok(s) => Some(s),
        Err(e) => {
            note(format!("作業中のフォルダの写しを作れなかったため、作業中のフォルダで確かめます: {e}"));
            None
        }
    }
}

/// Remove the copies (under `base`) whose run is gone: a folder with an
/// `<id>.json` of Kantoku whose `<id>.lock` nobody holds. Returns how many.
pub fn sweep(base: &Path) -> usize {
    let Ok(rd) = std::fs::read_dir(base) else { return 0 };
    let mut removed = 0;
    for entry in rd.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()).map(str::to_string) else { continue };
        let Some(id) = name.strip_suffix(".json") else { continue };
        let is_ours = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str::<Meta>(&t).ok())
            .is_some_and(|m| m.kantoku_snapshot == 1);
        if !is_ours {
            continue;
        }
        let lock_path = base.join(format!("{id}.lock"));
        if lock::holder(&lock_path).is_some() {
            continue;
        }
        let dir = base.join(id);
        if dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            let _ = std::fs::remove_dir_all(&dir);
            removed += 1;
        }
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&lock_path);
    }
    removed
}

/// The copies (under `base`) that are still there, with whose copy they are.
pub fn list(base: &Path) -> Vec<(PathBuf, String)> {
    let Ok(rd) = std::fs::read_dir(base) else { return Vec::new() };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        let Some(id) = path.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_suffix(".json")).map(str::to_string)
        else {
            continue;
        };
        if let Some(m) = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str::<Meta>(&t).ok()) {
            if m.kantoku_snapshot == 1 && base.join(&id).is_dir() {
                out.push((base.join(id), m.root));
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Copying
// ---------------------------------------------------------------------------

fn git_cmd(dir: &Path) -> Command {
    let path = crate::process::runtime_path();
    let git = crate::process::resolve_program("git", path);
    let mut c = Command::new(git);
    c.env("PATH", path)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_COMMON_DIR")
        .arg("-C")
        .arg(dir)
        .stdin(Stdio::null());
    c
}

fn git_text(dir: &Path, args: &[&str]) -> Option<String> {
    let out = git_cmd(dir).args(args).stderr(Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string()).filter(|s| !s.is_empty())
}

fn git_run(dir: &Path, args: &[&str]) -> Result<(), String> {
    let out = git_cmd(dir).args(args).output().map_err(|e| format!("git を起動できません: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    Err(format!("git {} が失敗しました: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()))
}

fn git_list(dir: &Path, args: &[&str]) -> Result<Vec<String>, String> {
    let out = git_cmd(dir).args(args).output().map_err(|e| format!("git を起動できません: {e}"))?;
    if !out.status.success() {
        return Err(format!("git {} が失敗しました: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).split('\0').filter(|s| !s.is_empty()).map(str::to_string).collect())
}

fn same_dir(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn copy_tree(src: &Path, dst: &Path, depth: usize) -> Result<(), String> {
    match git_text(src, &["rev-parse", "--show-toplevel"]) {
        Some(top) if same_dir(Path::new(&top), src) => copy_git(src, dst, depth),
        // Inside a repository but not at its top: copy what git lists, without a repository.
        Some(_) => {
            std::fs::create_dir_all(dst).map_err(|e| format!("{}: {e}", dst.display()))?;
            copy_listed(src, dst, depth).map(|_| ())
        }
        None => {
            let mut count = 0;
            copy_walk(src, dst, true, &mut count)
        }
    }
}

fn copy_git(src: &Path, dst: &Path, depth: usize) -> Result<(), String> {
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let dst_s = dst.to_string_lossy().into_owned();
    match git_text(src, &["rev-parse", "--verify", "-q", "HEAD"]) {
        Some(head) => {
            let src_s = src.to_string_lossy().into_owned();
            let parent = dst.parent().unwrap_or(dst);
            git_run(parent, &["clone", "-q", "--shared", "--no-checkout", &src_s, &dst_s])?;
            git_run(dst, &["reset", "-q", &head])?;
        }
        None => {
            let parent = dst.parent().unwrap_or(dst);
            git_run(parent, &["init", "-q", &dst_s])?;
        }
    }
    // The working folder's local ignore rules too, and the copy's own `.kantoku/`.
    let mut exclude = String::new();
    if let Some(p) = git_text(src, &["rev-parse", "--git-path", "info/exclude"]) {
        let p = Path::new(&p);
        let p = if p.is_absolute() { p.to_path_buf() } else { src.join(p) };
        exclude = std::fs::read_to_string(p).unwrap_or_default();
    }
    if !exclude.is_empty() && !exclude.ends_with('\n') {
        exclude.push('\n');
    }
    exclude.push_str(&format!("/{}/\n", super::STATE_DIR_NAME));
    let linked = copy_listed(src, dst, depth)?;
    // An ignored folder is a link in the copy, and `dir/` rules do not match
    // links: name every link exactly so the copy's `git status` stays as the
    // working folder's.
    for rel in linked {
        exclude.push('/');
        for c in rel.chars() {
            if matches!(c, '*' | '?' | '[' | '\\' | '!' | '#' | ' ') {
                exclude.push('\\');
            }
            exclude.push(c);
        }
        exclude.push('\n');
    }
    if let Some(p) = git_text(dst, &["rev-parse", "--git-path", "info/exclude"]) {
        let p = Path::new(&p);
        let p = if p.is_absolute() { p.to_path_buf() } else { dst.join(p) };
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(p, exclude);
    }
    Ok(())
}

/// Copy the tracked and untracked (not ignored) files git lists in `src`, and
/// bring in the ignored build folders ([`BUILD_DIRS`]); other ignored entries
/// are left out. Returns the brought-in entries (relative paths).
fn copy_listed(src: &Path, dst: &Path, depth: usize) -> Result<Vec<String>, String> {
    let listed: BTreeSet<String> =
        git_list(src, &["ls-files", "-z", "--cached", "--others", "--exclude-standard"])?.into_iter().collect();
    for rel in &listed {
        let rel = rel.trim_end_matches('/');
        if rel.is_empty() || skipped(rel) {
            continue;
        }
        copy_entry(&src.join(rel), &dst.join(rel), depth)?;
    }
    let ignored = git_list(src, &["ls-files", "-z", "--others", "--ignored", "--exclude-standard", "--directory"])?;
    let mut linked = Vec::new();
    for rel in ignored {
        let rel = rel.trim_end_matches('/');
        if rel.is_empty() || skipped(rel) || !in_build_dir(rel) {
            continue;
        }
        let target = dst.join(rel);
        if target.symlink_metadata().is_ok() {
            continue;
        }
        link_or_clone(&src.join(rel), &target)?;
        linked.push(rel.to_string());
    }
    Ok(linked)
}

/// Whether an ignored entry is (inside) a build folder brought into the copy.
fn in_build_dir(rel: &str) -> bool {
    Path::new(rel).components().any(|c| BUILD_DIRS.contains(&c.as_os_str().to_string_lossy().as_ref()))
}

/// Never copied nor linked: the working folder's own Kantoku state and git folder.
fn skipped(rel: &str) -> bool {
    let first = Path::new(rel).components().next().map(|c| c.as_os_str().to_string_lossy().into_owned());
    matches!(first.as_deref(), Some(super::STATE_DIR_NAME) | Some(".git"))
}

fn copy_entry(src: &Path, dst: &Path, depth: usize) -> Result<(), String> {
    let Ok(md) = src.symlink_metadata() else {
        // Deleted in the working folder (still in the index): not in the copy either.
        return Ok(());
    };
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    if md.file_type().is_symlink() {
        let to = std::fs::read_link(src).map_err(|e| format!("{}: {e}", src.display()))?;
        return link(&to, dst);
    }
    if md.is_dir() {
        // A submodule or a nested repository; a submodule that is not checked out is an empty folder.
        if src.join(".git").exists() && depth < MAX_DEPTH {
            return copy_git(src, dst, depth + 1);
        }
        return std::fs::create_dir_all(dst).map_err(|e| format!("{}: {e}", dst.display()));
    }
    std::fs::copy(src, dst).map(|_| ()).map_err(|e| format!("{}: {e}", src.display()))
}

fn copy_walk(src: &Path, dst: &Path, top: bool, count: &mut usize) -> Result<(), String> {
    std::fs::create_dir_all(dst).map_err(|e| format!("{}: {e}", dst.display()))?;
    let rd = std::fs::read_dir(src).map_err(|e| format!("{}: {e}", src.display()))?;
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if top && (name == super::STATE_DIR_NAME || SKIPPED_WITHOUT_GIT.contains(&name.as_str())) {
            continue;
        }
        let (s, d) = (entry.path(), dst.join(&name));
        let Ok(ft) = entry.file_type() else { continue };
        if top && BUILD_DIRS.contains(&name.as_str()) {
            link_or_clone(&s, &d)?;
        } else if ft.is_symlink() {
            let to = std::fs::read_link(&s).map_err(|e| format!("{}: {e}", s.display()))?;
            link(&to, &d)?;
        } else if ft.is_dir() {
            copy_walk(&s, &d, false, count)?;
        } else {
            *count += 1;
            if *count > MAX_WALK_FILES {
                return Err(format!("git のリポジトリではなく、ファイルが多すぎます（{MAX_WALK_FILES} 個より多い）"));
            }
            std::fs::copy(&s, &d).map_err(|e| format!("{}: {e}", s.display()))?;
        }
    }
    Ok(())
}

/// Put an ignored entry into the copy: a Cargo build folder is cloned
/// copy-on-write when possible, anything else (and a build folder that cannot
/// be cloned) is linked.
fn link_or_clone(src: &Path, at: &Path) -> Result<(), String> {
    if is_cargo_build_dir(src) && clone_builds() && clone_dir(src, at) {
        return Ok(());
    }
    link(src, at)
}

/// Whether Cargo build folders are cloned (`KANTOKU_SNAPSHOT_BUILD` is not `link`).
fn clone_builds() -> bool {
    !matches!(
        std::env::var(SNAPSHOT_BUILD_ENV).unwrap_or_default().trim().to_ascii_lowercase().as_str(),
        "link" | "off" | "0" | "no" | "false"
    )
}

/// A folder (not a link) with cargo's cache directory tag at its top.
fn is_cargo_build_dir(dir: &Path) -> bool {
    if !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return false;
    }
    std::fs::read_to_string(dir.join("CACHEDIR.TAG")).is_ok_and(|t| t.contains("cargo"))
}

/// Clone the folder `src` to `at` copy-on-write (times kept). `false` (and
/// nothing left at `at`) when the file system cannot clone.
fn clone_dir(src: &Path, at: &Path) -> bool {
    if let Some(parent) = at.parent() {
        if std::fs::create_dir_all(parent).is_err() {
            return false;
        }
    }
    let args: &[&str] = if cfg!(target_os = "macos") {
        &["-c", "-R", "-p"]
    } else if cfg!(target_os = "linux") {
        &["-a", "--reflink=always"]
    } else {
        return false;
    };
    let ok = Command::new("cp")
        .args(args)
        .arg(src)
        .arg(at)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        let _ = std::fs::remove_dir_all(at);
    }
    ok
}

#[cfg(unix)]
fn link(to: &Path, at: &Path) -> Result<(), String> {
    if let Some(parent) = at.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    std::os::unix::fs::symlink(to, at).map_err(|e| format!("{}: {e}", at.display()))
}

#[cfg(not(unix))]
fn link(_to: &Path, _at: &Path) -> Result<(), String> {
    // Without symbolic links the entry is left out of the copy.
    Ok(())
}

/// Put the record of `scenario/check` that the run has just written to the
/// working folder (`project`, whose state is the one just written) into the
/// copy's state too (Issue #48), so that the checks that run later in the copy
/// read what this run has recorded so far. Only that one check's entry is
/// replaced in the copy's `state/scenarios/<scenario>.json`; anything else
/// written to the working folder meanwhile (people, other records) stays out
/// of the copy. The state is read and written with daihon-core's types. Only
/// for v2 scripts (a v1 script keeps its records in the scenario files).
pub fn mirror_check_record(project: &Project, copy: &Path, scenario: &str, check: &str) -> Result<(), String> {
    if project.script.version != daihon_core::Version::V2 || same_dir(copy, &project.root) {
        return Ok(());
    }
    let Some(entry) = project.script.state.scenarios.get(scenario).and_then(|s| s.checks.get(check)) else {
        return Ok(());
    };
    let rel = format!("{}/scenarios/{scenario}.json", project.script.state_dir());
    let path = copy.join(&rel);
    let mut st = std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str::<ScenarioState>(&t).ok())
        .filter(|s| s.scenario == scenario)
        .unwrap_or_else(|| ScenarioState::new(scenario));
    st.checks.insert(check.to_string(), entry.clone());
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{rel}: {e}"))?;
    }
    daihon_core::common::atomic_write(&path, &daihon_core::state::to_json_string(&st)).map_err(|e| format!("{rel}: {e}"))
}

/// Copy the folder `src` into `dst` (files added or replaced; nothing removed).
/// Used to bring results (a spike's box) from a copy back to the working folder.
pub fn copy_back(src: &Path, dst: &Path) -> Result<(), String> {
    let md = src.symlink_metadata().map_err(|e| format!("{}: {e}", src.display()))?;
    if md.file_type().is_symlink() {
        return Ok(());
    }
    if md.is_dir() {
        std::fs::create_dir_all(dst).map_err(|e| format!("{}: {e}", dst.display()))?;
        let rd = std::fs::read_dir(src).map_err(|e| format!("{}: {e}", src.display()))?;
        for entry in rd.flatten() {
            copy_back(&entry.path(), &dst.join(entry.file_name()))?;
        }
        return Ok(());
    }
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    std::fs::copy(src, dst).map(|_| ()).map_err(|e| format!("{}: {e}", src.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).to_string()
    }

    #[test]
    fn copy_has_uncommitted_changes_and_leaves_the_repository_alone() {
        let base = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path();
        std::fs::write(root.join("a.txt"), "one\n").unwrap();
        std::fs::write(root.join("gone.txt"), "x\n").unwrap();
        std::fs::write(root.join(".gitignore"), "build/\nnode_modules/\n").unwrap();
        git(root, &["init", "-q"]);
        git(root, &["add", "-A"]);
        git(root, &["commit", "-qm", "base"]);
        std::fs::write(root.join("a.txt"), "two\n").unwrap();
        std::fs::write(root.join("new.txt"), "new\n").unwrap();
        std::fs::remove_file(root.join("gone.txt")).unwrap();
        std::fs::create_dir_all(root.join("build")).unwrap();
        std::fs::write(root.join("build/out"), "bin").unwrap();
        std::fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        std::fs::write(root.join("node_modules/pkg/index.js"), "1").unwrap();
        std::fs::create_dir_all(root.join(".kantoku")).unwrap();
        std::fs::write(root.join(".kantoku/secret"), "no").unwrap();

        let snap = Snapshot::create_in(base.path(), root, "watch").unwrap();
        let s = snap.path().to_path_buf();
        assert_eq!(std::fs::read_to_string(s.join("a.txt")).unwrap(), "two\n");
        assert_eq!(std::fs::read_to_string(s.join("new.txt")).unwrap(), "new\n");
        assert!(!s.join("gone.txt").exists());
        // A build folder is linked; another ignored folder is not in the copy.
        assert!(s.join("node_modules").symlink_metadata().unwrap().file_type().is_symlink());
        assert!(s.join("build").symlink_metadata().is_err(), "an ignored folder that is not a build folder is left out");
        assert!(!s.join(".kantoku/secret").exists());
        let status = git(&s, &["status", "--porcelain"]);
        assert!(status.contains(" M a.txt") && status.contains("?? new.txt") && status.contains(" D gone.txt"), "{status}");
        assert!(!status.contains(".kantoku") && !status.contains("build") && !status.contains("node_modules"), "{status}");
        // What the run writes to a left-out ignored folder stays in the copy.
        std::fs::create_dir_all(s.join("build")).unwrap();
        std::fs::write(s.join("build/from-copy"), "copy").unwrap();
        assert!(!root.join("build/from-copy").exists());
        // Changing the working folder does not change the copy.
        std::fs::write(root.join("a.txt"), "three\n").unwrap();
        assert_eq!(std::fs::read_to_string(s.join("a.txt")).unwrap(), "two\n");
        // Nothing added to the repository.
        assert_eq!(git(root, &["worktree", "list"]).lines().count(), 1);
        assert_eq!(git(root, &["branch"]).lines().count(), 1);
        assert_eq!(list(base.path()).len(), 1);
        drop(snap);
        assert!(!s.exists());
        assert!(list(base.path()).is_empty());
        assert!(root.join("node_modules/pkg/index.js").exists(), "the linked folder is not removed");
        assert!(root.join("build/out").exists());
        assert_eq!(std::fs::read_dir(base.path()).unwrap().count(), 0, "nothing left in the base");
    }

    #[test]
    fn a_cargo_build_folder_is_cloned_and_what_the_copy_builds_stays_in_the_copy() {
        let base = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path();
        std::fs::write(root.join(".gitignore"), "target/\nbuild/\nnode_modules/\n").unwrap();
        std::fs::create_dir_all(root.join("web/node_modules")).unwrap();
        std::fs::write(root.join("web/node_modules/m.js"), "1").unwrap();
        std::fs::write(root.join("a.txt"), "a\n").unwrap();
        git(root, &["init", "-q"]);
        git(root, &["add", "-A"]);
        git(root, &["commit", "-qm", "base"]);
        std::fs::create_dir_all(root.join("target/release")).unwrap();
        std::fs::write(root.join("target/CACHEDIR.TAG"), "Signature: 8a477f597d28d172789f06886806bc55\n# This file is a cache directory tag created by cargo.\n").unwrap();
        std::fs::write(root.join("target/release/app"), "built in the working folder").unwrap();
        std::fs::create_dir_all(root.join("build")).unwrap();
        std::fs::write(root.join("build/out"), "bin").unwrap();

        let snap = Snapshot::create_in(base.path(), root, "watch").unwrap();
        let s = snap.path().to_path_buf();
        // What the working folder built is there in the copy.
        assert_eq!(std::fs::read_to_string(s.join("target/release/app")).unwrap(), "built in the working folder");
        // A build folder that is not a Cargo build folder is still linked (at any depth),
        // and an ignored folder that is not a build folder is not in the copy.
        assert!(s.join("web/node_modules").symlink_metadata().unwrap().file_type().is_symlink());
        assert!(s.join("build").symlink_metadata().is_err());
        let status = git(&s, &["status", "--porcelain"]);
        assert!(!status.contains("target") && !status.contains("build"), "{status}");
        let cloned = !s.join("target").symlink_metadata().unwrap().file_type().is_symlink();
        if cfg!(target_os = "macos") {
            assert!(cloned, "APFS clones the build folder");
        }
        if cloned {
            // What a build in the copy makes or changes stays in the copy.
            std::fs::write(s.join("target/release/app"), "built in the copy").unwrap();
            std::fs::write(s.join("target/release/new"), "new").unwrap();
            assert_eq!(std::fs::read_to_string(root.join("target/release/app")).unwrap(), "built in the working folder");
            assert!(!root.join("target/release/new").exists());
        }
        drop(snap);
        assert!(!s.exists());
        assert_eq!(std::fs::read_to_string(root.join("target/release/app")).unwrap(), "built in the working folder");
        assert!(root.join("build/out").exists());
    }

    #[test]
    fn a_left_copy_is_swept_by_the_next_one_and_a_live_one_is_not() {
        let base = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        std::fs::write(repo.path().join("f"), "x").unwrap();
        let live = Snapshot::create_in(base.path(), repo.path(), "watch").unwrap();
        // A copy whose run is gone: the folder and its record without a held lock.
        let left = base.path().join("left-watch-1");
        std::fs::create_dir_all(left.join("sub")).unwrap();
        std::fs::write(
            base.path().join("left-watch-1.json"),
            r#"{"kantoku_snapshot":1,"root":"/x","kind":"watch","pid":1,"started_at":"t"}"#,
        )
        .unwrap();
        // Not ours: never removed.
        std::fs::create_dir_all(base.path().join("other")).unwrap();
        let next = Snapshot::create_in(base.path(), repo.path(), "spike").unwrap();
        assert!(!left.exists());
        assert!(live.path().exists() && next.path().exists());
        assert!(base.path().join("other").exists());
        assert_eq!(std::fs::read_to_string(live.path().join("f")).unwrap(), "x");
    }

    #[test]
    fn copy_back_adds_and_replaces_files() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(a.path().join("box/sub")).unwrap();
        std::fs::write(a.path().join("box/sub/n.txt"), "new").unwrap();
        std::fs::create_dir_all(b.path().join("box")).unwrap();
        std::fs::write(b.path().join("box/keep.txt"), "keep").unwrap();
        copy_back(&a.path().join("box"), &b.path().join("box")).unwrap();
        assert_eq!(std::fs::read_to_string(b.path().join("box/sub/n.txt")).unwrap(), "new");
        assert!(b.path().join("box/keep.txt").exists());
    }
}

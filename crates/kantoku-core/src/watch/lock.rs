//! Exclusive advisory file locks (`flock`) used to keep one watch run per
//! repository and one scheduler per watch target, across processes.
//!
//! Unlike a "create the file if absent" lock file (what Daihon's `RunLock`
//! does), the OS releases an `flock` when the holder exits or crashes, so a
//! killed watcher never leaves a stale lock behind. The holder writes its PID
//! into the file for display only.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// A held lock; released when dropped.
#[derive(Debug)]
pub struct FileLock {
    file: File,
    path: PathBuf,
}

impl FileLock {
    /// Try to take the lock at `path` without blocking (a few short retries
    /// absorb a concurrent [`holder`] probe). `Ok(None)` when another holder
    /// has it.
    pub fn try_acquire(path: &Path) -> std::io::Result<Option<FileLock>> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        for attempt in 0..3 {
            match file.try_lock() {
                Ok(()) => {
                    file.set_len(0)?;
                    file.seek(SeekFrom::Start(0))?;
                    writeln!(file, "{}", std::process::id())?;
                    file.flush()?;
                    return Ok(Some(FileLock {
                        file,
                        path: path.to_path_buf(),
                    }));
                }
                Err(TryLockError::WouldBlock) if attempt < 2 => std::thread::sleep(Duration::from_millis(30)),
                Err(TryLockError::WouldBlock) => return Ok(None),
                Err(TryLockError::Error(e)) => return Err(e),
            }
        }
        Ok(None)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = self.file.set_len(0);
        let _ = self.file.unlock();
    }
}

/// Who holds the lock at `path`: `None` when nobody does (or the file does
/// not exist), `Some(pid)` (the PID may be unknown) otherwise.
pub fn holder(path: &Path) -> Option<Option<u32>> {
    let mut file = OpenOptions::new().read(true).open(path).ok()?;
    match file.try_lock() {
        Ok(()) => {
            let _ = file.unlock();
            None
        }
        Err(TryLockError::WouldBlock) => {
            let mut raw = String::new();
            let _ = file.read_to_string(&mut raw);
            Some(raw.trim().parse().ok())
        }
        Err(TryLockError::Error(_)) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_acquire_fails_until_the_first_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/watch.lock");
        assert_eq!(holder(&path), None);
        let first = FileLock::try_acquire(&path).unwrap().expect("first acquire");
        assert_eq!(holder(&path), Some(Some(std::process::id())));
        assert!(FileLock::try_acquire(&path).unwrap().is_none(), "already held");
        drop(first);
        assert_eq!(holder(&path), None);
        assert!(FileLock::try_acquire(&path).unwrap().is_some(), "free again");
    }
}

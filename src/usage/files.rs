// SPDX-FileCopyrightText: 2026 Su Kang Yin <paradyse@gmail.com>
// SPDX-License-Identifier: GPL-2.0-or-later

//! Token files shared with the providers' own tools: a lock while one is
//! renewed, and private atomic writes.

use std::fs::{self, File, TryLockError};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

const LOCK_WAIT: Duration = Duration::from_secs(10);
/// The longest a token renewal may wait for the server while it holds the
/// lock; shorter than LOCK_WAIT, so a waiter outlasts a renewal.
pub const RENEWAL_TIMEOUT: Duration = Duration::from_secs(8);

/// An exclusive lock on `<target>.tokensonar-lock`, held until dropped. The kernel
/// drops it with the process, so a crash leaves nothing to clean up. The
/// file stays: removing it would let two processes lock different files.
pub struct Lock {
    _file: File,
}

impl Lock {
    pub fn acquire(target: &Path) -> Result<Self> {
        let mut path = target.as_os_str().to_owned();
        path.push(".tokensonar-lock");
        let path = PathBuf::from(path);
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(false);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let file = options
            .open(&path)
            .with_context(|| format!("cannot create {}", path.display()))?;
        let started = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Self { _file: file }),
                Err(TryLockError::WouldBlock) => {}
                Err(TryLockError::Error(e)) => {
                    return Err(e)
                        .with_context(|| format!("cannot lock {}", path.display()));
                }
            }
            if started.elapsed() > LOCK_WAIT {
                bail!(
                    "{} is held by another process; try again shortly",
                    path.display()
                );
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// Writes next to the target and renames over it, so a reader never sees half
/// a file and the tokens are never readable by others.
pub fn write_private(path: &Path, body: &str) -> Result<()> {
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".tokensonar.tmp");
    let temporary = PathBuf::from(temporary);
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options
        .open(&temporary)
        .with_context(|| format!("cannot write {}", temporary.display()))?;
    file.write_all(body.as_bytes())?;
    file.sync_all()?;
    drop(file);
    fs::rename(&temporary, path)
        .with_context(|| format!("cannot replace {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_is_exclusive_and_released() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join(".credentials.json");
        let lock = Lock::acquire(&target).unwrap();
        let path = dir.path().join(".credentials.json.tokensonar-lock");
        // Another open file description, as another process would have.
        let other = File::options().write(true).open(&path).unwrap();
        assert!(matches!(other.try_lock(), Err(TryLockError::WouldBlock)));
        drop(lock);
        other.try_lock().unwrap();
    }

    #[test]
    fn private_write_replaces_with_mode_600() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f.json");
        fs::write(&path, "old").unwrap();
        write_private(&path, "new").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "new");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }
}

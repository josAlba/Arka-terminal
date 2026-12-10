//! Single-instance guard (ARK-706).
//!
//! Arka keeps one SQLite database per data directory. Two processes writing it
//! concurrently can corrupt it, so [`bootstrap`](crate::bootstrap) takes an
//! exclusive advisory lock on `arka.lock` before touching storage. A second
//! instance fails to start with a clear Spanish error instead of racing the
//! first one.
//!
//! The lock is advisory and tied to an open file handle: `flock` on Unix (via
//! [`std::fs::File::try_lock`]) and `LockFileEx` on Windows. It only excludes
//! other Arka instances; a different program can still open the file. On Unix
//! the lock is released when the handle is closed, so keeping the guard alive
//! for as long as the runtime lives is what makes the guarantee hold.

use std::{
    fs::{File, OpenOptions, TryLockError},
    path::{Path, PathBuf},
};

use thiserror::Error;

/// Name of the lock file created inside the data directory.
pub const LOCK_FILE_NAME: &str = "arka.lock";

/// Why a second instance could not take the single-instance lock.
#[derive(Debug, Error)]
pub enum InstanceLockError {
    #[error("no se pudo abrir el archivo de bloqueo {}: {source}", path.display())]
    Open {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(
        "ya hay otra instancia de Arka Terminal en ejecución (bloqueo en {}); cierra esa ventana \
         antes de abrir una nueva",
        path.display()
    )]
    AlreadyRunning { path: PathBuf },
    #[error("no se pudo bloquear {}: {source}", path.display())]
    Lock {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// Exclusive advisory lock held for the lifetime of the runtime. Dropping it
/// closes the file, which releases the lock.
#[derive(Debug)]
pub struct InstanceLock {
    path: PathBuf,
    // Held only so the descriptor (and therefore the lock) stays alive.
    _file: File,
}

impl InstanceLock {
    /// Tries to take the single-instance lock inside `dir`. The directory must
    /// already exist.
    pub fn try_acquire_in(dir: &Path) -> Result<Self, InstanceLockError> {
        let path = dir.join(LOCK_FILE_NAME);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|source| InstanceLockError::Open { path: path.clone(), source })?;
        match file.try_lock() {
            Ok(()) => Ok(Self { path, _file: file }),
            Err(TryLockError::WouldBlock) => Err(InstanceLockError::AlreadyRunning { path }),
            Err(TryLockError::Error(source)) => Err(InstanceLockError::Lock { path, source }),
        }
    }

    /// Path of the lock file, useful for diagnostics.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);

    /// Temporary data directory, removed (with the lock file) on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "arka-instance-lock-{name}-{}-{}",
                std::process::id(),
                NEXT_DIR.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("crear directorio temporal");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn second_instance_in_the_same_process_is_rejected() {
        let dir = TempDir::new("second");
        let _first = InstanceLock::try_acquire_in(dir.path()).expect("primera instancia");

        let error = InstanceLock::try_acquire_in(dir.path()).expect_err("la segunda debe fallar");

        assert!(
            matches!(error, InstanceLockError::AlreadyRunning { .. }),
            "se esperaba AlreadyRunning: {error:?}"
        );
        assert!(
            error.to_string().contains("otra instancia"),
            "el mensaje debe explicar el conflicto en español: {error}"
        );
    }

    #[test]
    fn lock_is_reacquirable_after_the_first_guard_is_dropped() {
        let dir = TempDir::new("reacquire");
        let first = InstanceLock::try_acquire_in(dir.path()).expect("primera instancia");
        drop(first);

        InstanceLock::try_acquire_in(dir.path()).expect("tras soltar el bloqueo debe poder entrar");
    }

    #[test]
    fn lock_file_lives_in_the_data_dir() {
        let dir = TempDir::new("path");
        let guard = InstanceLock::try_acquire_in(dir.path()).expect("bloqueo");

        assert_eq!(guard.path(), dir.path().join(LOCK_FILE_NAME));
        assert!(guard.path().exists(), "el archivo de bloqueo debe crearse");
    }

    #[test]
    fn separate_directories_do_not_conflict() {
        let first = TempDir::new("one");
        let second = TempDir::new("two");

        let _a = InstanceLock::try_acquire_in(first.path()).expect("primer directorio");
        let _b = InstanceLock::try_acquire_in(second.path()).expect("segundo directorio");
    }
}

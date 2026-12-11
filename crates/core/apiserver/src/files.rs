//! Files read at startup and again whenever they change on disk.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::SystemTime,
};

type Stamp = Vec<Option<(SystemTime, u64)>>;

/// What the files look like now: changes when any is replaced or rewritten.
fn stamp(paths: &[PathBuf]) -> Stamp {
    paths
        .iter()
        .map(|p| {
            std::fs::metadata(p)
                .ok()
                .and_then(|m| Some((m.modified().ok()?, m.len())))
        })
        .collect()
}

/// A value loaded from files. [`Reloading::get`] loads it again when the files changed;
/// if the new files cannot be used, the last good value stays, a warning is logged, and the
/// next try waits for the files to change again.
pub(crate) struct Reloading<T> {
    paths: Vec<PathBuf>,
    load: fn(&[PathBuf]) -> Result<T, String>,
    /// The files' stamp, the value, and how many times it was reloaded.
    state: Mutex<(Stamp, Arc<T>, u64)>,
}

impl<T> Reloading<T> {
    /// Loads now, so bad files fail at startup.
    pub fn new(paths: Vec<PathBuf>, load: fn(&[PathBuf]) -> Result<T, String>) -> Result<Self, String> {
        let st = stamp(&paths);
        let value = load(&paths)?;
        Ok(Self {
            paths,
            load,
            state: Mutex::new((st, Arc::new(value), 0)),
        })
    }

    pub fn get(&self) -> Arc<T> {
        self.current().1
    }

    /// Grows by one with every reload; checks the files first, like [`Reloading::get`].
    pub fn version(&self) -> u64 {
        self.current().0
    }

    fn current(&self) -> (u64, Arc<T>) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let now = stamp(&self.paths);
        if now != state.0 {
            match (self.load)(&self.paths) {
                Ok(value) => {
                    tracing::info!(files = ?self.paths, "reloaded");
                    state.1 = Arc::new(value);
                    state.2 += 1;
                }
                Err(e) => {
                    tracing::warn!(files = ?self.paths, error = %e, "cannot reload; keeping the last good files")
                }
            }
            state.0 = now;
        }
        (state.2, state.1.clone())
    }
}

/// Reads a file as text, with the path in the error.
pub(crate) fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use std::{
        sync::atomic::{AtomicUsize, Ordering},
        time::Duration,
    };

    use super::*;

    /// Calls of `count_loads`; only the test below uses it.
    static LOADS: AtomicUsize = AtomicUsize::new(0);

    /// Loads a number from the first file, counting each call.
    fn count_loads(paths: &[PathBuf]) -> Result<u32, String> {
        LOADS.fetch_add(1, Ordering::SeqCst);
        read(&paths[0])?.trim().parse().map_err(|e| format!("{e}"))
    }

    /// Writes `text` and waits until the file's stamp shows the change.
    fn rewrite(path: &PathBuf, text: &str) {
        let before = stamp(std::slice::from_ref(path));
        loop {
            std::fs::write(path, text).unwrap();
            if stamp(std::slice::from_ref(path)) != before {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn files_are_read_only_when_they_change() {
        let dir = std::env::temp_dir().join(format!("mola-apiserver-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("value");
        rewrite(&file, "1\n");
        let loaded = || LOADS.load(Ordering::SeqCst);

        let r = Reloading::new(vec![file.clone()], count_loads).unwrap();
        assert_eq!(loaded(), 1);
        assert_eq!(r.version(), 0);
        // Unchanged files are not read again.
        for _ in 0..3 {
            assert_eq!(*r.get(), 1);
        }
        assert_eq!(loaded(), 1);

        rewrite(&file, "22\n");
        assert_eq!(*r.get(), 22);
        assert_eq!(*r.get(), 22);
        assert_eq!(loaded(), 2);
        assert_eq!(r.version(), 1);

        // A broken file is tried once; the last good value stays until the file changes.
        rewrite(&file, "not a number\n");
        for _ in 0..3 {
            assert_eq!(*r.get(), 22);
        }
        assert_eq!(loaded(), 3, "a broken file was read more than once");
        // A missing file too.
        std::fs::remove_file(&file).unwrap();
        for _ in 0..3 {
            assert_eq!(*r.get(), 22);
        }
        assert_eq!(loaded(), 4, "a missing file was read more than once");
        assert_eq!(r.version(), 1, "failed reloads do not count");

        // Fixed files are read again; `version` notices on its own.
        rewrite(&file, "333\n");
        assert_eq!(r.version(), 2);
        assert_eq!(*r.get(), 333);
        assert_eq!(loaded(), 5);
        let _ = std::fs::remove_dir_all(dir);
    }
}

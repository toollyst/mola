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
    state: Mutex<(Stamp, Arc<T>)>,
}

impl<T> Reloading<T> {
    /// Loads now, so bad files fail at startup.
    pub fn new(paths: Vec<PathBuf>, load: fn(&[PathBuf]) -> Result<T, String>) -> Result<Self, String> {
        let st = stamp(&paths);
        let value = load(&paths)?;
        Ok(Self {
            paths,
            load,
            state: Mutex::new((st, Arc::new(value))),
        })
    }

    pub fn get(&self) -> Arc<T> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let now = stamp(&self.paths);
        if now != state.0 {
            match (self.load)(&self.paths) {
                Ok(value) => {
                    tracing::info!(files = ?self.paths, "reloaded");
                    state.1 = Arc::new(value);
                }
                Err(e) => {
                    tracing::warn!(files = ?self.paths, error = %e, "cannot reload; keeping the last good files")
                }
            }
            state.0 = now;
        }
        state.1.clone()
    }
}

/// Reads a file as text, with the path in the error.
pub(crate) fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))
}

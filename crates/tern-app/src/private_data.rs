//! Engine storage for private windows.
//!
//! Without a `config_dir`, Servo keeps cookies in memory but puts IndexedDB (client storage) in
//! an anonymous temporary directory that is never deleted, so private-window data stayed on
//! disk after quitting. Private windows instead get a Tern-owned 0700 directory that is removed
//! on exit, and directories left by a crash are removed at the next start.

use std::path::PathBuf;
use std::sync::OnceLock;

static DIR: OnceLock<PathBuf> = OnceLock::new();
const PREFIX: &str = "tern-private-";

/// Create this process's private engine directory (once).
pub fn create() -> Option<PathBuf> {
    if let Some(d) = DIR.get() {
        return Some(d.clone());
    }
    use std::os::unix::fs::DirBuilderExt;
    let dir = std::env::temp_dir().join(format!("{PREFIX}{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::DirBuilder::new().mode(0o700).create(&dir).ok()?;
    let _ = DIR.set(dir.clone());
    Some(dir)
}

/// Delete this process's private engine directory, if any.
pub fn remove() {
    if let Some(d) = DIR.get() {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// Delete private directories of Tern processes that are no longer running (crash leftovers).
pub fn clean_stale() {
    let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else { return };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(pid) = name.strip_prefix(PREFIX).and_then(|p| p.parse::<i32>().ok()) else { continue };
        if pid != std::process::id() as i32 && unsafe { libc::kill(pid, 0) } != 0 {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

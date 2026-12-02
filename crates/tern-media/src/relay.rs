//! Media telemetry across processes.
//!
//! With Servo's `multiprocess` mode, media players (and so GStreamer decoders) run in the
//! `tern --content-process` children, but the Media drawer and automation reports live in the
//! browser process. Each content process installs the tracer and rewrites a JSON snapshot of
//! its pipelines into a per-browser directory every 500 ms; the browser merges the fresh files
//! with its own pipelines. The directory is passed to children through [`ENV_DIR`], which
//! Servo's process spawning inherits.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::PipelineStats;

/// Environment variable naming the relay directory.
pub const ENV_DIR: &str = "TERN_MEDIA_RELAY_DIR";
const INTERVAL: Duration = Duration::from_millis(500);
/// Files not rewritten for this long belong to exited processes.
const STALE: Duration = Duration::from_secs(3);

/// Browser process: create a private relay directory for this process. The caller must put
/// the path into [`ENV_DIR`] before content processes are spawned.
pub fn create_dir() -> Option<PathBuf> {
    let dir = std::env::temp_dir().join(format!("tern-media-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    // Created 0700 atomically (no window with wider permissions); fails if something already
    // re-appeared at this path rather than reusing it.
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().mode(0o700).create(&dir).ok()?;
    }
    #[cfg(not(unix))]
    std::fs::create_dir(&dir).ok()?;
    Some(dir)
}

/// Content process: install the tracer and start exporting, if the browser asked for it.
///
/// Servo initialises GStreamer itself when the content process starts (on macOS from the
/// bundle's plugin directory), so the tracer is installed only after that has happened, never
/// before; players are created later, by page script.
pub fn start_export_from_env() -> bool {
    let Some(dir) = std::env::var_os(ENV_DIR).map(PathBuf::from) else { return false };
    let path = dir.join(format!("media-{}.json", std::process::id()));
    std::thread::Builder::new()
        .name("tern-media-relay".into())
        .spawn(move || {
            // Service-worker processes never initialise media; give up after a minute.
            for _ in 0..1200 {
                if unsafe { gstreamer::ffi::gst_is_initialized() } != 0 {
                    if crate::install() {
                        export_loop(&path);
                    }
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        })
        .is_ok()
}

fn export_loop(path: &Path) {
    let tmp = path.with_extension("tmp");
    loop {
        let pipelines = crate::snapshot();
        if !pipelines.is_empty() {
            if let Ok(json) = serde_json::to_vec(&pipelines) {
                if std::fs::write(&tmp, json).is_ok() {
                    let _ = std::fs::rename(&tmp, path);
                }
            }
        }
        if !path.parent().is_some_and(Path::exists) {
            return; // the browser went away and removed the directory
        }
        std::thread::sleep(INTERVAL);
    }
}

/// `O_NOFOLLOW` on open, so a file swapped for a symlink after the metadata check is refused.
trait NoFollow {
    fn custom_flags_nofollow(&mut self) -> &mut Self;
}

impl NoFollow for std::fs::OpenOptions {
    fn custom_flags_nofollow(&mut self) -> &mut Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            self.custom_flags(libc::O_NOFOLLOW);
        }
        self
    }
}

/// Browser process: pipelines reported by live content processes.
pub fn import(dir: &Path) -> Vec<PipelineStats> {
    // Trust boundary: content processes (possibly compromised, and able to write this
    // directory from inside their sandbox) produce these files. Read only regular files (no
    // symlinks), at most MAX_FILE_BYTES each, at most MAX_FILES of them.
    use std::io::Read;
    const MAX_FILE_BYTES: u64 = 1 << 20;
    const MAX_FILES: usize = 64;
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else { return out };
    for entry in entries.flatten().take(MAX_FILES * 4) {
        let path = entry.path();
        if path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        // DirEntry::metadata does not follow symlinks on Unix.
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.file_type().is_file() || meta.len() > MAX_FILE_BYTES {
            let _ = std::fs::remove_file(&path);
            continue;
        }
        let fresh = meta.modified().ok().and_then(|t| SystemTime::now().duration_since(t).ok()).is_some_and(|age| age < STALE);
        if !fresh {
            let _ = std::fs::remove_file(&path);
            continue;
        }
        let mut bytes = Vec::new();
        let read = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags_nofollow()
            .open(&path)
            .and_then(|f| f.take(MAX_FILE_BYTES).read_to_end(&mut bytes));
        if read.is_err() {
            continue;
        }
        if let Ok(mut v) = serde_json::from_slice::<Vec<PipelineStats>>(&bytes) {
            v.truncate(64);
            out.append(&mut v);
        }
        if out.len() >= MAX_FILES * 4 {
            break;
        }
    }
    out
}

/// This process's pipelines plus those of its content processes (if a relay is set up),
/// oldest first.
pub fn snapshot_all() -> Vec<PipelineStats> {
    let mut v = crate::snapshot();
    if let Some(dir) = std::env::var_os(ENV_DIR) {
        v.extend(import(Path::new(&dir)));
        v.sort_by(|a, b| b.age_ms.partial_cmp(&a.age_ms).unwrap_or(std::cmp::Ordering::Equal));
    }
    v
}

/// Browser process: remove the relay directory on exit.
pub fn remove_dir() {
    if let Some(dir) = std::env::var_os(ENV_DIR) {
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exported_snapshots_round_trip_and_go_stale() {
        let dir = tempfile::tempdir().unwrap();
        let stats = vec![PipelineStats {
            pipeline: "playbin3@1".into(),
            frames_at_sink: 42,
            sink_fps: 30.0,
            active: true,
            decoders: vec![crate::DecoderInfo { factory: "vp8dec".into(), frames_out: 42, ..Default::default() }],
            ..Default::default()
        }];
        std::fs::write(dir.path().join("media-1.json"), serde_json::to_vec(&stats).unwrap()).unwrap();
        std::fs::write(dir.path().join("ignored.txt"), b"x").unwrap();
        let got = import(dir.path());
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].frames_at_sink, 42);
        assert!(got[0].active, "computed fields survive the trip");
        assert_eq!(got[0].decoders[0].factory, "vp8dec");

        // A file from a process that stopped writing is ignored and cleaned up.
        let old = std::fs::File::options().write(true).open(dir.path().join("media-1.json")).unwrap();
        old.set_modified(SystemTime::now() - Duration::from_secs(10)).unwrap();
        assert!(import(dir.path()).is_empty());
        assert!(!dir.path().join("media-1.json").exists());
    }

    /// Content processes are untrusted: oversized files and symlinks are never read.
    #[test]
    fn import_rejects_oversized_files_and_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let stats = vec![PipelineStats { pipeline: "p@1".into(), frames_at_sink: 7, ..Default::default() }];
        let good = serde_json::to_vec(&stats).unwrap();
        // A valid file outside the relay dir, reachable only through a symlink.
        std::fs::write(outside.path().join("secret.json"), &good).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(outside.path().join("secret.json"), dir.path().join("link.json")).unwrap();
        // An oversized file (2 MiB of padding inside a JSON string).
        let big = format!("[{{\"pipeline\":\"{}\"}}]", "x".repeat(2 << 20));
        std::fs::write(dir.path().join("big.json"), big).unwrap();
        std::fs::write(dir.path().join("ok.json"), &good).unwrap();
        let got = import(dir.path());
        assert_eq!(got.len(), 1, "only the regular, small file is read: {got:?}");
        assert_eq!(got[0].frames_at_sink, 7);
        assert!(outside.path().join("secret.json").exists(), "the symlink target is never touched");
    }
}

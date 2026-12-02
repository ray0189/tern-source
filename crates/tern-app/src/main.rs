//! Tern — a lightweight, private web browser built on the Servo engine.

mod app;
mod engine_prefs;
mod private_data;
mod automation;
mod browser;
mod ext_protocol;
mod extensions;
mod input;
mod lists;
mod permissions;
mod ui;

use std::path::PathBuf;

use winit::event_loop::EventLoop;

use crate::app::{App, AppEvent};

/// Command-line options. Kept deliberately small.
pub struct Options {
    pub private: bool,
    pub profile_dir: PathBuf,
    pub urls: Vec<String>,
    /// `Some(true)` for `--multiprocess`, `Some(false)` for `--single-process`, `None` to use
    /// the profile setting.
    pub multiprocess: Option<bool>,
    /// `--sandbox` (default in multiprocess mode): confine content processes with Tern's
    /// Seatbelt sandbox (implies multiprocess). `--no-sandbox` turns it off for debugging.
    pub sandbox: bool,
}

fn parse_args() -> Result<Options, String> {
    let mut private = false;
    let mut profile_dir = None;
    let mut urls = Vec::new();
    let mut multiprocess = None;
    let mut sandbox = true;
    let mut sandbox_forced = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--content-process" => {
                let token = args.next().ok_or("--content-process needs a token")?;
                // Confine this process before Servo starts any threads. Exits (never falls back
                // to running unconfined) if the browser asked for a sandbox that cannot be applied.
                let relay = std::env::var_os(tern_media::relay::ENV_DIR).map(PathBuf::from);
                if let Some(report) = tern_sandbox::enter_from_env(relay.as_deref()) {
                    eprintln!("tern[{}]: content process sandboxed ({})", std::process::id(), report.summary());
                }
                exit_with_parent();
                engine_prefs::enable_style_features();
                // Media players run here in multiprocess mode; report their telemetry.
                tern_media::relay::start_export_from_env();
                servo::run_content_process(token);
                std::process::exit(0);
            },
            "--private" => private = true,
            "--multiprocess" => multiprocess = Some(true),
            "--single-process" => multiprocess = Some(false),
            "--sandbox" => {
                sandbox = true;
                sandbox_forced = true;
            },
            "--no-sandbox" => sandbox = false,
            "--play" => {
                let file = args.next().ok_or("--play needs a file")?;
                std::process::exit(if open_in_player(std::path::Path::new(&file)) { 0 } else { 1 });
            },
            "--profile" => profile_dir = Some(PathBuf::from(args.next().ok_or("--profile needs a path")?)),
            "--help" | "-h" => {
                println!(
                    "tern [--private] [--profile DIR] [--multiprocess | --single-process] [--no-sandbox] [--play MEDIA_FILE] [URL...]"
                );
                std::process::exit(0);
            },
            other if other.starts_with("-psn_") => {}, // macOS Finder launch argument
            other => urls.push(other.to_owned()),
        }
    }
    let profile_dir = profile_dir.unwrap_or_else(|| {
        dirs::data_dir().unwrap_or_else(std::env::temp_dir).join("Tern").join("Default")
    });
    // An explicit --sandbox also forces multiprocess mode (there is no sandbox in-process).
    if sandbox_forced {
        multiprocess = Some(true);
    }
    Ok(Options { private, profile_dir, urls, multiprocess, sandbox })
}

const MEDIA_EXTENSIONS: &[&str] = &[
    "mp4", "m4v", "mov", "mkv", "webm", "avi", "ts", "m2ts", "mpg", "mpeg", "ogv", "mp3", "m4a", "aac", "flac",
    "ogg", "oga", "opus", "wav", "aiff", "wma", "wmv",
];

pub fn is_media_file(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| MEDIA_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

/// Play a local file in `tern-player`, a separate process next to the `tern` executable, so
/// local media is decoded outside the browser process.
pub fn open_in_player(path: &std::path::Path) -> bool {
    let Some(player) = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("tern-player"))) else {
        return false;
    };
    std::process::Command::new(player).arg(path).spawn().is_ok()
}

/// macOS malloc keeps freed large blocks (over ~120 KB) in a per-process cache for reuse. Servo
/// serializes and rebuilds multi-megabyte display lists every frame, so that cache fills with
/// empty "Malloc Large" regions (measured at 187 MB in a Wikipedia content process against
/// ~100 MB of live heap). `MallocLargeCache=0` returns those pages to the system instead; A/B
/// against the same build showed 30-50% less memory with no CPU or load-time cost. libmalloc
/// reads the variable at process start, so setting it here covers the content and helper
/// processes this one spawns; the app bundle sets it for this process via `LSEnvironment`.
#[cfg(target_os = "macos")]
fn configure_malloc_for_children() {
    if std::env::var_os("MallocLargeCache").is_none() {
        // SAFETY: called first thing in `main`, before any other thread exists.
        unsafe { std::env::set_var("MallocLargeCache", "0") };
    }
}

fn main() {
    #[cfg(target_os = "macos")]
    configure_malloc_for_children();
    tern_media::use_patched_media_libraries_in_dev_builds();
    tern_media::configure_bundled_gstreamer();
    let options = match parse_args() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("tern: {e}");
            std::process::exit(2);
        },
    };

    // Content processes inherit this and report media telemetry there (see tern_media::relay).
    // Set while the process is still single-threaded.
    if let Some(dir) = tern_media::relay::create_dir() {
        unsafe { std::env::set_var(tern_media::relay::ENV_DIR, dir) };
    }

    private_data::clean_stale();
    engine_prefs::enable_style_features();

    rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .expect("install rustls crypto provider");

    let event_loop = EventLoop::<AppEvent>::with_user_event()
        .build()
        .expect("create event loop");
    let mut app = App::new(&event_loop, options);
    if let Err(e) = event_loop.run_app(&mut app) {
        eprintln!("tern: event loop error: {e}");
    }
    // Everything worth keeping (session, stats, downloads) was saved by `Browser::shutdown`.
    // Dropping Servo waits until every pipeline confirms it exited; a pipeline whose content
    // process was killed or crashed never answers (Servo 0.8 constellation), so bound the wait.
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_secs(5));
        eprintln!("tern: engine shutdown timed out (a content process died); exiting");
        tern_media::relay::remove_dir();
        private_data::remove();
        std::process::exit(0);
    });
    drop(app);
    tern_media::relay::remove_dir();
    private_data::remove();
}

/// A content process exits when the browser that started it is gone. Servo's content
/// processes only noticed a closed IPC channel on some paths, so after the browser crashed or
/// was killed they lived on as orphans (seen: dozens, days old, after killed test runs).
/// `getppid` changes when the parent dies (the process is re-parented), and is allowed in the
/// sandbox.
fn exit_with_parent() {
    // SAFETY: getppid has no preconditions.
    let parent = unsafe { libc::getppid() };
    let _ = std::thread::Builder::new().name("parent-watch".into()).spawn(move || {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            // SAFETY: as above.
            if unsafe { libc::getppid() } != parent {
                std::process::exit(0);
            }
        }
    });
}

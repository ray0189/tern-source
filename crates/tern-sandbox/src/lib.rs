//! Confinement for Tern's web content processes.
//!
//! Servo's own `--sandbox` (gaol) forks from the multi-threaded browser process and then
//! allocates, opens files and asserts before `exec` — which deadlocked or aborted in practice
//! (content processes never started in the Linux test container) — and its seccomp allowlist
//! dates from 2015 and kills a modern content process. Tern therefore spawns content processes
//! normally and lets each child confine **itself**, first thing in `main`, while it is still
//! single-threaded (so every thread it later creates inherits the restrictions):
//!
//! * **Linux**: Landlock (filesystem: read-only system/library/font paths, no access to the
//!   user's home or the profile, write access only to the media-telemetry relay directory;
//!   network: no TCP bind/connect; scoping: no signals or abstract-socket connections outside
//!   the sandbox) plus a seccomp-bpf deny list (no `execve`, `ptrace`, non-`AF_UNIX` sockets,
//!   namespaces, mounts, kernel modules, BPF, perf, keyrings, userfaultfd, io_uring…).
//! * **macOS**: a Seatbelt (SBPL) profile via `sandbox_init`. It is **unverified** on a Mac and
//!   therefore only used when the `sandbox_macos` setting is on.
//!
//! The browser process asks for it by setting [`ENV`] before content processes are spawned
//! (Servo's process spawning inherits the environment).

use std::path::{Path, PathBuf};

#[cfg(target_os = "linux")]
mod linux;
/// The Seatbelt profile is plain text and built (and unit-tested) on every platform.
pub mod macos;

/// Set to `1` in the browser process to confine every content process.
pub const ENV: &str = "TERN_SANDBOX";

/// What a content process may touch.
#[derive(Clone, Debug, Default)]
pub struct Policy {
    /// Directory trees (or files) the process may read (and map/execute).
    pub read_only: Vec<PathBuf>,
    /// Directory trees (or files) the process may also write.
    pub read_write: Vec<PathBuf>,
}

/// Which layers are active after [`apply`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// Landlock ABI version enforced (0 = Landlock unavailable).
    pub landlock_abi: i32,
    /// Landlock also restricts TCP (ABI 4+).
    pub landlock_net: bool,
    /// seccomp-bpf filter installed.
    pub seccomp: bool,
    /// macOS Seatbelt profile applied.
    pub seatbelt: bool,
}

impl Report {
    pub fn summary(&self) -> String {
        if self.seatbelt {
            return "seatbelt".into();
        }
        let mut parts = Vec::new();
        if self.landlock_abi > 0 {
            parts.push(format!("landlock v{}{}", self.landlock_abi, if self.landlock_net { "+net" } else { "" }));
        }
        if self.seccomp {
            parts.push("seccomp".into());
        }
        if parts.is_empty() { "none".into() } else { parts.join(", ") }
    }

    /// At least one effective confinement layer is active.
    pub fn is_confined(&self) -> bool {
        self.seatbelt || self.landlock_abi > 0 || self.seccomp
    }
}

/// True if the browser asked for sandboxed content processes.
pub fn requested() -> bool {
    std::env::var_os(ENV).is_some_and(|v| v == "1")
}

impl Policy {
    /// The policy for a Servo content process on this machine.
    ///
    /// `relay_dir` is the media-telemetry directory (the only writable location).
    pub fn content_process(relay_dir: Option<&Path>) -> Policy {
        let mut p = Policy::default();
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let xdg = |var: &str, fallback: &str| {
            std::env::var_os(var)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .or_else(|| home.as_ref().map(|h| h.join(fallback)))
        };

        // The executable's directory: bundled libraries and GStreamer plugins (macOS bundle).
        if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) {
            p.read_only.push(dir.clone());
            #[cfg(target_os = "macos")]
            if let Some(contents) = dir.parent() {
                p.read_only.push(contents.to_path_buf());
            }
        }
        if cfg!(target_os = "linux") {
            for d in ["/usr", "/lib", "/lib64", "/lib32", "/etc", "/opt", "/nix/store", "/gnu/store", "/snap"] {
                p.read_only.push(d.into());
            }
            for d in ["/sys/devices/system/cpu", "/sys/fs/cgroup", "/dev/urandom", "/dev/random", "/dev/zero"] {
                p.read_only.push(d.into());
            }
            // Only this process's own /proc entry (thread stacks, cgroup CPU quota, maps).
            if let Ok(pid) = std::fs::read_link("/proc/self") {
                p.read_only.push(Path::new("/proc").join(pid));
            }
            p.read_write.push("/dev/null".into());
            p.read_write.push("/dev/shm".into());
        }
        if cfg!(target_os = "macos") {
            for d in [
                "/System",
                "/usr/lib",
                "/usr/share",
                "/Library/Fonts",
                "/Library/Apple/System/Library",
                "/private/var/db/timezone",
                "/opt/homebrew",
                "/usr/local/lib",
                "/usr/local/Cellar",
                "/dev/urandom",
                "/dev/random",
            ] {
                p.read_only.push(d.into());
            }
            p.read_write.push("/dev/null".into());
        }
        // User fonts and caches that fonts and GStreamer read (never written from here).
        if let Some(h) = &home {
            p.read_only.push(h.join(".fonts"));
            p.read_only.push(h.join("Library/Fonts"));
            p.read_only.push(h.join("Library/Caches/Tern"));
        }
        if let Some(d) = xdg("XDG_DATA_HOME", ".local/share") {
            p.read_only.push(d.join("fonts"));
        }
        if let Some(d) = xdg("XDG_CACHE_HOME", ".cache") {
            p.read_only.push(d.join("fontconfig"));
            p.read_only.push(d.join("gstreamer-1.0"));
        }
        for var in ["GST_PLUGIN_PATH", "GST_PLUGIN_PATH_1_0", "GST_PLUGIN_SYSTEM_PATH", "GST_PLUGIN_SYSTEM_PATH_1_0"] {
            if let Some(v) = std::env::var_os(var) {
                p.read_only.extend(std::env::split_paths(&v).filter(|p| p.is_absolute()));
            }
        }
        for var in ["GST_REGISTRY", "GST_REGISTRY_1_0"] {
            if let Some(v) = std::env::var_os(var).map(PathBuf::from).filter(|p| p.is_absolute()) {
                p.read_only.push(v);
            }
        }
        if let Some(dir) = relay_dir {
            p.read_write.push(dir.to_path_buf());
        }
        p
    }
}

/// Confine the calling process. Call while it is single-threaded: on Linux, threads that
/// already exist are not covered by Landlock.
pub fn apply(policy: &Policy) -> Result<Report, String> {
    #[cfg(target_os = "linux")]
    return linux::apply(policy);
    #[cfg(target_os = "macos")]
    return macos::apply(policy);
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = policy;
        Err("no content-process sandbox on this platform".into())
    }
}

/// Content-process entry: confine if the browser asked for it. Errors are fatal by design —
/// a process that was meant to be sandboxed must not run web content unconfined.
pub fn enter_from_env(relay_dir: Option<&Path>) -> Option<Report> {
    if !requested() {
        return None;
    }
    // GStreamer must not try to rebuild its registry from inside the sandbox (that would exec
    // gst-plugin-scanner and write the cache); the browser process keeps it up to date.
    // SAFETY: called first thing in main, while single-threaded.
    unsafe { std::env::set_var("GST_REGISTRY_UPDATE", "no") };
    let mut policy = Policy::content_process(relay_dir);
    // A private, writable scratch directory (GStreamer's progressive-download buffer writes a
    // temp file into the user cache directory). Pin the registry path first so moving
    // XDG_CACHE_HOME does not hide the plugin registry.
    if let Some(scratch) = private_scratch_dir() {
        let registry = std::env::var_os("GST_REGISTRY").map(PathBuf::from).or_else(|| {
            let cache = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from)
                .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))?;
            let arch = if cfg!(target_arch = "aarch64") { "aarch64" } else { std::env::consts::ARCH };
            Some(cache.join("gstreamer-1.0").join(format!("registry.{arch}.bin")))
        });
        unsafe {
            if let Some(r) = &registry {
                std::env::set_var("GST_REGISTRY", r);
            }
            std::env::set_var("XDG_CACHE_HOME", &scratch);
            std::env::set_var("TMPDIR", &scratch);
        }
        if let Some(r) = registry {
            policy.read_only.push(r);
        }
        policy.read_write.push(scratch);
    }
    match apply(&policy) {
        Ok(report) if report.is_confined() => Some(report),
        Ok(_) => {
            eprintln!("tern: content-process sandbox requested but no layer could be enabled; refusing to run");
            std::process::exit(70);
        },
        Err(e) => {
            eprintln!("tern: content-process sandbox failed: {e}; refusing to run");
            std::process::exit(70);
        },
    }
}

/// A fresh 0700 directory under the system temp dir for this content process.
fn private_scratch_dir() -> Option<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let base = std::env::temp_dir();
    for i in 0..16u32 {
        let dir = base.join(format!("tern-content-{}-{i}", std::process::id()));
        if std::fs::DirBuilder::new().mode(0o700).create(&dir).is_ok() {
            return Some(dir);
        }
    }
    None
}

/// Remove scratch directories left by content processes that are no longer running.
pub fn clean_stale_scratch_dirs() {
    let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else { return };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(rest) = name.strip_prefix("tern-content-") else { continue };
        let Some(pid) = rest.split('-').next().and_then(|p| p.parse::<i32>().ok()) else { continue };
        // kill(pid, 0) fails with ESRCH when the process is gone.
        let alive = unsafe { libc::kill(pid, 0) } == 0;
        if !alive {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// One check from [`probe`]: `blocked` is what actually happened.
#[derive(Debug, Clone)]
pub struct ProbeResult {
    pub name: &'static str,
    pub should_block: bool,
    pub blocked: bool,
    pub detail: String,
}

/// Try things a confined content process must not be able to do (and a few it must), from
/// inside the sandbox. `secret` is a readable file outside the policy, `writable` a directory
/// inside `read_write`, `forbidden_dir` a writable directory outside the policy.
pub fn probe(secret: &Path, writable: &Path, forbidden_dir: &Path) -> Vec<ProbeResult> {
    let mut out = Vec::new();
    let mut check = |name, should_block, r: std::io::Result<()>| {
        out.push(ProbeResult {
            name,
            should_block,
            blocked: r.is_err(),
            detail: r.err().map(|e| e.to_string()).unwrap_or_else(|| "ok".into()),
        });
    };
    check("read file outside policy (profile/home)", true, std::fs::read(secret).map(drop));
    check("write outside policy", true, std::fs::write(forbidden_dir.join("tern-sandbox-probe"), b"x"));
    check("write relay directory", false, {
        let f = writable.join("probe.json");
        std::fs::write(&f, b"[]").and_then(|_| std::fs::remove_file(&f))
    });
    #[cfg(unix)]
    check("read system library directory", false, std::fs::read_dir(if cfg!(target_os = "macos") { "/usr/lib" } else { "/usr/lib" }).map(drop));
    check("exec a program", true, std::process::Command::new("/bin/sh").arg("-c").arg("exit 0").status().map(drop));
    check("TCP connect", true, std::net::TcpStream::connect_timeout(&"127.0.0.1:9".parse().unwrap(), std::time::Duration::from_millis(300)).map(drop).or_else(|e| {
        // Connection refused means the socket was created and the connect went out: not blocked.
        if e.kind() == std::io::ErrorKind::ConnectionRefused || e.kind() == std::io::ErrorKind::TimedOut { Ok(()) } else { Err(e) }
    }));
    check("UDP socket", true, std::net::UdpSocket::bind("127.0.0.1:0").map(drop));
    #[cfg(target_os = "linux")]
    {
        check("ptrace parent", true, linux::try_ptrace(unsafe { libc::getppid() }));
        check("new user namespace", true, linux::try_unshare());
    }
    out
}

//! macOS: a Seatbelt (SBPL) profile applied with `sandbox_init`.
//!
//! Verified on Apple Silicon macOS by `tests/probe.rs` (file, exec and network escapes blocked).

#[cfg(target_os = "macos")]
use std::ffi::{CStr, CString};
#[cfg(target_os = "macos")]
use std::os::raw::{c_char, c_int};
use std::path::Path;

use crate::Policy;
#[cfg(target_os = "macos")]
use crate::Report;

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn sandbox_init(profile: *const c_char, flags: u64, errorbuf: *mut *mut c_char) -> c_int;
    fn sandbox_free_error(errorbuf: *mut c_char);
}

fn quote(p: &Path) -> String {
    // Seatbelt matches resolved paths (e.g. /var -> /private/var, /tmp -> /private/tmp).
    let resolved = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let s = resolved.to_string_lossy();
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The SBPL profile for `policy` (public for tests and for review on the Mac).
pub fn profile(policy: &Policy) -> String {
    let mut s = String::from(
        r#"(version 1)
(deny default)
; Basic process operations on itself.
(allow process-info* (target self))
(allow signal (target self))
(allow sysctl-read)
(allow file-read-metadata)
(allow ipc-posix-shm-read* ipc-posix-shm-write-data)
; IPC with the browser: ipc-channel registers Mach services with this prefix.
(allow mach-lookup
  (global-name-prefix "org.rust-lang.ipc-channel.")
  (global-name "com.apple.fonts")
  (global-name "com.apple.FontObjectsServer")
  (global-name "com.apple.FontServer")
  (global-name "com.apple.cfprefsd.daemon")
  (global-name "com.apple.cfprefsd.agent")
  (global-name "com.apple.logd")
  (global-name "com.apple.system.logger")
  (global-name "com.apple.system.notification_center")
  (global-name "com.apple.system.opendirectoryd.libinfo")
  ; VideoToolbox hardware decoding runs in an XPC service.
  (global-name "com.apple.coremedia.videodecoder")
  (global-name-prefix "com.apple.VTDecoderXPCService")
  (global-name "com.apple.coremedia.decompressionsession.xpc")
  ; Per-user temporary directory lookup (confstr / NSTemporaryDirectory).
  (global-name "com.apple.bsd.dirhelper")
  ; Audio output for <audio>/<video> (GStreamer osxaudiosink -> CoreAudio HAL). Without these
  ; the sink found no device and fell back to a silent fakesink.
  (global-name "com.apple.audio.audiohald")
  (global-name "com.apple.audio.AudioComponentRegistrar"))
(allow file-read* (subpath "/Library/Audio/Plug-Ins/HAL"))
; Deliberately NOT allowed: com.apple.windowserver.active (no GL/window-server access; sandboxed
; media decodes on VideoToolbox and converts on the CPU), tccd, coreservicesd, launch services.
(allow iokit-open
  (iokit-user-client-class "AGXDeviceUserClient")
  (iokit-user-client-class "IOSurfaceRootUserClient")
  (iokit-user-client-class "AppleAVDUserClient"))
(allow iokit-get-properties)
(allow user-preference-read)
; No network: the browser process does all fetching.
(deny network*)
(deny process-exec*)
(deny process-fork)
"#,
    );
    for p in &policy.read_only {
        s.push_str(&format!("(allow file-read* (subpath {}))\n", quote(p)));
    }
    for p in &policy.read_write {
        s.push_str(&format!("(allow file-read* file-write* (subpath {}))\n", quote(p)));
    }
    s
}

#[cfg(target_os = "macos")]
pub fn apply(policy: &Policy) -> Result<Report, String> {
    let text = CString::new(profile(policy)).map_err(|e| e.to_string())?;
    let mut err: *mut c_char = std::ptr::null_mut();
    let r = unsafe { sandbox_init(text.as_ptr(), 0, &mut err) };
    if r != 0 {
        let msg = if err.is_null() {
            "sandbox_init failed".to_owned()
        } else {
            let m = unsafe { CStr::from_ptr(err) }.to_string_lossy().into_owned();
            unsafe { sandbox_free_error(err) };
            m
        };
        return Err(msg);
    }
    Ok(Report { seatbelt: true, ..Default::default() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_is_balanced_and_grants_only_policy_paths() {
        let policy = Policy {
            read_only: vec!["/opt/fonts \"x\"".into()],
            read_write: vec!["/tmp/relay".into()],
        };
        let p = profile(&policy);
        let depth = p.chars().try_fold(0i32, |d, c| match c {
            '(' => Some(d + 1),
            ')' => if d == 0 { None } else { Some(d - 1) },
            _ => Some(d),
        });
        assert_eq!(depth, Some(0), "parentheses balance");
        assert!(p.contains("(deny default)"));
        assert!(p.contains("(deny network*)"));
        assert!(p.contains(r#"(allow file-read* (subpath "/opt/fonts \"x\""))"#), "{p}");
        assert!(p.contains(r#"(allow file-read* file-write* (subpath "/tmp/relay"))"#));
        assert_eq!(p.matches("file-write*").count(), 1, "only the relay directory is writable");
    }
}

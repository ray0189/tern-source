# Security audit

Date: 2026-11-24, Apple Silicon macOS (Darwin 27.2), Servo 0.8.0 + Tern patches.
Every "verified" item has a test or command listed as evidence. Nothing here is a guarantee
beyond what the evidence shows.

Severity: **P0** critical · **P1** high · **P2** medium · **P3** low.

## Process isolation and sandbox

| # | Finding | Sev | Status | Evidence |
|---|---|---|---|---|
| S1 | Web content ran **unsandboxed** on Apple Silicon. Servo's own sandbox (gaol) is compiled out on ARM and `--sandbox` panics at startup ("Sandboxing is not supported on … ARM"); the same panic reproduces on the upstream nightly 2026-11-23. | P0 | **Fixed, on by default** in multiprocess mode (`--no-sandbox` to disable) | `crates/tern-sandbox` applies a Seatbelt profile (`sandbox_init`, deny-default) in each content process before any thread starts. `cargo test -p tern-sandbox` runs a real confined child and checks escapes from inside: reading the profile/home **blocked**, writing outside policy **blocked**, `exec` **blocked**, TCP connect **blocked**, UDP socket **blocked**, system libraries readable, relay dir writable. |
| S2 | Silent fallback to an unconfined content process | P0 | **Prevented** | `tern_sandbox::enter_from_env` exits with status 70 if the sandbox cannot be applied; Servo's own `opts.sandbox` is never set (it would panic). |
| S3 | Sandboxed GL path crashed the content process (VideoToolbox decoder got a null GL context; segfault in `gst_video_texture_cache_set_format`, crash reports analysed) | P1 | **Fixed** | Sandboxed content processes do not get the window-server (`com.apple.windowserver.active`) service; media there uses hardware decode + CPU colour conversion (`render.rs`). 1080p60 VP9 plays sandboxed (`tests/e2e`, manual run: `rs=4 t=2.0 w=1920`). |
| S4 | Sandbox not the default | P1 | **Fixed: default since 2026-11-24** — 4K60 restored with multithreaded CPU conversion (61 fps, `tests/sandbox/media_check.py`); e2e 40/40 and 15/17 sites in default mode. Single-process mode prints that content is not sandboxed. Earlier evaluation: | Verified sandboxed: e2e 40/40, real sites 14/17 (same failures as unsandboxed plus a YouTube timing miss), audio + 1080p60 (`tests/sandbox/media_check.py`). Cost: 4K60 drops from 61 to ~50 fps because colour conversion moves to the CPU (no window-server/GL in the sandbox). Restoring it needs cross-process IOSurface frame sharing (GPU work in the browser process). |
| S4b | Sandboxed pages had **no audio** (CoreAudio HAL denied → GStreamer fell back to a silent `fakesink`) | P1 | **Fixed** | Profile allows `com.apple.audio.audiohald`, `com.apple.audio.AudioComponentRegistrar`, read-only `/Library/Audio/Plug-Ins/HAL`. Test: `sandbox.audio` (osxaudiosink, rate 1.008). |
| S4c | ORC JIT blocked in the sandbox (writes code to a temp file, maps it executable) | — | Evaluated, **not allowed** | Allowing executable mappings from the private scratch dir did not improve 4K (49–52 fps), so the allowance was reverted: no sandbox loosening without a measured benefit. |
| S5 | Telemetry relay: browser process read content-process files without size limit and followed symlinks (memory DoS from a compromised renderer) | P2 | **Fixed** | `relay::import` reads regular files only, `O_NOFOLLOW`, ≤ 1 MiB, bounded count; relay dir created 0700 atomically. Test: `relay::tests::import_rejects_oversized_files_and_symlinks`. |
| S6 | Sandboxed content processes get a private 0700 scratch dir (GStreamer download buffer) | — | Added | `tern_sandbox::private_scratch_dir`; stale dirs removed by `clean_stale_scratch_dirs`. |
| S7 | IPC trust boundary | P2 | Audited (partial) | Servo IPC (ipc-channel, Mach ports). Tern adds no IPC of its own beyond the relay files (S5). Content processes cannot reach the network or the profile (S1), so storage, cookies and fetching stay in the browser process. A full review of Servo's constellation message validation was not done. |

## Network security

| # | Finding | Sev | Status | Evidence |
|---|---|---|---|---|
| N1 | Certificate validation | — | **Verified** | badssl.com: expired, wrong.host, self-signed, untrusted-root all show "Certificate error"; sha256 loads. e2e `security.untrusted_cert_rejected` (WPT self-signed cert) passes. |
| N2 | No certificate **revocation** checking | P2 | Open | `revoked.badssl.com` loads. Servo has no OCSP/CRL; needs a CRLite/CRLSet-style mechanism. |
| N3 | Certificate exceptions | — | Audited | No `allowcert`/exception path in Tern's vendored servo-net; Tern exposes no UI to bypass certificate errors. |
| N4 | Mixed content | P2 | Implemented, not behaviourally verified | Servo implements blocking/upgrade (`servo-net/fetch/methods.rs` `should_request_be_blocked_as_mixed_content`, `should_upgrade_mixed_content_request`). The badssl active-mixed-content script now redirects, so that test is inconclusive; the passive image loaded (upgrade not confirmed). |
| N5 | CORS | — | **Verified** | e2e `net.cors_preflight` (preflight with custom header), `net.cors_blocks_unshared` (cross-origin read without ACAO rejected). |
| N6 | Network errors were reported as "CORS check failed" | P3 | **Fixed** | `http_loader.rs`: network errors returned as-is (found while root-causing YouTube; DNS failures were mislabelled). |
| N7 | CSP | — | **Verified** | e2e `page.csp`: inline script blocked under `script-src 'self'`, external same-origin script runs. |
| N8 | Third-party cookies are not blocked | P2 | Open | e2e shows SameSite behaviour; no third-party cookie policy beyond SameSite. Shield blocks known trackers. |
| N9 | Popups without user activation | — | **Verified blocked** | e2e `popup.blocked_without_gesture`; `popup.opens_on_click`, `popup.script_close` pass with real clicks. |

## Permissions, privileged surfaces

| # | Finding | Sev | Status | Evidence |
|---|---|---|---|---|
| P1 | Device/sensor permissions | — | Deny-all | `browser.rs` denies every `PermissionRequest` (no prompt UI). |
| P2 | Test hooks | P3 | Bounded | `TERN_TEST_SCRIPT`, `TERN_TEST_FILE_PICKER` (only honoured while a test script runs), `TERN_PREFS`, `TERN_NET_DEBUG`, `TERN_CONSOLE` are environment variables of the local user; not reachable from web content. `TERN_NET_DEBUG` logs host + first path segment only (no query strings, no bodies). |
| P3 | File uploads | — | Implemented | Native open panel; the page receives only the user-chosen paths, file reading happens in the browser process. |
| P4 | Fullscreen | — | Implemented | Requires user activation (Servo); Escape always exits; switching tabs exits. |
| P5 | Private browsing persistence | P2 | Not yet verified | Private windows pass no `config_dir` to Servo and skip history; a filesystem diff test is pending. |

## Supply chain

`cargo audit` (cargo-audit 0.23.0, 1,011 crates):

| Advisory | Crate | Status |
|---|---|---|
| RUSTSEC-2026-0459 (SQLite < 3.54 uninitialised page cache via crafted db+wal; local) | libsqlite3-sys 0.36 (bundles SQLite 3.51.1) | **Fixed**: `third_party/libsqlite3-sys` bundles SQLite 3.54.1 (tern-store tests pass) |
| RUSTSEC-2026-0594 (cookie private-jar nonce reuse after fork) | cookie 0.18.2 | **Fixed**: updated to 0.18.3 |
| RUSTSEC-2026-0594 | cookie 0.16.2 (via `webdriver` 0.54) | Open, low: the private-cookie feature is not used; needs a webdriver update |
| RUSTSEC-2023-0071 (RSA Marvin timing) | rsa 0.10.0-rc.19 (pinned `=` by servo-script-webcrypto 0.8.0) | Open: fixed by the next Servo release; affects WebCrypto RSA decryption timing |
| 12 "unmaintained" warnings (bincode 1, chrono, paste, ttf-parser, unic-*, zvariant…) | Servo dependency tree | Informational |

Licences (`cargo metadata`, 1,011 packages): all permissive or MPL-2.0; one dual-licensed
`Apache-2.0 OR GPL-2.0-only` crate (self_cell, used under Apache-2.0).

**Native libraries — release blocker (P1):** the app bundle includes Homebrew's FFmpeg built with
`--enable-gpl --enable-libx264 --enable-libx265`, so `libx264` and `libx265` (GPL) are shipped.
Tern only decodes, so the encoders are unnecessary. This also applies to the already-published
alpha DMGs. Options: drop the FFmpeg fallback (VideoToolbox + dav1d + libvpx + AudioToolbox cover
the main codecs) or bundle a decoder-only LGPL FFmpeg. The patched `libgstmse` (LGPL) is
dynamically linked and its source is in `third_party/gstmse`; a written source offer must
accompany any binary distribution.

## Unsafe Rust / FFI review

| Crate | `unsafe` sites | Notes |
|---|---|---|
| tern-mse | 29 | GStreamer MSE FFI. Ownership annotations checked (transfer-full arrays freed, `from_glib_full`/`none` match the C docs). `Send/Sync` on GObject wrappers relies on GStreamer object locking. |
| tern-sandbox | 25 | `sandbox_init`, Linux seccomp/landlock; exercised by `tests/probe.rs` on macOS. |
| tern-media | 6 | GStreamer tracer hooks. |
| servo-media-gstreamer (patched) | 5 | CGL context hand-off. |
| tern-app | 5 | env mutation before threads start (`set_var` in startup paths). |

Not done yet: fuzzing (MSE append parser, download filename sanitiser, Shield filter parser).

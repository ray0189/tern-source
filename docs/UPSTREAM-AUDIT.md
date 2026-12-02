# Upstream Servo audit

Date: 2026-11-24. Tern pins **Servo 0.8.0** (crates.io, released 2026-11-07; GitHub tag `v0.8.0`
2026-11-09) and vendors patched copies of several crates (`third_party/`, see `PATCHES.md`).
Upstream `main` was **441 commits** ahead of `v0.8.0` at the time of the audit.

Upstream build tested: official nightly `servo-aarch64-apple-darwin.dmg` dated **2026-11-23**
(servo/servo-nightly-builds, SHA-256 `c4049d1f…54e6c1`, verified), driven over WebDriver by
`tests/upstream/servoshell_check.py`. Raw results: `tests/upstream/results/*.json`.

## Method

For each Tern compatibility issue: (1) is it implemented upstream behind a preference, (2) fixed
upstream, (3) being addressed by an open PR/issue, (4) reproduced or not on the upstream nightly,
then (5) backport where practical, (6) Tern's own fix only where upstream has nothing.

## Findings per issue

| Issue | Upstream status | Nightly 2026-11-23 | Tern action |
|---|---|---|---|
| `crypto.subtle`, WebGL missing | Compiled in by `default_web_features` (servoshell builds with it) | present | **Fixed by configuration**: Tern now enables `subtlecrypto`, `webgl`, `brotli-compression-stream` (it built without them) |
| IndexedDB, IntersectionObserver, FontFace, permissions, storage manager, WebGL2, OffscreenCanvas, Notification, container queries | Implemented, **off by default** on `main` too; listed in servoshell's `EXPERIMENTAL_PREFS` (`ports/servoshell/prefs.rs`) | present only with `--enable-experimental-web-platform-features` | Enabled only after WPT before/after measurement (docs/TEST-RESULTS.md) |
| IntersectionObserver panic with iframe lacking a padding box | Fixed: `4071c84519` (servo#49407) | — | **Backported** (applied cleanly) |
| Already-expired cookies stored | Fixed: `22b793144b` (servo#49843) | — | **Backported by hand** (upstream code drifted after 0.8; the essential check ported to `cookie_storage.rs::push`) |
| Media duration notification | Fixed: `d6b4660051` (servo#49889) | — | **Backported** |
| Video row stride ignored when rendering | Fixed: `694501d2eb` (servo#49661) | — | **Backported** |
| Player factories / crucial elements check | Fixed: `7ad52bb913` (servo#50181) | — | **Backported** |
| Player/GstPlay reference cycles (memory leak) | Fixed: `85c78cb89b` (servo#49784) | — | **Deferred**: depends on a `SeekLock` type not in 0.8 and overlaps Tern's MSE/zero-copy player patches; needs a careful port with media regression runs |
| WebSocket references held by network threads (leak) | Fixed: `ddc6f9c5b9` (servo#49602) | — | **Backported** 2026-11-30 (servo-net-traits is vendored now) |
| YouTube `client error (SendRequest)` | Fixed: `552c43da1a` (servo#49981, 64 KiB HTTP/2 header list) | fixed | Tern already raised it to 256 KiB (superset) — keep Tern's |
| Directory upload (`webkitdirectory`) | Implemented after 0.8: `10f893d96f` (servo#49935) | — | Not backported yet (touches net + traits); listed in KNOWN-LIMITATIONS |
| Native file dialogs | servo#49170 (closed) → upstream uses `rfd` | — | Tern implements the same (`rfd`) in its embedder |
| **MSE** | **Not implemented upstream** (servo#22416 open; early work servo/media#458) | YouTube: "Your browser can't play this video" | Tern's own implementation (ahead of upstream) |
| YouTube playback | servo#49396 open ("works intermittently", bot-detection suspected) | cannot play (no MSE) | Tern plays; stall at ~20 s root-caused to YouTube stream protection (see COMPATIBILITY.md) |
| **Content-process sandbox on Apple Silicon** | gaol sandbox compiled out on ARM; `--sandbox` panics | **panics**: "Sandboxing is not supported on … ARM" | Tern's own Seatbelt sandbox (`crates/tern-sandbox`) |
| HTTP authentication prompt | Embedder responsibility (`request_authentication`) | n/a | Not implemented in Tern yet (KNOWN-LIMITATIONS) |
| Network errors reported as "CORS check failed" | Same code on `main` | — | **Tern fix** in `http_loader.rs` (network errors are returned as-is); candidate to upstream |
| MSE `SourceBuffer.remove()` no-op | GStreamer 1.28.9 stub (not Servo) | — | **Tern fix** in `third_party/gstmse` |

## Upgrade vs. backport

Recommendation: **stay on 0.8.0 and backport selectively for now; move to the next Servo
release (0.9) as one deliberate upgrade.**

* `main` has no release after 0.8.0 yet; a git-pinned `main` would need every vendored crate
  re-based (servo, servo-script, servo-script-bindings, servo-net, servo-media-gstreamer,
  servo-media-player, servo-embedder-traits, epaint) and a full re-verification of Tern's media,
  MSE, HTTP/2, download and sandbox patches.
* The 441 commits are mostly incremental (WebGL validation, fonts/harfrust, WebCrypto updates,
  cookiestore, layout). Nothing in them fixes Tern's open P0/P1 issues except the backports above.
* The features Tern most needed (WebCrypto, WebGL, IndexedDB, IntersectionObserver…) were
  already in 0.8 and only needed enabling.

Remaining gaps (upstream and Tern): MSE upstream, sandbox on ARM upstream, HTTP auth UI, WebRTC,
Service Workers, EME, accessibility tree in the embedder.

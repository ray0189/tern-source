# Tern — notes for Claude

Rust browser on **Servo 0.8** (crates.io) with egui chrome, Brave's `adblock-rust` (Shield) and
Servo's GStreamer media backend. Read `README.md`, `docs/feasibility-audit.md`,
`docs/media-audit.md`, `docs/mse-plan.md` and `third_party/PATCHES.md` first.

## Environment
- Primary target: **macOS Apple Silicon**. Media needs `brew install gstreamer pkgconf`
  (`ffmpeg` too for the fMP4 MSE test).
- Build: `cargo build --release -p tern -p tern-media`. Servo's first build takes about 5–6 min;
  `servo-script` is now vendored (path dependency), so expect it to rebuild after `cargo clean`.
- Tests: `cargo test --workspace`. End-to-end: `TERN_TEST_SCRIPT=script.txt ./target/release/tern --profile /tmp/p`
  (commands in `crates/tern-app/src/automation.rs`: go, newtab, tab, panel, report, screenshot,
  js, download, download-dir, quit…). Scripted suites: `tests/downloads-e2e.sh`,
  `tests/multiprocess-e2e.sh` (both use `xvfb-run` on Linux without a display).
- Media corpus: `tests/make-media.sh` (synthetic, git-ignored) · benchmark `tests/media-bench.py`.
- Linux works for development: Ubuntu 24.04 + GStreamer 1.24 builds, runs under Xvfb with
  software GL, and passes all unit and E2E tests. The macOS-only media paths (VideoToolbox,
  CGL zero-copy, HDR) can only be verified on a Mac.

## Rules
- Never claim hardware acceleration or codec support without measuring it (tracer/`tern-mediabench`).
- Original branding only; no Brave or Chromium assets. Respect MPL-2.0 for files from Servo.
- Patches to Servo crates live in `third_party/` and must be documented in `PATCHES.md`.
- Keep the workspace building against GStreamer 1.24 (Linux distros); 1.28-only bindings are
  macOS-only (`crates/tern-media/Cargo.toml`). Don't add `gstreamer-mse` (needs 1.26, see
  `docs/mse-plan.md`).

## Status (2026-11-23)
Done and verified on the Mac (earlier): MVP, GStreamer media with telemetry, `tern-player`,
zero-copy macOS video (HEVC 4K60 112%→44% CPU), HDR PQ/HLG tone mapping.

Done and verified **on Linux only** (branch `claude/focused-clarke-ar2ewo`):
1. **Downloads** — Servo patch (`EmbedderMsg::RequestDownload` + `WebViewDelegate::request_download`,
   attachment / undisplayable type / `<a download>`; see PATCHES.md), `crates/tern-downloads`
   (cookies kept to the original origin, `.part` files, Content-Disposition naming, cancel,
   Range resume), `downloads` table in `tern-store`, Downloads drawer (Shift+Cmd+J) and a
   downloads-folder setting. `tests/downloads-e2e.sh` passes (20 checks) in both process modes.
   Since 2026-11-28 navigation downloads are one fetch (servo-net hands the body to the
   embedder, POST results and one-time URLs work); see PATCHES.md.
2. **Process isolation** — Servo `multiprocess` **on by default** (setting `multiprocess`,
   flags `--multiprocess` / `--single-process`). `tests/multiprocess-e2e.sh` kills a content
   process: browser and other tab survive, the tab shows the crash screen, reload recovers.
   Media telemetry crosses processes (`tern_media::relay`). Engine teardown is bounded to 5 s
   (Servo hangs on exit after a content process died). `--sandbox` is experimental: content
   processes did not start under gaol in the Linux container.
   **Trade-off:** GL zero-copy video is only enabled with `--single-process`, because Servo
   serialises the embedder's raw CGL handle into content processes. In multiprocess mode
   video uses Servo's shared-memory path (≈112% CPU for HEVC 4K60 when last measured).
3. **MSE, backend layer** — `crates/tern-mse` (spec-shaped API over `libgstmse`, 10 tests
   appending real WebM/fMP4 and decoding to EOS) plus fixes for upstream GStreamer MSE gaps.
   **Not exposed to pages yet.** `docs/mse-plan.md` has the findings and the DOM plan.

## On the Mac: verify before release (in this order)
1. `brew install gstreamer pkgconf ffmpeg meson ninja`; for the app bundle run
   `third_party/gstmse/build.sh`, `third_party/ffmpeg-lgpl/build.sh` and `build-gst-libav.sh` (LGPL FFmpeg); then `cargo build --release -p tern -p tern-media`
   and `cargo test --workspace` (tern-mse links `gstreamer-mse-1.0` via pkg-config).
2. `tests/downloads-e2e.sh` and `tests/multiprocess-e2e.sh` (both should print 0 failures).
   Try `tests/multiprocess-e2e.sh target/release/tern --sandbox` (macOS Seatbelt profile;
   likely to block GStreamer plugin/font paths).
3. **Zero-copy**, single process: `./target/release/tern --single-process` + the HEVC 4K60
   clip from `tests/make-media.sh`. Expect `GLMemory` in the Media drawer and ~44% CPU. Then
   the same in default multiprocess mode: confirm it plays (shared-memory path), measure CPU,
   and check that nothing crashes in the content process. **Decide the macOS default** from
   these numbers (one line: `multiprocess: true` in `tern-store` `Settings::default`). Real
   cross-process zero-copy needs IOSurface sharing between processes, not attempted.
4. **HDR**, single process: `screenshot` + `python3 -I tests/ppm-patches.py` should reproduce
   10/100/203/400/1000 nits → PQ 64/188/229/245/255, HLG 63/187/230/244/255.
5. Downloads UI on macOS: "Show in folder" uses `open -R`, "Open" uses `open`, default
   folder `~/Downloads`.

## Multiprocess 4K video (2026-11-23, Mac session)
Fixed frame rate: 4K60 HEVC in multiprocess now 61 fps / 0-2 late (was 45-48 / ~450 late) via a GPU
convert + download path in content processes; HDR correct in multiprocess too. CPU is still
~110-140% total due to shared-memory copies; next step is cross-process IOSurface sharing.

## Remaining work, in order
1. **MSE DOM layer** (`docs/mse-plan.md` §Next): WebIDL in vendored `servo-script-bindings`,
   DOM objects, MediaSource object URLs, `HTMLMediaElement` attach, `mse://` in the GStreamer
   player. Behind pref `dom_mediasource_enabled` until dash.js/Shaka streams play.
2. **Release** (Mac only): `.app` bundle with GStreamer bundled (LGPL-only FFmpeg, no `ugly`),
   `tern-player` inside the bundle, codesign + notarise, signed DMG, install to /Applications.
   Not attempted on Linux.
3. Downloads polish (blob: done 2026-11-25, single fetch + folder upload 2026-11-28):
   "Save link as".
Windows port is deferred.

## Core engine audit (2026-11-24) — read before engine work

Release freeze: no DMG, installer, tag, release or version bump without the user's explicit
approval. (v0.2.0 final was approved and published 2026-12-01 with the LGPL FFmpeg; v0.2.0-alpha.3 was approved and published 2026-11-25, shipped with the GPL FFmpeg as-is
by the user's choice; C20 still open.) `dist/Tern.app` may be built only to run tests (it bundles the patched libgstmse).

Docs: `docs/CORE-AUDIT.md` (findings P0–P3), `UPSTREAM-AUDIT.md`, `SECURITY-AUDIT.md`,
`TEST-RESULTS.md`, `COMPATIBILITY.md`, `PERFORMANCE-BASELINE.md`, `KNOWN-LIMITATIONS.md`.
Check upstream Servo (main, PRs, issues, servoshell EXPERIMENTAL_PREFS) before fixing anything.

Test suites (all drive the real executable):
- `cargo test --release --workspace`
- `python3 tests/e2e/core.py [--sandbox]` — 54 core-browser cases (needs `./wpt serve` for the WebSocket case)
- `tests/wpt/run-all.sh LABEL [BINARY]` + `tests/wpt/compare.py A B` — WPT (WPT checkout at ~/Documents/wpt,
  `./wpt serve --config tests/wpt/wpt-config.json --no-h2`, reporter `tests/wpt/testharnessreport.js`)
- `python3 tests/sites/run.py [--sandbox] [--set core|extended|all]` — 17 core + 18 extended real sites, Shield on/off
- `python3 tests/sites/interact.py` — 7 interactive real-site flows (typing, Enter, SPA clicks)
- `python3 tests/mse/run.py`, `python3 tests/sandbox/media_check.py` — bundle-only media checks
- `python3 tests/perf/measure.py`, `tests/upstream/servoshell_check.py` (upstream nightly via WebDriver)

Diagnostics: `TERN_NET_DEBUG=1` (network log, no query strings/bodies), `TERN_CONSOLE=1`,
`TERN_PREFS=name=value,...` (engine pref override), `TERN_USER_SCRIPT=file.js` (debug only: runs
the script at document start in every page, e.g. an error tracer), automation commands `waitfor`,
`click`, `eval`, `auth <user> <pass>|cancel`.
Development builds (`target/release/tern`) re-execute themselves once with `DYLD_LIBRARY_PATH`
pointing at `third_party/gstmse/build`, so they use the patched MSE library like the bundle (they warn
if `third_party/gstmse/build.sh` has not been run). Compatibility results from either binary are comparable.
If `cargo` is not on PATH (the rustup proxies in ~/.cargo/bin were missing on 2026-11-25), use
`export PATH=~/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$PATH`.

## Continuous functional development (2026-11-25)
Done and pushed: CSS masking (7e277af); Cache Storage API, CSS-animation `getAnimations()`,
HTTP auth sheet (218184c); GPU frame sharing merged with IPC hardening (8afccfc); WebGL shutdown
panic fixed (910e961); colour picker. Permission prompts deferred: only `StorageManager.persist()`
prompts with current prefs (geolocation/notifications are off, no macOS backend). Details per patch in `third_party/PATCHES.md`.
Added 2026-11-25 (later): Clear browsing data (history, cookies+site data, cache), bookmarks bar
(Settings / Cmd+Shift+B), find in page (Cmd+F, Cmd+G, Shift+Cmd+G), Range rects over text.
PENDING MANUAL CHECK (screen capture unavailable, Mac locked): colour popover, bookmarks bar,
find bar, clear-data sheet — look, positions, keyboard focus.
Next, in order: remaining UI controls and settings; permission
prompts (currently always deny); downloads polish; accessibility tree (AccessKit); media
capability APIs; service workers. Never: site-specific hacks, disabling sandbox/CSP/CORS/certs.
Engine prefs enabled by default and their evidence: `crates/tern-app/src/engine_prefs.rs`.

## WebExtensions MV3 (2026-11-28, Linux-verified)
`crates/tern-extensions` (manifest, match patterns, permissions, storage, declarativeNetRequest, JS shim)
and `crates/tern-app/src/extensions.rs` + `ext_protocol.rs` (host: `chrome-extension://` handler,
`tern-ext://` bridge in `load_web_resource`, hidden background WebView, popup, Shield-counted DNR).
Extensions drawer: Shift+Cmd+E ("Load unpacked…", enable/disable, site access). Samples in
`tests/extensions/` (notes, blocker); e2e cases `ext.*` in `tests/e2e/core.py` (isolated profile).
Automation: `ext-install`, `ext-consent yes|no`, `ext-action`, `ext-enable/-disable/-remove`, `ext-popup-js`.
Open: page CSP `connect-src` blocks content scripts (see KNOWN-LIMITATIONS.md).

# Core engine audit

Started 2026-11-24. Workflow per finding: audit → reproduce → root cause → fix → regression test
→ verify. Severity: **P0** critical · **P1** high · **P2** medium · **P3** low.
Related: UPSTREAM-AUDIT.md, SECURITY-AUDIT.md, TEST-RESULTS.md, COMPATIBILITY.md,
KNOWN-LIMITATIONS.md, PERFORMANCE-BASELINE.md.

## Findings

| ID | Area | Finding | Sev | Root cause | Fix | Regression test | Status |
|---|---|---|---|---|---|---|---|
| C1 | Security | Content processes unsandboxed on Apple Silicon; Servo `--sandbox` panics | P0 | gaol compiled out on ARM (also on upstream nightly) | `crates/tern-sandbox` Seatbelt, fail-closed | `cargo test -p tern-sandbox` (escape probes), e2e 40/40 sandboxed, `tests/sandbox/media_check.py` (audio, 1080p60, 4K60) | **Fixed, default** |
| C2 | Web APIs | `crypto.subtle` and WebGL did not exist | P1 | Tern built Servo without `default_web_features` | Enable `subtlecrypto`, `webgl`, `brotli-compression-stream` | e2e `page.webcrypto`, `page.webgl` | Fixed |
| C3 | Web APIs | IndexedDB, IntersectionObserver (and other implemented APIs) unavailable | P1 | Preferences off by default (also upstream) | `engine_prefs.rs`; enable after WPT A/B | e2e `storage.*`, `page.intersection_observer`, `persist.*`; WPT IndexedDB / intersection-observer | Measured (TEST-RESULTS.md) |
| C4 | YouTube | YouTube player crashed its init (`TypeError("Tg")`) | P1 | Requires `window.IntersectionObserver` (C3) | C3 | real-site `youtube-watch`; console error count 36 → 0 | Fixed with C3 |
| C5 | Forms | `<input type=file>` did nothing (uploads impossible) | P1 | Embedder dropped `EmbedderControl::FilePicker` | Native open panel (`rfd`) | e2e `forms.file_upload` (multipart, filename, content) | Fixed |
| C6 | Auth/OAuth | `window.close()` ignored; sign-in popups never closed | P1 | `notify_closed` not implemented | Close the tab (Servo enforces script-closable rules) | e2e `popup.script_close`, `page.window_close_ignored_for_user_tab` | Fixed |
| C7 | Fullscreen | Fullscreen API did not change the window | P2 | `notify_fullscreen_state_changed` not implemented | Window fullscreen + hide chrome; Esc/tab switch exits | e2e `page.fullscreen_api` | Fixed |
| C8 | MSE | Pages with separate audio and video SourceBuffers hung (YouTube) | P0 | GStreamer 1.28.9 `update_ready_state_for_init_segment` returned holding `media_source_lock` | Patched `libgstmse` (`third_party/gstmse`) | `tests/media/mse2.html` (manual), bundle test | Fixed (bundle) |
| C9 | MSE | `SourceBuffer.remove()` was a no-op | P1 | GStreamer 1.28.9 stub | Implemented over track buffers | `tests/mse/run.py` (`mse.remove`) | Fixed |
| C10 | MSE | `video.buffered` empty for MediaSource | P1 | Element read the player's download ranges | Intersection of SourceBuffer ranges | real-site YouTube (`buffered=0-20`) | Fixed |
| C11 | MSE | msesrc element missing from the DMG | P0 | Plugin not in bundle allow-list | `build-app.py` adds `gstmse` | bundle MSE tests | Fixed |
| C12 | Network | Connection/DNS failures reported as "CORS check failed" | P3 | CORS check run on network-error responses | Return network errors as-is | `TERN_NET_DEBUG` evidence (YouTube DNS failures) | Fixed |
| C13 | Privacy | Private-window IndexedDB left on disk after quit | P1 | No `config_dir` → Servo uses an unmanaged temp dir | Tern-owned 0700 dir, removed at exit and on next start | e2e `private.no_data_on_disk_after_quit` | Fixed |
| C14 | Security | Browser process read renderer telemetry unbounded / via symlinks | P2 | Trusting content-process files | Size/count caps, `O_NOFOLLOW` | `relay::tests::import_rejects_oversized_files_and_symlinks` | Fixed |
| C15 | Supply chain | SQLite CVE (RUSTSEC-2026-0459), cookie advisory | P2 | Old bundled SQLite / cookie 0.18.2 | SQLite 3.54.1 patch, cookie 0.18.3 | `cargo audit`, tern-store tests | Fixed |
| C16 | Network | Expired cookies stored | P3 | Upstream bug in 0.8 | Backport servo#49843 | e2e cookie cases | Fixed |
| C17 | Media | Duration notification, stride, factory checks | P2 | Upstream bugs in 0.8 | Backports #49889, #49661, #50181 | media e2e / MSE runs | Fixed |
| C18 | Stability | IntersectionObserver panic (iframe without padding box) | P2 | Upstream bug in 0.8 | Backport #49407 | WPT intersection-observer crash count | Fixed |
| C19 | YouTube | Playback stops at ~20 s in some sessions | P1 | YouTube stream protection `ATTESTATION_PENDING` (UMP part 58 value 2): anti-abuse check fails in Servo | Not worked around (no spoofing); engine completeness work continues | real-site `youtube-watch` | Open |
| C20 | Licensing | GPL x264/x265 shipped in bundle | P1 | Homebrew FFmpeg `--enable-gpl` | LGPL decoder-only FFmpeg 9.0.2 + gst-libav built from source (`third_party/ffmpeg-lgpl`) | bundle has no x264/x265/encoders; media checks pass | Fixed for future builds (alpha.1-3 DMGs still contain GPL FFmpeg) |
| C21 | Integration | HTTP auth prompt, IME, accessibility tree, colour picker | P2 | Embedder hooks not implemented | HTTP auth sheet and IME done | e2e `auth.*` | Partly fixed (accessibility tree, colour picker open) |
| C22 | Test infra | Automation could not create user activation | — | — | `click <selector>` driver command (real input events) | e2e popup/fullscreen cases | Added |
| C23 | Performance | Animated page in a **background** tab kept the browser at 19% CPU | P1 | Embedder redrew egui on every `notify_new_frame_ready`, including hidden WebViews | Redraw only for the visible WebView (`Delegate::visible`) | `tests/perf` steady-state: 19.3% → 0.5%; e2e 40/40; tab-switch screenshot | Fixed |
| C24 | Performance | Foreground page with any running CSS animation uses ~65% CPU (Wikipedia) | P1 | Upstream: full display-list rebuild per animation frame, even for invisible animations (servo#50144, servo#49836) | Not fixed (deep layout change; upstream investigating) | perf measurement; upstream nightly 46% on the same page | Open (upstream) |
| C25 | Web APIs | Discord fails: `caches.open` unavailable | P1 | Cache Storage behind `dom_serviceworker_enabled`; `Cache` implements only `keys()` (same on upstream main) | Needs a real Cache API (match/put/add/delete + storage) | real-site `discord-login`; e2e `cache.*` | Fixed in Tern (full Cache API, persistent, origin-isolated); Discord login passes |
| C26 | Web APIs | X (Twitter) fails: `document.getAnimations is not a function` (~300 errors) | P1 | Web Animations not implemented (IDL commented out upstream too; `Animation` is a skeleton) | Needs Web Animations (Animation objects for CSS animations, `finished`, play state) | real-site `x-login`; e2e `page.css_animations_api` | Fixed: `getAnimations()` for CSS animations/transitions implemented. X login now passes, but also with the pre-fix binary: X changed its page (2026-11-25) and the harness selector was stale (`username_or_email`). X still calls `getAnimations()` in frame metrics and transitions. |
| C27 | Compatibility | Anti-abuse checks: YouTube stream attestation, Cloudflare challenge | P1 | Site anti-bot scripts reject Servo's environment | Engine completeness only; no spoofing | real-site runs (Stack Overflow passed after challenge in later runs) | Open / variable |
| C28 | DOM | iframe `load` fires before `contentDocument` is available (intermittent) | P2 | Engine race (pre-existing, both binaries) | — | WPT `encoding/unsupported-labels.window.html` 4–22 failures/run | Open |
| C29 | Stability | Intermittent WebGL-thread panic "Contexts must be destroyed explicitly" (surfman CGL) | P2 | A GL context dropped without `destroy_context` | — | reproduced deterministically (create a WebGL context, quit) | Fixed (vendored servo-webgl: release contexts at thread end) |
| C30 | Test infra | Harness races: checks evaluated on the previous page; results lost when `quit` raced an evaluation | — | — | URL-checked waits, `about:blank` between sites, wait before quit | sites/e2e harness | Fixed |

## Audit coverage

| Area | Method | Result |
|---|---|---|
| HTML/DOM/events | WPT dom/nodes, dom/events, html/* | see TEST-RESULTS.md |
| CSS / CSSOM / fonts | WPT css/cssom, css/cssom-view, css/css-font-loading | see TEST-RESULTS.md |
| JavaScript / SpiderMonkey | Test262 not run yet | pending |
| Fetch / XHR / WebSockets / streams | WPT + e2e network cases | see TEST-RESULTS.md |
| Storage (IDB, web storage, cookies, cookiestore) | WPT + e2e persistence across restart | see TEST-RESULTS.md |
| Workers | WPT workers/semantics, e2e worker | pass |
| Navigation / history | WPT html/browsers/history, e2e history | see TEST-RESULTS.md |
| Uploads / forms | e2e (urlencoded, multipart upload) | pass |
| Auth / OAuth | e2e popup open/close with real clicks | pass; HTTP auth prompt missing |
| Canvas / WebGL | e2e WebGL context | pass; conformance suite not run |
| WebRTC / devices | — | disabled (KNOWN-LIMITATIONS) |
| Accessibility | source audit | not wired (C21) |
| Sandbox / IPC | probe tests, crash-report analysis | see SECURITY-AUDIT.md |

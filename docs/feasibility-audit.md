# Tern — technical feasibility audit

_Date: 2026-11-22 · Host: Apple Silicon (arm64), macOS 27.2, 8 GB RAM · Rust 1.100.0_

## Verdict

**Feasible, and an MVP is built and running.** Servo 0.8.0 is published on crates.io with a
stable-enough embedding API (`ServoBuilder`, `WebViewBuilder`, `WebViewDelegate`). It builds
from crates.io in about 5½ minutes on this machine, because SpiderMonkey ships as a prebuilt
archive. Brave's `adblock` crate plugs into Servo's per-request hook with no engine changes.

## What was checked

| Question | Finding | Evidence |
|---|---|---|
| Can Servo be embedded without forking? | Yes. `servo = "0.8.0"` from crates.io | `crates/tern-app/Cargo.toml` |
| Build time / toolchain | Clean release build of 604 crates: 5 m 24 s (`-j 6`). No system packages needed beyond Xcode CLT. | first `cargo build --release` |
| Multiple tabs | One `OffscreenRenderingContext` shared by every `WebView`. Only the active one is shown/painted; others are `hide()`n. | `browser.rs` |
| Custom chrome around content | `OffscreenRenderingContext::render_to_parent_callback` blits the page into any rect, so the UI is drawn by egui on the same GL context. | `ui/mod.rs` |
| Request interception for blocking | `WebViewDelegate::load_web_resource` is called for **every** HTTP request, with URL, destination, main-frame flag and referrer. `intercept(..).cancel()` fails the load. | `browser.rs::filter_request` |
| Cosmetic filtering | `WebView::evaluate_javascript` injects per-site CSS and collects class/id names for generic hiding rules. | `browser.rs::apply_cosmetics` |
| Popups | `request_create_new` lets the embedder accept (build a WebView) or deny (drop the request). | popup blocker in `browser.rs` |
| Private browsing | Servo has no incognito API. Persistence follows `Opts::config_dir`; with `None`, cookies and storage stay in memory. A private window is therefore a **separate process** with no config dir plus an in-memory `Profile`. | `app.rs::start`, `tern-store` |
| Downloads | **Not available** in the Servo 0.8 embedding API (no download delegate). Added by a small Tern patch (2026-11-23): `EmbedderMsg::RequestDownload` + `WebViewDelegate::request_download`. | `third_party/PATCHES.md`, `tests/downloads-e2e.sh` |
| Process isolation | Servo `multiprocess` works with Tern: one content process per site, crash of one leaves the rest running (verified on Linux). | `tests/multiprocess-e2e.sh` |
| Session history | `notify_history_changed`, `go_back/forward`, `can_go_*` are all available. | |
| Theme for pages | `WebView::notify_theme_change` drives `prefers-color-scheme`. | |

## Licences

| Component | Licence | Notes |
|---|---|---|
| Servo + its crates | MPL-2.0 | File-level copyleft; Tern links the crates unmodified. |
| adblock-rust (Brave) | MPL-2.0 | Engine only. No Brave UI, logo, icons or assets are used. |
| egui / egui-winit / egui_glow / epaint | MIT OR Apache-2.0 | epaint is vendored with a 2-line fix (`third_party/PATCHES.md`). |
| epaint default fonts | OFL-1.1, Ubuntu Font Licence 1.0 | Bundled UI fonts. |
| rusqlite / SQLite | MIT / public domain | |
| Filter lists (EasyList, EasyPrivacy, Peter Lowe, Fanboy) | GPLv3 / CC BY-SA (dual), per maintainer | **Downloaded at runtime**, never bundled. |
| Tern's own code | MPL-2.0 | `LICENSE` |

`cargo tree` over the whole dependency graph shows only MIT, Apache-2.0, MPL-2.0, BSD-3,
Zlib, ISC, Unicode-3.0, Unlicense and CDLA-Permissive. No GPL code is linked.

## Architecture

```
tern-app (bin)   winit window · GL context · egui chrome · input routing · automation
 ├─ browser.rs   workspaces/tabs · WebView lifecycle · queued Servo delegate · shield glue
 ├─ ui/          theme · vector icon set · top bar/tabs · drawer panels · start page · dialogs
 ├─ tern-shield  adblock-rust wrapper · levels · per-site modes · stats · list catalogue · engine cache
 └─ tern-store   SQLite history/bookmarks · JSON session/settings · ephemeral profiles
```

Design choices:

* **Delegate queues, browser applies.** Servo calls the delegate from inside
  `spin_event_loop`. Callbacks only enqueue events, so there are no `RefCell` re-entrancy
  hazards.
* **No idle work.** The event loop is `WaitUntil` driven. It redraws only on input, Servo
  frames or egui animation requests. That took a static page from 22% to 0.2% CPU.
* **Heavy work off the main thread.** List downloads and engine compilation (140k rules) run
  on worker threads. The serialised engine is cached, so later launches load it in about 5 ms.
* **Lazy tabs.** Restored and moved tabs have no WebView until shown. Background tabs are
  hidden (throttled) and unloaded after a configurable idle time.

## Measured (release build, this Mac)

| Metric | Value |
|---|---|
| Shield engine load from cache (140,671 rule lines) | 4–7 ms |
| Shield engine compile from lists (worker thread) | under 1 s, off the UI thread |
| Window + engine up | 70–180 ms (warm) |
| First frame | 128–385 ms (warm) |
| Idle CPU, static page | 0.2% |
| RSS: example.com / servo.org / CNN / 3 heavy tabs | 126 MB / 282 MB / 467 MB / 562–639 MB |
| CNN homepage, Standard protection | 23 requests blocked (GPT, Prebid, Chartbeat, Permutive, IMA…) |
| Guardian homepage | 13 blocked (mostly `ophan.theguardian.com`) |

## Known limitations (engine-level, not hidden)

* `youtube.com` fails with `hyper` HTTP/2 `PROTOCOL_ERROR` (stream reset by the client
  library) inside Servo's network stack. `curl` gets HTTP/2 200 from the same URL. Needs
  upstream investigation.
* No file picker, no IME composition (CJK input) and no find-in-page. The first two need Servo
  API work or embedder plumbing; find-in-page has no Servo API yet. Downloads were added on
  2026-11-23 (`blob:` URLs not yet).
* Servo 0.8 only notices that a content process died when it next talks to it, and waits
  forever on exit for its pipelines; Tern bounds that wait to 5 s.
* Servo's web-compat is behind Chromium/Gecko. Complex web apps may render incorrectly.
* Multiprocess is on by default (2026-11-23). Sandboxing (`--sandbox`, gaol) is experimental:
  content processes did not start in the Linux test container. Zero-copy GL video is only used
  in single-process mode (the GL handle is per process).

## Windows

Every crate used is cross-platform (winit, surfman/ANGLE, egui, rusqlite). The macOS-only
pieces are the transparent title bar (`cfg(target_os = "macos")`) and the local-hour helper.
A Windows port needs ANGLE (`mozangle` feature) verification and a Windows CI runner.

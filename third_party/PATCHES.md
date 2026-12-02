# Vendored patches

## epaint 0.37.0 (MIT OR Apache-2.0)

**Problem:** egui's glyph rasteriser (`src/text/font_face.rs`) renders with
`vello_cpu::RenderContext::new` and calls `render()` without `flush()`. Servo enables
vello_cpu's `multithreading` feature; Cargo feature unification turns it on for egui too,
`RenderContext::new` then picks the multi-threaded dispatcher, and the first glyph panics with
`attempted to rasterize before flushing`.

**Fix:** call `ctx.flush()` before each `ctx.render(..)` (2 call sites). `flush()` is a no-op
for the single-threaded dispatcher. Drop this patch once upstream egui flushes (or pins
`num_threads: 0`).

## servo-media-gstreamer 0.8.0 (MPL-2.0)

**Problem:** `canPlayType` (`registry_scanner.rs`) never advertised HEVC (`hvc1.*`/`hev1.*`)
and only matched legacy VP9 strings (`vp9`, `vp9.0`), not the RFC 6381 form sites send
(`vp09.00.10.08`). Pages therefore never chose HEVC or modern VP9 streams, even though
GStreamer decodes them (verified: `vtdec_hw` on Apple M1 for both).

**Fix:** advertise `hvc1*`/`hev1*` when an H.265 decoder *and* parser are registered, and
`vp09*` when a VP9 decoder is registered. Suitable for upstreaming.

## servo-media-player 0.8.0 (MPL-2.0)

Adds `GlContext::Cgl(usize)` and `NativeDisplay::Cocoa` so an embedder can hand its macOS CGL
context to the media backend. Both variants are `#[cfg(target_os = "macos")]`: the Linux
render backend (`servo-media-gstreamer-render-unix`) matches `GlContext` exhaustively, so
unconditional variants broke the Linux build (found when building on Linux, 2026-11-22).

## servo-media-gstreamer 0.8.0 — macOS zero-copy video (`render_macos.rs`)

Servo 0.8 had GL video output only on Linux/Android; macOS forced BGRA system-memory frames.
`RenderMacOS` wraps the embedder's CGL context (`GLContext::new_wrapped`, platform CGL),
answers GStreamer's `NeedContext` with it so GStreamer's GL context joins WebRender's share
group, routes video through `glsinkbin ! glvideoflip ! appsink(GLMemory RGBA)` and hands
WebRender **texture IDs** via Servo's existing GLPlayer external-image path.
Notes: the wrapped context is never made current off the main thread (doing so crashed in
`glGetString`); `glvideoflip` corrects GL's bottom-up orientation on the GPU.
Measured (M1, in-browser): HEVC 4K60 112% -> 44% CPU, 954 -> 236 MB RSS.

### HDR tone mapping (in `render_macos.rs`)

The compositor is 8-bit sRGB, so true EDR output is not possible without WebRender changes.
Instead, one GLSL 1.50 `glshader` pass (which also does the GL->WebRender vertical flip)
converts PQ (SMPTE 2084) and HLG BT.2020 video to BT.709 sRGB with a BT.2408-style tone map
(203-nit reference white -> SDR white, shoulder up to the stream's MaxCLL). The mode is chosen
from the negotiated caps. SDR video passes through unchanged apart from the flip.
Measured on a generated PQ chart (first curve version): 10/100/203 nits -> 62/184/248 (expected
~63/187/245); before the fix the same patches showed 76/129/148 (washed out).

## servo 0.8.0, servo-embedder-traits 0.8.0, servo-script 0.8.0 (MPL-2.0): downloads

**Problem:** Servo 0.8 has no download support at all. A response with
`Content-Disposition: attachment` was rendered inline. A type Servo cannot display (PDF, ZIP,
`application/octet-stream`…) replaced the page with "Unknown content type". `<a download>` was
a `TODO`. The embedding API had no download delegate.

**Fix (smallest hook that keeps Servo's own navigation semantics):**

* `servo-embedder-traits/lib.rs`: `EmbedderMsg::RequestDownload(WebViewId, DownloadRequest)`
  plus `DownloadRequest` (URL, `download` attribute, `Content-Disposition`, MIME, length,
  referrer) and `DownloadSource` (`Attachment` / `UnsupportedType` / `DownloadAttribute`).
* `servo/webview_delegate.rs` + `servo/servo.rs`: `WebViewDelegate::request_download` (default
  no-op) and its dispatch.
* `servo-script/event_loop/script_thread.rs` (`handle_page_headers_available`,
  `tern_download_for_response`): a successful (2xx) navigation response that is an attachment,
  or whose declared type has no display path (`MimeClassifier::get_media_type` is `None` or a
  font), is sent to the embedder and then **aborted exactly like a 204/205** (Servo's existing
  `AbortLoadUrl` path), so the current document stays. Responses without `Content-Type` still
  go to sniffing.
* `servo-script/dom/html/textual/htmlanchorelement.rs` (`tern_download_hyperlink`): activating
  `<a download>` for a same-origin, `data:` or `blob:` URL sends `RequestDownload` instead of
  navigating (cross-origin links navigate and may still become downloads via the response).
  The sandboxed-downloads flag (`<iframe sandbox>` without `allow-downloads`) suppresses it.

The transfer of `<a download>` (same-origin, `data:`, `blob:`) is done by Tern
(`crates/tern-downloads`) with the page's cookies and Servo's user agent. Navigation downloads
are a single fetch since 2026-11-28 (next section).

Verified on Linux (Xvfb): `tests/downloads-e2e.sh`. PDF, `<a download>`, attachment and
cookie-protected attachment are all saved byte-exact, the page stays put, and normal navigation
still works.

## servo 0.8.0 — `gstreamer_plugin_lists/macos.rs.in`

Adds `gstdav1d` to the macOS plugin allowlist. Servo loads only allowlisted plugins from the
app bundle (`Contents/MacOS/lib`), and without dav1d AV1 cannot play on Macs that have no AV1
hardware decoder (M1/M2).

### Multiprocess video path (`render.rs` fallback + `render_macos::build_gpu_download_sink`)

Content processes cannot share WebRender's CGL context, so Servo fell back to `videoconvert`
(NV12 -> BGRA on the CPU). On macOS the fallback is now
`glupload ! glcolorconvert ! glshader(HDR tone map, no flip) ! glcolorconvert(BGRA) ! gldownload ! appsink`
in a private GStreamer GL context. Set `TERN_NO_GPU_DOWNLOAD=1` to compare against the old path.
Measured on M1, HEVC 4K60, default multiprocess mode: 45-48 fps with ~450 late frames ->
**61 fps, 0-2 late**; total RSS ~1.09 GB -> ~0.63 GB; HDR PQ chart now correct (was washed out).
Total CPU is still ~110-140% (content ~87% + main ~54% at the full 60 fps) because each 33 MB
BGRA frame is still copied into shared memory and re-uploaded. Removing that needs
cross-process IOSurface sharing (not yet possible through Servo's IPC).

## servo-net 0.8.0 (MPL-2.0) — HTTP/2 header-list limit

`connector.rs`: raise hyper's HTTP/2 `max_header_list_size` from its 16 KiB default to 256 KiB
(Chromium/Firefox level). youtube.com sends ~12.4 KiB of response headers; with HTTP/2's
32-byte per-entry overhead and cookies this exceeded 16 KiB and hyper reset the stream locally
with `PROTOCOL_ERROR` ("client error (SendRequest)"). Verified: youtube.com now loads.

## Media Source Extensions in Servo (servo-script, servo-script-bindings, servo-media-*)

- `servo-script-bindings/webidls`: `MediaSource`, `SourceBuffer`, `SourceBufferList`; `URL.createObjectURL((Blob or MediaSource))`. `Bindings.conf`: `cx` for `AddSourceBuffer`, `Buffered`.
- `servo-script/dom/media/{mediasource,sourcebuffer,sourcebufferlist}.rs`: DOM objects over `tern_mse`; GStreamer-thread events are queued on the media element task source.
- `servo-script/dom/url/url.rs`: MediaSource object URLs (a per-script-thread map, revoked by `revokeObjectURL`).
- `servo-script/.../htmlmediaelement.rs`: a MediaSource object URL attaches instead of fetching. The attach happens in `create_media_player` before anything triggers the player's lazy setup.
- `servo-media-player`: `Player::attach_media_source(id)`. `servo-media-gstreamer/player.rs`: MSE mode sets `mse://` on both gst_play and playbin3 (gst_play pushes its own URI), and treats `msesrc` as ready in `source-setup`.
- `TERN_MSE_DEBUG=1` traces the attach path.

Verified: `tests/media/mse.html` (fetch + appendBuffer of VP9/Opus WebM) reaches sourceopen, updateend with buffered 0-10 s, endOfStream, then plays (readyState 4, 600 frames).

## third_party/gstmse (GStreamer 1.28.9 MSE library, LGPL-2.1+)

Sources of `gst-plugins-bad/gst-libs/gst/mse` 1.28.9, rebuilt by `third_party/gstmse/build.sh`
into `libgstmse-1.0.0.dylib`. `packaging/macos/build-app.py` bundles it in place of Homebrew's
copy (dynamically linked, so LGPL relinking is preserved). It also bundles the `gstmse`
plugin (`msesrc`), which earlier DMGs did not ship.

- `gstmsesrc.c` `update_ready_state_for_init_segment`: upstream returned early with
  `media_source_lock` held when not every SourceBuffer had an init segment yet, which hung all
  playback with more than one SourceBuffer (separate audio and video, which is how YouTube
  works). Now it jumps to the unlock.
- `gstappendpipeline.c` `process_init_segment`: calls `call_received_init_segment` after
  releasing the append pipeline's object lock (avoids a lock-order inversion with msesrc).
- `gstsourcebuffer.c` `gst_source_buffer_remove`: upstream was a stub returning TRUE; now removes
  every coded-frame group whose decode time is in [start, end) from all track buffers and
  updates the stored size. Test: `tests/mse/run.py` (`mse.remove`).
- 2026-11-29/30 (spec coded frame removal, signed offsets, `changeType`):
  - `remove()` follows the spec's coded frame removal: frames whose presentation time is in
    the range are removed up to the next random access point after the end, and the track
    then needs a random access point before the next appended frame is kept.
  - `gst_source_buffer_{set,get}_timestamp_offset_signed`: a negative `timestampOffset`,
    applied in segments mode too (frames that would start before 0 are dropped).
  - `gst_source_buffer_change_content_type` (`SourceBuffer.changeType()`): resets the append
    parser for the new type; the next init segment's tracks continue the buffer's tracks.
  - `tern_gst_mse_features()` reports these; `crates/tern-mse` looks them up at run time
    (`ffi::extensions`), so the distribution's library still works without them. msesrc runs
    with playbin3 `parse-streams=false` so decodebin3 re-negotiates after a codec switch.
  - `build.sh` also builds a Linux `.so` (development and tests). Tests: `cargo test -p
    tern-mse` (14 pass with the patched library, including a codec switch and a WebM→MP4 switch).

## Core engine audit, 2026-11-24 (see docs/CORE-AUDIT.md, docs/UPSTREAM-AUDIT.md)

servo-net (`http_loader.rs`):
- Network errors (connection, DNS, TLS) are returned as-is from HTTP fetch instead of being run
  through the CORS check and relabelled "CORS check failed".
- `TERN_NET_DEBUG=1` diagnostics: CORS/preflight failures, network errors, and one line per
  network response (method, host, first 40 path characters, status, destination) plus body
  completion. Never logs query strings or bodies.

servo-net (`cookie_storage.rs`): backport of servo/servo#49843 (22b793144b) by hand — an
already-expired cookie is never stored.

servo-script: backport of servo/servo#49407 (4071c84519) — IntersectionObserver no longer panics
when an iframe has no padding box.

servo-media-gstreamer: backports of servo/servo#49889 (d6b4660051, duration notification),
#49661 (694501d2eb, row stride when rendering), #50181 (7ad52bb913, player factory checks).
`render.rs`: sandboxed content processes (`TERN_SANDBOX=1`) skip the GL download sink (no
window-server access) and use `render_macos::build_cpu_threaded_sink` (`videoconvert` with
`n-threads` = cores, max 8 → BGRA appsink); decode stays on VideoToolbox. 4K60 holds 61 fps.

The raw upstream diffs are kept in `third_party/upstream-backports/`.

## third_party/libsqlite3-sys (security)

libsqlite3-sys 0.36.0 with the bundled SQLite replaced by 3.54.1 (RUSTSEC-2026-0459). See
`third_party/libsqlite3-sys/TERN-PATCH.md`.

## servo-layout: CSS masking (mask-image)

Servo had no mask painting (upstream servo#41579), so `mask-image` icons (Wikipedia's Codex
icons, many design systems) rendered as solid squares of their background colour.
- Tern enables Stylo's `layout.css.masking.enabled` in every process (`engine_prefs::enable_style_features`).
- `style_ext.rs`: `mask-image` establishes a stacking context (CSS Masking 1).
- `display_list/mod.rs` `mask_clip_chain`: the first mask layer (raster or SVG image) is placed
  with `mask-size`/`mask-position` (`background.rs::mask_layer_rect`) on the border box and
  applied to the stacking context as a WebRender image-mask clip.
- `context.rs` `alpha_mask_key`: WebRender image masks read one channel, so an R8 copy of the
  image's alpha is uploaded once per source image (cache in `layout_impl.rs`).
Not yet: gradient masks, multiple layers / `mask-composite`, tiled `mask-repeat`, `mask-mode:
luminance`, `mask-clip`/`mask-origin` other than border-box. Test: `tests/render/mask.html`.

## Cache Storage API (servo-storage-traits, servo-storage, servo-script, servo-script-bindings)

Upstream 0.8 (and `main`) exposes `caches` only behind `dom_serviceworker_enabled`, and `Cache`
implements only `keys()`. Tern implements the full interface
(<https://w3c.github.io/ServiceWorker/#cache-interface>):
- `storage_traits::cache_storage`: new messages `MatchAll`, `PutAll`, `DeleteEntries`,
  `CacheNames` and the `CachedRequest` / `CachedResponse` / `CacheQuery` types.
- `servo-storage/cache_storage.rs`: per-origin caches keyed by `(ImmutableOrigin, name)`
  (origin isolation is enforced in the storage thread), request matching per the spec (fragment
  stripped, `ignoreSearch`, `ignoreMethod`, `Vary`), a 256 MiB per-origin quota, and persistence
  to `<profile>/cachestorage/default_v1/caches.postcard` (write-then-rename). Without a profile
  directory (private windows) it lives in a temporary directory removed on exit (e2e
  `private.no_data_on_disk_after_quit` checks that no cached data is left on disk).
- `servo-script`: `Cache.match/matchAll/add/addAll/put/delete/keys` (`dom/serviceworker/cache.rs`;
  `add`/`addAll` fetch, reject non-OK responses, `put` rejects 206 / `Vary: *` / non-GET) and
  `CacheStorage.match/keys` (`cachestorage.rs`).
- WebIDL: `Cache.webidl`, `CacheStorage.webidl` follow the spec; `caches` is `[SecureContext]`
  (no pref). `codegen.py` gained `rust_fn_ident` so an operation named `match` generates `r#match`.
- Tests: e2e `cache.api`, `cache.origin_isolated`, `persist.cache_after_restart`.

## Web Animations: `getAnimations()`, script animations and playback control (stylo, servo-script, bindings)

Upstream Servo (main, checked 2026-11-27) has only an `Animation` skeleton behind
`dom_web_animations_enabled`: no playback control, and script animations never reach the style
system. Tern implements them and exposes `Animation`, `AnimationEffect`, `KeyframeEffect`,
`AnimationPlaybackEvent` and `Element.animate()` **without the pref**.

**stylo 0.23.0 is vendored** (`third_party/stylo`, `[patch.crates-io]`); changes in
`servo/animation.rs` and `matching.rs`, each marked `Tern patch`:
- `ElementAnimationSet::script_animations: Vec<ScriptAnimation>`. A script animation carries a
  `KeyframesAnimation` (what an `@keyframes` rule becomes) and a `progress` set by script.
  At the element's restyle stylo resolves the keyframes against the element's style exactly like
  a CSS animation's keyframes (implicit from/to keyframes, `em`, `currentcolor`, `add` /
  `accumulate` composition), and samples them at `progress` with per-keyframe easing. Script
  animations are applied after CSS animations, in the Animations cascade level, so they win for
  the same property (composite order).
- `canceled_css_animation_names`: `Animation.cancel()` on a CSS animation adds its name;
  `maybe_start_animations` skips it, so a new stylesheet, a `display` change or another restyle
  does not restart it. The name is forgotten once `animation-name` stops listing it, so listing
  it again starts a new animation (css-animations-2).
- `Animation::play_state_override`: `pause()` / `play()` from script win over
  `animation-play-state` across later restyles.

**servo-script** (`dom/animations/`, `dom/document/animation_manager.rs`):
- `Animation` implements the timing model of web-animations-1 §4.4: start time, hold time,
  playback rate, pending playback rate, pending play/pause tasks (resolved at the next animation
  frame, `pending` / `ready`), `play`, `pause`, `cancel`, `finish`, `reverse`,
  `updatePlaybackRate`, `currentTime` / `startTime` / `playbackRate` setters, "update the
  finished state" with the finish-notification microtask, `finished` / `ready` promises,
  `finish` / `cancel` events as `AnimationPlaybackEvent` (queued and dispatched in "update
  animations and send events").
- `AnimationEffect` computes phases, active time, iteration progress, current iteration,
  directed and transformed progress (effect easing with the before flag);
  `getComputedTiming()` returns `localTime` / `progress` / `currentIteration`. The default
  timing is the `EffectTiming` defaults (upstream left `iterations` at 0).
- `KeyframeEffect`: the constructor applies the timing options and `composite`; property-indexed
  keyframes (`{opacity: [0, 1], easing: [...]}`), computed keyframe offsets, offset-order /
  range / easing validation (`TypeError`), `composite` attribute, `setKeyframes()` throws.
  Keyframes become a stylo `KeyframesAnimation` (easing and composite become
  `animation-timing-function` / `animation-composition` declarations in each keyframe).
- `AnimationManager` keeps script animations that are pending, running or in effect, runs them
  each animation frame (`update_script_animations` from `Document::update_animations_and_send_events`),
  writes their progress into stylo's set and marks the target for restyle, keeps animation
  frames coming while one runs, and returns them from `getAnimations()` after CSS transitions and
  animations.
- CSS animations reflected by `getAnimations()`: `cancel()` (sticky, see above), `pause()`,
  `play()`, `currentTime` / `startTime` getters. `finish()`, `reverse()`, `updatePlaybackRate()`
  and setting `currentTime` throw `NotSupportedError` for CSS animations and transitions;
  `pause()` / `play()` on a transition too.
- Not implemented (not exposed): replace state, `persist()`, `onremove`, `commitStyles()`,
  `CSSAnimation` / `CSSTransition` interfaces, scroll timelines and `rangeStart` / `rangeEnd`.
- Pseudo-element targets: `::before` / `::after` (options and the writable `pseudoElement`
  attribute) are animated through stylo's pseudo keys. Other valid pseudo-elements throw
  `NotSupportedError`; invalid selectors throw `SyntaxError`.
- `getComputedTiming().startTime` (web-animations-2) is always 0 (no group effects).
- stylo also puts the values of in-effect script animations into both the before-change and the
  after-change style, so changing an animated property's base value does not start a CSS
  transition (`update_transitions_for_new_style`).
- Deviations: keyframes are resolved when the animation starts or its keyframes/target change,
  not when the element's base style changes later; easing overshoot (progress outside [0, 1]) is
  clamped; finished CSS animations with `fill: forwards` still leave `getAnimations()` at the next
  restyle.
- WPT `web-animations` (Linux, Xvfb): 143 → 2925 passing subtests
  (`tests/wpt/results/web-animations-summary.md`).
- Tests: e2e `page.css_animations_api`, `anim.element_animate`, `anim.playback_control`,
  `anim.css_animation_cancel`, `anim.pseudo_and_transitions`, `anim.visual` and `anim.visual_screenshot` (screenshot pixels show
  the moved, faded and paused-mid-way boxes).

## GPU frame sharing for sandboxed video (servo-media-thread, servo-media-gstreamer, servo-media-player, servo-script, servo)

Sandboxed content processes have no GL. They decode with VideoToolbox into NV12/P010 system
memory and send the packed planes over IPC shared memory (`GLPlayerMsg::RemoteFrame`). The
browser process converts them on the GPU (`remote_present.rs`: appsrc → glupload →
glcolorconvert → HDR/flip shader, in WebRender's share group) and WebRender's external-image
`lock` hands out the newest texture. Enabled by default in multiprocess mode
(`Servo::initialize_remote_video_presentation`); `TERN_NO_REMOTE_VIDEO=1` falls back to the
CPU conversion in the content process. The sandbox profile is unchanged.

Validation in the browser process (a compromised content process is assumed):
- Each player gets a random 64-bit secret at registration (`GLPlayerMsgForward::PlayerId(id,
  secret)`); a `RemoteFrame` must carry it, so a process can only present into players it
  registered (ids alone are sequential).
- Width and height 1–8192, format `NV12` or `P010_10LE` only, colorimetry ≤ 64 chars of
  `[A-Za-z0-9:-]`, frame length exactly the packed-plane size; otherwise the frame is dropped.
- At most two queued frames per player (leaky appsrc, dropping appsink).
- Upstream (unchanged): `UnregisterPlayer`/`Lock` are not bound to the registering process.

## servo-webgl 0.8.0 (MPL-2.0) — WebGL thread shutdown panic

`WebGLThread::process` returned with contexts still in its map when WebRender held them at
`Exit` (they are only marked for deletion) or when the channel closed without `Exit`; dropping a
surfman `Context` without `destroy_context` panics ("Contexts must be destroyed explicitly"),
seen in every e2e run on 2026-11-25. Tern destroys the remaining free contexts when the loop
ends and leaks (`mem::forget`) the ones WebRender still uses. Upstream `main` has the same
code (checked 2026-11-25). Repro: create a WebGL context, then quit.

## servo-script: `<input type=color>` fires `input` and `change`

`ColorInputType::handle_color_picker_response` set the value but fired no events, so pages
never saw the user's choice. Tern fires `input` then `change` when the value changes
(<https://html.spec.whatwg.org/multipage/#input-type-change>). The embedder side (Tern) now
shows a colour popover for `EmbedderControl::ColorPicker`; it was dropped before. Test: e2e
`forms.color_picker` (driver command `color #rrggbb`).

## Range client rects over text (servo-layout, servo-script)

`Range.getClientRects()` / `getBoundingClientRect()` returned nothing for text: text nodes have
no fragments of their own (their text fragments live in the parent's fragment tree), so the
box-areas query was empty. Also the start node was never included, and a range inside one
node walked the rest of the document. Tern:
- `servo-layout/query.rs`: for a text node, collect its text fragments from the parent's
  fragments (descending only into anonymous fragments and the parent's inline boxes), one
  rect per line.
- `servo-script/dom/range/range.rs`: include the start node; a range inside one text node uses
  that node; a range inside one element uses the children between the offsets.
WPT `css/cssom-view`: 1472 → 1479 passing subtests, no regressions. Upstream `main` has the same code.
- Partially selected text (2026-11-30): a text node at a boundary point contributes only its
  selected characters. `Range::client_rects` hands the node's character range (UTF-16 offsets
  converted to scalar values) to layout through `servo-script/tern_text_range.rs` (a
  thread-local: layout runs on the script thread, and the `Layout` trait lives in the
  unvendored `layout_api`); `query.rs::text_fragment_span` walks the glyphs like selection
  painting and returns the sub-rect of each text fragment, one per line. Test: e2e
  `range.partial_text_rects`.

## Retry of failed connections; third-party cookies; WebSocket leak (servo-net, 2026-11-30)

**Connection retry** (`http_loader.rs::obtain_response`, `tern_is_retryable_connection_error`):
an idempotent request without a body (GET, HEAD, OPTIONS) whose connection fails before any
response (refused, reset, closed early) is sent again up to 3 times (50/200/450 ms backoff),
as browsers do. This was the "iframe `load` before `contentDocument`" flake: not a race, but
network-error documents (opaque origin, so `contentDocument` is null) when 158 iframes hit
one server at once and its accept backlog reset connections (`client error (SendRequest)`).
WPT `encoding/unsupported-labels.window.html`: 133–135 → 158/158 passing (three runs). A
6-connections-per-host limit in the connector fixed it too but slowed real sites (DuckDuckGo
results flow 1/4 vs 4/4; the limit size did not matter, the queueing interacted badly with
hyper's pool), so it was dropped.

**Third-party cookies** (on by default; Settings → Shield → "Block third-party cookies", per-site
"Allow third-party cookies on this site"):
- A request is third-party when its site differs from the top-level site of its client:
  `RequestClient::network_partition_key`, now also set for workers (`WorkerGlobalScopeInit::
  network_partition_key`, from the creating global) and for navigations of nested browsing
  contexts (`LoadData::tern_top_level_site`, filled by the constellation from its frame tree in
  `new_pipeline`, not by content). Top-level navigations are first-party.
- `cookie_storage.rs`: `CookieContext` (first-/third-party), `ThirdPartyPolicy` (block +
  allowed top-level sites, set by `SiteDataManager::set_third_party_cookie_policy`, not
  persisted), `push_in` / `cookies_for_url_in` / `cookies_data_for_url_in`. Third-party
  requests neither send nor store unpartitioned cookies. CHIPS: a `Partitioned` cookie (must
  be `Secure`) gets `ServoCookie::partition_key` = the top-level site and is only visible in
  that partition; replacing a cookie matches the partition too.
- Used by HTTP fetch (`set_request_cookies`, `set_cookies_from_headers` via
  `cookie_context_for`), WebSocket handshakes, and `document.cookie`
  (`GetCookieStringForUrl` / `SetCookiesForUrl` carry the document's partition key; a
  top-level document sends `None`). The Cookie Store API, embedder and WebDriver paths use the
  first-party view.
- Servo has no SameSite enforcement; blocking third-party cookies also stops cookies on
  cross-site subresource requests (CSRF exposure). Cross-site top-level navigations still send
  `SameSite=Strict` cookies (not enforced).
- Tests: `crates/tern-net-tests` (unit: blocking, CHIPS partitions, exceptions); e2e
  `cookies.third_party_*`.

**WebSocket leak**: backport of servo/servo#49602 (ddc6f9c5b9), now possible because
`servo-net-traits` is vendored: `WebSocketDomAction::Abort`, the connect attempt races
cancellation, and the network thread releases the DOM callback.

## Cache Storage clearing (servo-storage, servo-storage-traits, servo)

`CacheStorageThreadMessage::ClearForSites` and `SiteDataManager::clear_cache_storage` back
Tern's "Clear browsing data" (cookies, localStorage, sessionStorage, Cache Storage, HTTP cache).
IndexedDB is not cleared yet (Servo 0.8 cannot list IndexedDB origins).

## Downloads: `blob:` URLs and `HTMLAnchorElement.download` (servo-script, bindings, embedder-traits)

- `HTMLAnchorElement.webidl`: `download` was commented out, so `a.download = "x"` only set a JS
  expando and the common "create an anchor, set download, click()" pattern navigated to the
  file instead of saving it. Tern reflects the attribute (`make_getter!/make_setter!`).
- `blob:` downloads: the anchor's process reads the blob's bytes from the file manager at
  activation time (`GlobalScope::tern_read_blob_url`; the file manager enforces the origin) and
  sends them in `DownloadRequest::body` (shared memory). Pages that revoke the URL right after
  `click()` work. Tern writes the bytes (`tern-downloads` `transfer_body`).
- Test: e2e `downloads.blob_script_click`.

## Constructable stylesheets enabled (servo-script, bindings) and `FontFaceSet.check()`

- `document.styleSheets` / `shadowRoot.styleSheets` listed adopted (constructed) sheets; the
  spec lists only node-owned sheets. `Document`/`ShadowRoot::stylesheet_count/at` now filter
  by `StylesheetSource::Element`.
- `new CSSStyleSheet({baseURL})` parsed `baseURL` as an absolute URL; it is now resolved against
  the constructor document's base URL and an invalid one throws `NotAllowedError`
  (constructor is `[Throws]`).
- With those fixes `dom_adoptedstylesheet_enabled` is on in Tern (WPT css/cssom 3,751 → 3,795,
  0 regressions). GitHub's issue list threw `adoptedStyleSheets is undefined` without it.
- `FontFaceSet.check(font, text)` (was commented out; Excalidraw called it): true when every
  matching face is loaded, SyntaxError for an invalid font shorthand. WPT css-font-loading
  unchanged (54), no regressions.

## Text controls: synchronous `input` events, placeholder selection (servo-script)

- `input` events for typing in `<input>` / `<textarea>` were queued as a later task, so they
  fired after `keyup` (or after the next key's `beforeinput`) and several keystrokes were
  reported at once. UI Events fires `input` immediately after the DOM update. Frameworks that
  track values through `input` (React `onChange`) missed fast typing: DuckDuckGo's homepage
  submitted an empty query when Enter followed the text. `TextControlElement::fire_input_event`
  now fires synchronously from `handle_key_reaction`, after the value and placeholder state are
  updated. Event order is now keydown, keypress, beforeinput, input, keyup.
- A focused empty text control painted its placeholder as selected: the value's empty range is
  "unbounded on both ends", which the placeholder text run read as "select everything". The
  placeholder now always gets a caret at offset 0 (`text_input_widget.rs`,
  `layout_dom.rs::selection_for_text_node`).
- Tests: `tests/sites/interact.py` (7 interactive flows, real key events via the new driver
  commands `type` / `key`); 7/7 on 2026-11-25.

## Cross-origin `parent.frames[i]` / `parent.frames[name]` (servo-script, servo-constellation, servo-constellation-traits)

reCAPTCHA (servo#27820, open upstream) and other embedded widgets look up sibling frames
through a cross-origin parent. Both lookups threw `SecurityError`:
- Indexed: the child's WindowProxy only existed in the script thread that owns its document, so
  `find_window_proxy` failed elsewhere. `WindowOrDissimilarOriginWindow::
  window_proxy_for_browsing_context` now creates a dissimilar-origin proxy on demand (cloned from
  the calling Window's global, like `remote_window_proxy` does for parents).
- Named: no process knew a remote frame's target name ("TODO: We cannot yet enumerate
  cross-origin child navigable target names"). The constellation now tracks names
  (`BrowsingContext::name`, set by `ScriptToConstellationMessage::SetBrowsingContextName` from
  `WindowProxy::set_name`) and answers `GetChildBrowsingContextIdByName`. A name update is
  accepted only from the context's own pipeline or its parent's, and is capped at 4 KiB, so a
  content process cannot rename other sites' frames. Names are exposed cross-origin by spec.
- Test: e2e `frames.cross_origin_named_and_indexed` (multiprocess and single-process).

## Media Capabilities (servo-script, bindings, tern-mse)

`navigator.mediaCapabilities.decodingInfo()` (new `MediaCapabilities.webidl`,
`dom/media/mediacapabilities.rs`): `supported` = the `isTypeSupported` check with the
configuration's size/frame rate/bitrate; `powerEfficient` = VideoToolbox's
`VTIsHardwareDecodeSupported` for every codec (GStreamer's `vtdec_hw` advertises AV1/VP9 on chips
without them); `smooth` = hardware, or software up to 3840x2160@60 (measured). Invalid
configurations (no audio/video, no single codec, bad frame rate) reject with TypeError; `webrtc`
decoding and all `encodingInfo()` answers are unsupported (no encoder path). The result
dictionaries omit the spec's `configuration` echo.

## Site permissions (servo-embedder-traits, servo, servo-script)

- `EmbedderMsg::PromptPermission` / `RequestPermission` carry the requesting origin (ASCII
  serialization of the document's or worker's origin); `PermissionRequest::origin()` exposes it,
  and `PermissionRequest::is_non_blocking()` says whether the script thread is waiting. Opaque
  origins are denied in script without asking. Upstream requests carry only the WebView, so an
  embedder could not attribute a prompt to an iframe's origin.
- New `EmbedderMsg::QueryPermission` + `WebViewDelegate::query_permission`: the Permissions
  API's permission store lookup (`descriptor_permission_state` step 7) asks the embedder for a
  stored decision after the per-document cache, so `navigator.permissions.query`,
  `Notification.permission` and the request algorithms reflect "remember for this site"
  decisions and Settings resets. Synchronous (it is called from synchronous getters), answered
  from memory by the embedder, with a 2 s timeout falling back to "prompt".
- `StorageManager.persist()` and `Notification.requestPermission()` use the non-blocking
  `request_permission_to_use_async` path (upstream blocked the script thread on
  `PromptPermission` until the user answered). `navigator.permissions.request()` (testing only)
  still uses the blocking path.
- `WakeLock.request` passes its origin (Tern denies wake locks: no backend).
- The origin string is the content process's claim (script sends `EmbedderMsg` straight to the
  embedder), so Tern trusts it only when it equals the tab's top-level origin, which the browser
  tracks itself; any other origin is denied without a prompt and never reads a stored decision.
- Tests: e2e `perm.*` in `tests/e2e/core.py`; Tern side in `crates/tern-app/src/permissions.rs`.
- `Notification`: a notification without icon, image, badge or action icons was never shown
  (`show()` ran only from the resource-fetch completion path); it is now shown immediately.

## IndexedDB clearing (servo-storage, servo-storage-traits, servo, servo-script)

"Clear browsing data" now deletes IndexedDB: `IndexedDBThreadMsg::ClearAll` drops every open
database and connection, then `ClientStorageThreadMessage::ClearIndexedDB` deletes the
registry rows and directories of all IndexedDB bottles (`StorageThreads::clear_indexeddb`,
`SiteDataManager::clear_indexeddb`). A page that still holds an `IDBDatabase` gets
`InvalidStateError` from `transaction()`: `IDBTransaction::new` no longer
`.expect()`s the backend reply (that panic also happened upstream when a database vanished
under an open connection). Test: e2e `privacy.clear_site_data` (now includes IndexedDB).

## WebExtensions (MV3): no Servo patch

Extensions use only public Servo 0.8 embedder APIs; nothing under `third_party/` changed for them.
* `ProtocolRegistry` (`servo::protocol_handler`): `chrome-extension://<id>/` serves extension
  files (`crates/tern-app/src/ext_protocol.rs`); other origins only get `web_accessible_resources`.
  Extension pages get the manifest CSP with `'self'` expanded to `chrome-extension://<id>`,
  because Servo gives non-special-scheme documents an opaque origin, so `'self'` alone matches
  nothing (`tern_extensions::manifest::served_csp`).
* `UserContentManager` / `UserScript`: content scripts and the extension-page `chrome.*` shim.
  They run in whatever content process renders the page (sandboxed by default), with no extra
  privileges: every API call is a `fetch`/XHR to `tern-ext://bridge/…`.
* `WebViewDelegate::load_web_resource`: answers `tern-ext://` bridge requests in the browser
  process (token checked against the requesting WebView and the extension's granted
  permissions) and applies declarativeNetRequest before Shield. No new IPC message types.

## Service Workers (servo-net, servo-net-traits, servo-script, servo-script-traits, servo-script-bindings, servo-constellation, servo-constellation-traits, servo)

Upstream 0.8 (and `main` on 2026-11-27, which only adds a `FinishInstall` stub) has the DOM
skeleton behind `dom_serviceworker_enabled`: registration jobs that never activate, a `fetch`
event that is a plain `Event`, no interception in net, no persistence. In multiprocess mode the
manager process also exited right after starting. Tern implements the parts real sites use:

- **Net** (`servo-net/service_worker.rs`, `http_loader.rs` step 3 of HTTP fetch): *handle fetch*.
  Navigations whose URL matches a stored registration (longest scope, same origin, potentially
  trustworthy) and subresource requests of controlled clients are sent to the origin's service
  worker manager; the answer is a response, a network error, or "fallback" to the network. Net
  starts a stopped manager through the constellation (persisted registrations after a restart)
  and stamps the controlling worker into the navigation response (`Metadata::service_worker_controller`).
  Registrations with an active worker are stored in `<profile>/serviceworker/registrations.postcard`
  (write-then-rename) with their main and imported scripts (8 MiB per script). Private windows
  have no service workers (the private `HttpState` has no dispatcher; the constellation rejects
  jobs from private pipelines). Requests with a body, `WebSocket`s and the worker's own script
  fetch are never intercepted. The content-reachable `CoreResourceMsg::NetworkMediator` is ignored.
- **IPC and origin checks** (`servo-net-traits/service_worker.rs`, constellation): only the
  constellation holds `ServiceWorkerNetControl`. Each manager gets a per-origin `GenericCallback`
  created in the constellation's process, so every manager message (store/remove registration,
  claim, list clients, post a message, state update) is tagged with an origin the manager cannot
  choose, and each is checked against it (net also validates records with `is_valid_for`). Claims
  and messages only reach same-origin, non-private window clients in a secure context.
- **Manager** (`dom/serviceworker/serviceworker_manager.rs`, rewritten): job queue per scope
  (register/update/unregister), Update algorithm (script fetch with `Service-Worker: script`,
  JavaScript MIME check, `Service-Worker-Allowed` max scope, byte-for-byte comparison,
  `updateViaCache`), Install with `waitUntil`, waiting worker, Try Activate (no clients /
  `skipWaiting()`), Activate, `clients.claim()`, soft update on navigation (24 h), one script thread per
  running worker, restart from stored scripts. Workers get a constellation-built
  `WorkerGlobalScopeInit` with their own pipeline id, so their fetches are never routed as a
  document's subresources. The manager process now gets a pipeline-namespace installer, keeps its
  lifeline open and joins the manager thread (the constellation blocked in `wait()` before), and
  registers its system memory reporter.
- **Worker** (`serviceworkerglobalscope.rs`, new `fetchevent.rs`, `clients.rs`): `FetchEvent`
  (`respondWith`, `request`, `clientId`, `resultingClientId`, `handled`), `ExtendableEvent.waitUntil`
  with lifetime promises, `install`/`activate`/`fetch` handlers, `clients` (`get`, `matchAll`,
  `claim`; `openWindow` rejects), `registration`, `serviceWorker`, `skipWaiting()`, `WindowClient`
  objects, `Client.postMessage()` to a specific window, `importScripts()` from the stored scripts
  once installed. Response bodies are read in full before they are handed to net.
- **Page** (`serviceworkercontainer.rs`, `serviceworkerregistration.rs`, `globalscope.rs`,
  `script_thread.rs`): `controller` (from the navigation response or a claim, with
  `controllerchange`), `ready`, `getRegistrations()`, `startMessages()`, registration `update()`,
  `updatefound`, installing/waiting/active kept in sync with state updates. Each algorithm now has
  its own result callback (results were matched to promises in FIFO order, which broke once
  `register()` resolved asynchronously). `navigator.serviceWorker` and `ServiceWorkerContainer`
  are `[SecureContext]`.
- **Clear browsing data** ("cookies and site data") stops all managers and deletes every
  registration (`SiteDataManager::clear_service_workers`).
- WebIDL: new `FetchEvent.webidl`, `Clients.webidl`; `ServiceWorkerGlobalScope`,
  `ServiceWorkerContainer`, `ServiceWorkerRegistration`, `Client`, `Navigator` updated.
- `servo-net-traits` and `servo-script-traits` are vendored for the new types
  (`service_worker` module, `ScriptThreadMessage::{SetServiceWorkerController, MessageFromServiceWorker}`).
- Tests: e2e `sw.register`, `sw.intercept_fetch`, `sw.offline_from_cache`,
  `sw.persists_after_restart`; net unit test `service_worker::tests::scope_matching`.

## Single-fetch navigation downloads (servo-net, servo-embedder-traits, servo-script, servo)

**Problem:** a navigation that turned into a download was aborted after its headers and fetched
again by the embedder: twice the traffic, POST form results re-fetched with GET (wrong result or
405), and one-time URLs (signed links, export tokens) failed on the second fetch.

**Fix:** the download decision moved to the network layer, which runs in the browser process,
and the in-flight fetch is handed to the embedder:

* `servo-net/fetch/methods.rs` `main_fetch` (`tern_divert_download`, `tern_stream_download`):
  for a `RequestMode::Navigate` response that is 2xx (not 204/205, not HEAD) and either
  `Content-Disposition: attachment` or of a declared type Servo cannot display (same rule as
  before, previously in script), it registers a bounded body channel (64 chunks; the fetch waits
  while it is full) under the request's random `RequestId` and adds the marker header
  `x-tern-download-stream: <id>` to the response metadata. A server-sent header of that name is
  always removed first. The body is then forwarded from the done channel instead of to the
  script thread. When the embedder drops the receiver (cancel), the fetch's
  `CancellationListener` is cancelled. The response is marked `aborted` at the end, so the HTTP
  cache never serves the (unkept) body.
* `servo-net/http_loader.rs`: while a body is streamed (`CancellationListener::tern_streaming`)
  it is not also accumulated in memory. `tokio` gains the `time` feature (back-pressure sleep).
* `servo-embedder-traits/tern_download_streams.rs` (new): the in-process registry. `claim` must
  name the same WebView as the request. Unclaimed streams are dropped after 60 s, which cancels
  their fetch. `DownloadRequest::stream` carries the token.
* `servo-script` `handle_page_headers_available` / `tern_download_for_response`: a response is a
  download exactly when the marker is present. The load is aborted as before (the current page
  stays), but its `FetchController` is told to `ignore()`, so the abort does not cancel the fetch.
  Because the stream lives in the browser process, cross-site downloads keep working after the
  navigating content process exits.
* Tern: `Event::Download` claims the stream and passes it to `tern_downloads::BodyStream`.

IPC review: no new IPC message types. The only new data from a content process is the token
string in `RequestDownload`. It is used as a map key only, and a claim succeeds only for a stream
that exists and belongs to the same WebView. Tokens are v4 UUIDs known only to the process that
made the request.

Retry: a failed GET download is re-fetched (and resumed with `Range`) as before. A failed POST
download is not repeated: it fails with "submit the form on the page again".

Tests: e2e `downloads.post_result`, `downloads.one_time_url`, `downloads.cross_site`,
`downloads.single_fetch` (the server saw one POST, no GET, one request per one-time URL);
`tern-downloads` unit tests for streams (complete, cut off, short, cancel, POST retry);
`tests/downloads-e2e.sh` in both process modes.

## Directory upload: `<input type=file webkitdirectory>` (backport of servo#49935 + Tern)

* servo#49935 (upstream, merged 2026-11-16), backported as-is: `SelectedFile::relative_path`;
  `FileManagerStore::create_entries` expands a selected directory into its regular files
  (`walkdir`, symbolic links not followed, unreadable entries skipped);
  `File::new_from_selected` sets `webkitRelativePath` (`<dir>/<sub>/<file>`, `/` separators).
* Tern (upstream does this in servo#49952, not backported): the `webkitdirectory` IDL attribute
  on `HTMLInputElement` (reflected by hand, there is no static atom),
  `FilePickerRequest::select_directories` (serde default false), and
  `FilePicker::select_directories()` in the embedding API. Picked directories keep all their
  files even without `multiple`.
* `webkitdirectory` and `File.webkitRelativePath` are exposed **without**
  `dom_entries_api_enabled`. That pref also enables the `FileSystem*Entry` interfaces and
  `DataTransferItem.webkitGetAsEntry`, which have not been measured, so they stay off.
* Tern: `pick_files` opens a folder picker (`rfd` `pick_folder(s)`); accept filters do not
  apply. `TERN_TEST_FOLDER_PICKER` supplies the folder in automated runs.
* Test: e2e `forms.folder_upload` (3 files with relative paths and sizes, no FileSystemEntry),
  `forms.folder_upload_submits` (multipart body carries all three files).

## Fonts on macOS (servo-fonts, 2026-11-30)

`third_party/servo-fonts` is servo-fonts 0.8.0 with:
- `platform/macos/font.rs` `webrender_font_instance_flags`: start from WebRender's macOS
  default flags, `SUBPIXEL_POSITION | FONT_SMOOTHING` (as Safari and Chrome render). Upstream
  started from no flags, so glyphs were snapped to whole pixels (uneven letter and word
  spacing, visible on every page) and drawn without smoothing (thin text). Color fonts drop
  smoothing. Upstream enabled `SUBPIXEL_POSITION` only on Windows (servo#33045).
- `platform/macos/font_list.rs`: `system-ui` resolves to `.AppleSystemUIFont` (San Francisco)
  instead of Helvetica.
- `system_font_service.rs`: the family names `-apple-system` and `BlinkMacSystemFont`
  (first in most sites' system font stacks) resolve like `system-ui` on macOS.

Not changed: CSS container queries stay off (`layout_css_container_queries_enabled`): with them
on, Google's results page (70 `@container` rules) lays out worse (sidebar over the content).

## Content processes exit with the browser (tern-app)

`main.rs::exit_with_parent`: a content process polls `getppid()` once a second and exits when
it changes. Servo's content processes outlived a crashed or killed browser (73 orphans, up to
6 days old, were found after killed test runs).

## Inline SVG paint from page CSS (servo-script, 2026-11-30)

`dom/svg/svgsvgelement.rs`. Servo rasterizes an inline `<svg>` by serializing its subtree to a
data URL, so the page's stylesheets never reached it (servo#45318, open upstream):
`fill="currentColor"` and classes from external CSS painted black. GitHub's header logo, menu
chevrons and tab icons were invisible on its dark header; Reddit's logo likewise.
- `tern_inline_computed_paint`: while cloning for serialization (right after a reflow), each
  element's computed `color`, `fill`, `stroke`, `fill-opacity`, `stroke-opacity`,
  `stroke-width` (and `opacity` < 1) is written into the clone's `style` attribute, before its
  own inline style. `currentcolor` is written as the resolved color: usvg only recognizes the
  `currentColor` spelling.
- `tern_paint_signature`: the root's computed color/fill/stroke at serialization; when layout
  sees a different one (stylesheets arriving after the first layout, a class change), it
  reports no source so script serializes again (the previous image is evicted).
- Test: e2e `svg.css_color_setup` / `svg.css_color_paint` (screenshot pixels).

## CSS container queries (stylo, servo-script, servo-layout, 2026-12-01)

Upstream Servo 0.8 could not run container queries: stylo parsed `@container` only for Gecko,
the `container` shorthand was Gecko-only, `query_container_size` was `todo!()` (a panic), the
CSSOM had `unimplemented!()` for container rules, and nothing sized containers. Tern:
- stylo: `@container` parsed and the `container` shorthand enabled behind
  `layout.css.container-queries.enabled` (`rule_parser.rs`, `properties/shorthands.*`).
- `crates/tern-app/src/engine_prefs.rs`: the preference is on, and set in every content
  process too (Servo only copied it into stylo in the browser process).
- Sizing loop: `Element::tern_container_size` (packed atomic, read by
  `query_container_size` from style threads); after building the fragment tree, layout
  measures size containers (only once a page has queried one) and hands the sizes to script
  (`servo-script/tern_container_queries.rs`, thread-local); script stores them and, for each
  container whose size changed, restyles its subtree and reflows again (at most twice in a
  row), like browsers interleave style and layout. A container that has not been laid out yet
  has no size (its queries are unknown/false until the follow-up layout).
- CSSOM: `CSSContainerRule` (conditionText; `containerName`/`containerQuery` not yet).
- Effect: Google's results page (70 `@container` rules) lays out like Chrome (results column
  652px, same grid tracks). Test: e2e `css.container_queries`.

## Certificate revocation from CRLs (servo-net, 2026-12-01)

`tern_revocation.rs`, called from `CertificateVerificationOverrideVerifier::verify_server_cert`
after the platform verifier accepted the chain: the leaf's CRL distribution point is fetched
over HTTP (3 s timeout, 16 MiB cap, cached 6 h; failures cached 10 min; one fetch per URL at a
time) and rustls/webpki checks the leaf against it, including the CRL signature. Soft-fail:
only "revoked" fails; a revoked certificate cannot be overridden. Needed because macOS trust
evaluation does not download CRLs and Let's Encrypt no longer runs OCSP (revoked.badssl.com was
accepted; it now fails). An SecPolicy revocation policy on the platform verifier was tried
first and made no difference. `TERN_CRL_CHECK=0` disables it.

## Compositor-driven opacity/transform animations (stylo, servo-script, servo-layout, servo-paint, servo-paint-api; 2026-12-02)

Upstream Servo rebuilds the stacking context tree, the whole display list and the WebRender
scene on every animation frame (servo#50144, servo#49836, open): one small pulsing dot on
Wikipedia cost ~45% CPU in each of the content and browser processes, and the per-frame
multi-megabyte display-list buffers were kept dirty by macOS's allocator (Wikipedia page
process ~290 MB footprint for ~80 MB of live heap). Tern animates `opacity` and transforms
in WebRender, as other engines do:
- stylo `ElementAnimationSet::tern_compositor_mask`: whether all live CSS animations,
  transitions and script animations of an element touch only `opacity` and/or
  `transform`/`translate`/`rotate`/`scale`.
- Bindings (`servo-layout/display_list/tern_compositor.rs`): when building the stacking
  context tree, an eligible element's reference frame is recorded; when building the display
  list it is pushed with a `PropertyBinding::Binding`, and an eligible element's opacity is
  a bound opacity filter (its stacking context is kept even at opacity 1: CSS makes a running
  opacity animation a stacking context). The bindings are published to
  `servo-script/tern_compositor.rs`.
- Style hook (stylo `TElement::tern_note_style_change`, called from `accumulate_damage_for`):
  a change is compositor-only when the element is bound and every other style struct,
  custom properties, writing mode and zoom are equal and the effects/box structs differ only
  in the bound properties. Any other damaging change marks the reflow as normal.
- Fast path (`LayoutThread::handle_reflow`): if a reflow's only changes are compositor-only
  (nothing else pending, no layout), the rebuild flags are cleared and the changes queued
  (style queries flush animation styles before each frame); the rendering update computes the
  values from the fragments' repaired styles (`repair_style` still runs) and sends them with
  `PaintMessage::TernUpdateAnimatedProperties`; Paint keeps them and adds them to WebRender's
  dynamic properties, and the frame follows as for a display list.
- Elements culled for a non-invertible transform (`scale(0)`; CSS: not displayed) are
  recorded too: opacity/transform changes that keep them culled change nothing on screen and
  need neither a display list nor values (Wikipedia's dot spends most of its cycle there).
- Layout queries after compositor-only frames see current geometry: the bound reference
  frames of the stacking context tree are patched in place
  (`ScrollTree::tern_set_reference_frame_transform`); if a value cannot be computed, the tree
  is rebuilt.
- Results (bundled builds vs v0.2.0, Apple M1): Wikipedia CPU 85-89% -> 2-7%, page process
  273-330 -> 203-246 MB; a pulsing-dot test page 86% -> 50%, 325 -> 50 MB; GitHub (no
  animations) unchanged. Tests: e2e `anim.compositor_setup`, `anim.compositor_pixels`.

## SameSite cookies on cross-site navigations (`servo-net/http_loader.rs`)

- `tern_cross_site_navigation`: a document request whose initiator origin is a tuple origin
  on another site is a cross-site navigation. `set_request_cookies` drops `SameSite=Strict`
  cookies on it, and `SameSite=Lax` ones unless the method is GET/HEAD. Cookies without the
  attribute are sent (Firefox/Safari behaviour). Cross-site subresources already get no
  unpartitioned cookies (third-party cookie blocking). Tests: e2e `cookies.samesite_*`.

## Media player teardown (`servo-media-gstreamer/player.rs`, backport of servo#49784)

- Signal handlers hold weak references to the player state, so the player and its GstPlay
  are freed when the element goes away (they were kept alive by a reference cycle). Drop
  releases a pending seek lock and disposes the GstPlay on the script thread.

## Allocator: `MallocLargeCache=0` (`tern-app/src/main.rs`, `build-app.py` `LSEnvironment`)

- Servo rebuilds multi-MB display-list buffers each frame; macOS malloc's large-block cache
  kept the freed blocks (187 MB of empty "Malloc Large" in one Wikipedia process vs ~100 MB
  live). The browser sets `MallocLargeCache=0` for itself (bundle) and its content processes.
  A/B on the same build: Wikipedia page process 214-247 -> 118-139 MB, GitHub 171-176 ->
  142-144 MB, browser 201 -> 152 MB; CPU and load time unchanged. Benchmark (10 tabs):
  1426 -> 1175 MB; 1 tab 681 -> 390 MB.

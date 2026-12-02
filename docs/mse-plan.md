# Media Source Extensions (MSE) in Tern

_Status 2026-11-23. Built and tested on Linux (Ubuntu 24.04, GStreamer 1.24.2). Nothing here is
exposed to web pages yet: there is no `MediaSource` in the DOM. A half-working one would make
sites choose MSE and then fail, which is worse than none._

## What exists: `crates/tern-mse` (backend layer, tested)

A Rust API, shaped after the spec, over GStreamer's MSE library (`libgstmse-1.0` from
gst-plugins-bad: `GstMediaSource`, `GstSourceBuffer`, `msesrc`). It is played through
`playbin3` at `mse://`, the same element family Servo's `gst_play` player wraps.

* `MediaSource`: `readyState`, `duration`, `addSourceBuffer`, `removeSourceBuffer`,
  `endOfStream(error?)`, `isTypeSupported`, events `sourceopen` / `sourceended` / `sourceclose`.
* `SourceBuffer`: `appendBuffer`, `remove`, `abort`, `buffered`, `mode`, `timestampOffset`,
  `updating`, events `updatestart` / `update` / `updateend` / `error` / `abort`.
* Errors carry the DOMException name the spec requires (`MseError::dom_name`).
* All events go to one callback (from GStreamer threads). The DOM layer queues a task per event.
* Bound by hand (`src/ffi.rs`), because `gstreamer-mse` 0.25 needs GStreamer >= 1.26 and,
  through feature unification, would raise the whole workspace's requirement above what Linux
  distributions ship. The C API is the same from 1.24 (marked unstable there) to 1.28.

Tests (`cargo test -p tern-mse`, 10 tests, all passing, serial and parallel). They encode real
media in-process and play it through `playbin3` + `msesrc` to EOS, counting decoded frames:

| Test | Checks |
|---|---|
| WebM VP9 appended in 7.9 KB chunks | buffered 0–3 s, `endOfStream` → ended + duration 3 s, 88–90 of 90 frames decoded |
| fMP4 H.264 (DASH-style, ffmpeg/libx264) | 58–60 of 60 frames; skipped if ffmpeg is missing |
| Separate audio (Opus) + video (VP9) buffers | both buffered, plays to EOS |
| Sequence mode | two appends of a 2 s clip → one 0–4 s range |
| Event order | `updatestart` → `update` → `updateend`; `buffered` complete at `updateend`; append while updating → `InvalidStateError` |
| Garbage data | `error` before `updateend`, no `update`, stream ended (decode error) |
| Errors | closed source → `InvalidStateError`; bad type → `NotSupportedError`; bad ranges/duration → `TypeError` |
| `isTypeSupported` | container + codec matrix (see below) |

## Upstream GStreamer MSE gaps found (1.24.2 tested; 1.28 source checked, same code)

`gstsourcebuffer.c` / `gstmediasource.c` are effectively identical in 1.24 and 1.28 (diff:
`G_PARAM_STATIC_STRINGS` and a `G_DISABLE_CHECKS` guard), so these apply to the Mac's 1.28 too.

| Gap | Effect | What Tern does |
|---|---|---|
| `update`/`update-end` fire when bytes are queued, before parsing (`append_successful_unlocked`) | `buffered` read in `updateend` is empty or stale | `tern-mse` owns `updating`: emits `updatestart`, keeps updating until `buffered` settles (moved and stable 10 ms, or 300 ms with no change, e.g. init segments), then `update` + `updateend`. A heuristic, not a parser barrier. |
| `gst_media_source_is_type_supported` counts sinks with `ANY` caps (`fakesink`) | says yes to every type, e.g. `video/x-anything` | own check from the MSE byte-stream registry: container demuxer/parser + decoder per codec, WebM codec set enforced; also applied in `addSourceBuffer` |
| `endOfStream()` keeps the stored duration (often one frame, 0.033 s) | wrong `duration` after end of stream | sets duration to the largest buffered end before calling upstream |
| Unknown duration in an init segment becomes 0, not +Infinity | (internal) | not visible after the fix above; noted for upstream |
| `gst_source_buffer_remove` is an empty stub (returns TRUE) | `remove()` frees nothing; `buffered` does not shrink | events still follow the spec (players call `remove()` routinely); GStreamer evicts data more than 5 s behind playback when over its size limit. A test pins this so a fixed GStreamer is noticed. |
| `timestampOffset` is applied only as the coded-frame group start at an init segment | no effect in `segments` mode | `sequence` mode works and is tested; negative offsets rejected (`NotSupportedError`) because GStreamer clock times are unsigned |
| Append errors are not reported in spec order | `error`/`sourceended` arrive after upstream's early `update-end` | Tern drops upstream's early events, waits for `error`, then sends `updateend` |

Worth reporting upstream: the early `update-end`, `isTypeSupported` and `remove()`. A proper
fix for the first is to signal completion from the append pipeline's drain.

## Next: the DOM layer in Servo (not started)

All in vendored crates (document in `third_party/PATCHES.md`), behind a new pref
`dom_mediasource_enabled` (default **off**) until a real DASH player works end to end.

1. **WebIDL** (needs `servo-script-bindings` vendored, codegen runs in its `build.rs`):
   `MediaSource.webidl`, `SourceBuffer.webidl`, `SourceBufferList.webidl`, `TimeRanges` reuse,
   and the `URL.createObjectURL(MediaSource)` overload in `URL.webidl`.
2. **DOM objects** in `servo-script/dom/mediasource/`: `MediaSource`, `SourceBuffer`,
   `SourceBufferList`. Each holds the `tern_mse` object; the event callback queues tasks on the
   media element's task source (`Trusted<…>` + `task!`).
3. **Object URLs**: a per-global map from `blob:` URL to `MediaSource` (MediaSource URLs are
   not file-backed blobs), revoked with `URL.revokeObjectURL`.
4. **`HTMLMediaElement`** (`dom/html/embedded_content/htmlmediaelement.rs`): in the resource
   selection algorithm, a MediaSource URL runs "attaching to a media element" instead of a
   fetch. The `readyState`/`duration`/`seekable`/`buffered` getters read from the source.
5. **servo-media**: a way to create a player whose source is a media source. In
   `servo-media-gstreamer/player.rs` (already vendored) that means pointing `gst_play`'s
   `playbin3` at `mse://` and calling `MediaSource::attach` in `source-setup` instead of using
   `servosrc`. In multiprocess mode the player lives in the content process, the same process
   as script, so no IPC is needed for appends.
6. **Tests**: the WPT `media-source/` directory under the automation harness, then real
   players (dash.js / Shaka reference streams), then YouTube.

Video through MSE uses the same decoders and render path as `<video src>`, so on the Mac the
VideoToolbox, zero-copy and HDR work applies unchanged (verify there).

## macOS finding (2026-11-23, M1, GStreamer 1.28.9)

9/10 tern-mse tests pass on macOS. `separate_audio_and_video_buffers_play_together` plays all
60 frames but **deadlocks during teardown**: the main thread blocks in
`gst_mse_src_change_state -> gst_mse_src_detach -> g_mutex_lock`, while `appendpipeline0:bg`
re-runs `process_init_segment -> on_received_init_segment -> gst_mse_src_emit_streams ->
g_mutex_lock` (captured with `sample(1)`). Not seen on Linux. This is an upstream lock-ordering
bug in libgstmse. Before exposing MSE to pages: stop/flush the append pipelines before setting
msesrc to READY, or report upstream with this stack. The test is `#[ignore]`d on macOS only.

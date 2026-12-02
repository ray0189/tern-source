# Tern media subsystem — audit, changes and measurements

_Date: 2026-11-22 · Apple M1, 8 GB, macOS 27.2 · GStreamer 1.28.9 (Homebrew) · Servo 0.8.0_

Everything below was **measured on this machine**. A decoder is reported as "hardware" only
when GStreamer marks it as hardware-only (`vtdec_hw`) **and** the tracer saw it emit frames.

## 1. Servo 0.8 media architecture (audit)

| Area | What Servo does | Source |
|---|---|---|
| Backend selection | `media-gstreamer` cargo feature → `servo-media-gstreamer`; otherwise a **dummy backend that plays nothing**. Tern's MVP had it off. | `servo/servo.rs` `media_platform` |
| Pipeline | `gstreamer_play::Play` = `playbin3` + `decodebin3`, `appsink` for video and audio | `servo-media-gstreamer/player.rs` |
| Decoder choice | GStreamer autoplugging by rank; Servo has no policy of its own | — |
| Plugin allowlist (macOS) | core, base, good subset, bad subset (incl. `applemedia` = VideoToolbox), `gst-libav`; **no "ugly"** | `servo/gstreamer_plugin_lists/*` |
| Video output on macOS/Windows | GL render backend is a stub (`RenderDummy`); every frame is forced to **BGRA in system memory**, copied into shared memory and uploaded to WebRender as an image | `servo-media-gstreamer/render.rs`, `script/.../media_frame_renderer.rs` |
| GL/zero-copy output | Implemented only for Linux (`render-unix`) and Android | same |
| HDR | Lost: 10-bit decode → 8-bit BGRA, no colour-space/PQ signalling to WebRender | same |
| `canPlayType` | Hand-written table. **HEVC never advertised**; VP9 only matched `vp9`/`vp9.0`, not RFC 6381 `vp09.*` | `registry_scanner.rs` |
| MSE / EME / `getVideoPlaybackQuality` | **Not implemented** (no WebIDL). MSE-based sites (YouTube, Twitch, most adaptive players) cannot play. | `script-bindings/webidls` |
| Buffering | `buffer-size` cap, optional progressive download | `player.rs` |
| Isolation | Servo `multiprocess` (Tern default since 2026-11-23): players and decoders run in the content processes; telemetry is relayed to the browser (`tern_media::relay`). The GL zero-copy path is single-process only. | — |

## 2. What Tern changed

1. **Enabled the real backend:** `servo = { features = ["media-gstreamer"] }`.
2. **`tern-media` crate:** an in-process GStreamer **tracer** that observes Servo's own pipelines
   without changing them. It records the autoplugged decoder (factory, klass, hardware flag,
   output caps and memory type), frames decoded and rendered, late frames, QoS drops, buffering
   and rebuffers, time to first frame, and errors. It feeds the **Media** drawer, automation
   reports and the benchmark.
3. **Decoder policy API** (`apply_policy`): `PreferHardware` / `SoftwareOnly` / `Default`. It
   changes ranks only, so GStreamer still falls back when a decoder rejects a stream.
4. **`canPlayType` fix** (vendored `servo-media-gstreamer`, `third_party/PATCHES.md`):
   advertise `hvc1`/`hev1` when an HEVC decoder and parser exist, and `vp09.*` when a VP9
   decoder exists. Verified in-page: `mp4/hvc1` went from "no" to "probably".
5. **`tern-player`:** a VLC-style local player in a **separate process**. It uses the zero-copy
   path (`vtdec_hw` → GL memory → `glimagesink`), shows a live stats overlay, and takes Space /
   ←→ / ↑↓ / M / S / Q. Launch it with `tern --play FILE` or by dropping a media file on the
   Tern window.
6. **`tern-mediabench`:** real-time playback benchmark with `servo` (Servo's BGRA copy path),
   `gpu` (zero-copy) and `decode` modes. `tests/make-media.sh` builds the corpus;
   `tests/media-bench.py` prints the table.
7. Two tracer crashes found and fixed with REA (`inspect_apple_ips` on the macOS crash
   report): `strlen(NULL)` when reading the name of a bin still in instance-init, and
   factory-less elements.

## 3. Codec matrix (decoders actually used)

| Codec | 1080p60 | 2160p60 | Fallback verified (`SoftwareOnly`) |
|---|---|---|---|
| H.264 | `vtdec_hw` **HW** | `vtdec_hw` **HW** | `avdec_h264` (FFmpeg) ✓ |
| HEVC 8-bit | `vtdec_hw` **HW** | `vtdec_hw` **HW** | `avdec_h265` (FFmpeg) ✓ |
| HEVC 10-bit HDR10 | — | `vtdec_hw` **HW**, output NV12 8-bit (**HDR lost**) | — |
| VP9 | `vtdec_hw` **HW** | `vtdec_hw` **HW** | `vp9dec` (libvpx) ✓ |
| AV1 | `vtdec_hw` tried, 0 frames (no AV1 block on M1) → `dav1ddec` SW | same | — |
| AAC / MP3 / Opus / Vorbis / FLAC | `avdec_aac` / `mpg123audiodec` / `opusdec` / `vorbisdec` / `flacdec` | — | — |

All 13 corpus files play **inside Tern** (page clock reaches about 6.5 s in a 7 s window,
correct dimensions up to 3840×2160).

## 4. Performance (8 s real-time playback, process CPU, 100% = one core)

| Clip | Servo's path: CPU / RSS | Zero-copy GPU path: CPU / RSS |
|---|---|---|
| H.264 1080p60 (HW) | 42% / 119 MB | 17% / 46 MB |
| H.264 2160p60 (HW) | 94% / 276 MB | 23% / 65 MB |
| HEVC 2160p60 (HW) | 94% / 628 MB | 24% / 51 MB |
| HEVC10 HDR 2160p60 (HW) | 93% / 636 MB | 22% / 51 MB |
| VP9 2160p60 (HW) | 94% / 294 MB | 14% / 41 MB |
| AV1 2160p60 (dav1d SW) | 155% / 443 MB | 81% / 573 MB |
| H.264 2160p60, FFmpeg SW | 140% / 404 MB | — |

Inside the full browser (Servo path, whole process): H.264 1080p60 **48%**, HEVC 4K60
**112%** / 954 MB, AV1 4K60 **172%**. All held 60 fps at the sink with 0 late frames in steady
state. `tern-player` (zero-copy) plays HEVC 4K60 at **28%** CPU / 221 MB.

**Conclusion:** decoding is not the bottleneck. **BGRA conversion plus CPU copies cost 3–6×
the CPU** and up to 12× the memory of the GPU path. That is the single largest media win
available.

## 5. Gaps and plan (not done, in priority order)

1. **Zero-copy video in the browser (macOS).** Implement a macOS render backend for
   `servo-media-gstreamer` (the Linux `render-unix` equivalent). It would share Servo's
   surfman CGL context with GStreamer (`GstGLContext` wrapping), negotiate
   `video/x-raw(memory:GLMemory)` NV12 from `vtdec_hw` through `glsinkbin`, and hand texture
   IDs to WebRender through the existing `glplayer` external-image path that
   `media_frame_renderer.rs` already supports. Expected effect, from the measurements above:
   4K60 from about 94% to about 25% CPU.
2. **HDR:** needs (1) plus P010/RGBA64 negotiation, colour-space metadata to WebRender, and
   EDR output on macOS. Until then, HDR10 content plays as 8-bit SDR.
3. **MSE** (and later EME) in Servo: required for most streaming sites. Backend layer done and
   tested on Linux (`crates/tern-mse`); DOM layer pending. See `docs/mse-plan.md`.
4. **Startup duplicate player:** Servo creates and discards a player when a script sets `src`
   on an `autoplay` element (measured: about 45–50 4K frames decoded and thrown away). Fix in
   `HTMLMediaElement` load handling.
5. **Isolation:** done (multiprocess default). To keep zero-copy in multiprocess mode, decoded
   frames must cross processes as IOSurfaces; not attempted. Measure both modes on the Mac.
6. **Windows:** `d3d11h264dec`/`d3d11vp9dec`/`d3d11av1dec` (plus `d3d12*`) exist in GStreamer.
   **Not verified**: no Windows machine was available. Run `tern-mediabench` there before
   claiming anything.
7. **`getVideoPlaybackQuality`:** expose the tracer's dropped and late counts to pages once
   Servo has the WebIDL.

## 6. Licences

| Component | Licence | Notes |
|---|---|---|
| GStreamer core / base / good / bad | LGPL-2.1+ | Dynamically loaded plugins. |
| gst-libav | LGPL-2.1+ | Wraps FFmpeg. |
| FFmpeg (Homebrew build) | **GPL**: built with x264/x265 | Fine for local development. **A distributed Tern must bundle an LGPL-only FFmpeg build** (no `--enable-gpl`). |
| dav1d | BSD-2 | |
| libvpx, libopus, libFLAC, libvorbis, mpg123 | BSD / BSD / BSD / BSD / LGPL | |
| VideoToolbox | macOS system framework | |
| H.264 / HEVC patents | Pools exist | Using the OS decoder (VideoToolbox) is the usual way to rely on the platform's licence. Prefer `vtdec_hw` over `avdec_h264/h265` in distributed builds. |
| Servo's plugin allowlist excludes "ugly" | — | Keep it that way for distribution. |

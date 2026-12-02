# Performance baseline

Machine: Apple Silicon Mac, macOS 27.2. Date: 2026-11-24. Dev builds (`target/release/tern`,
release profile), multiprocess. CPU = cumulative CPU time of the browser process and all its
child processes divided by wall time (`ps time`), so 100% = one full core. (macOS `%cpu` is a
decaying average and was found to be misleading; the first measurements were redone.)

Tool: `tests/perf/measure.py` (scenario: start page 20 s → Wikipedia article 20 s → YouTube watch
page in a new tab 30 s → close it, back to the first tab at about:blank 20 s). Raw samples:
`tests/perf/results/{baseline,new,new-sandbox}.json`. Steady-state numbers below come from
`cpu.py`-style 15 s windows after a 20 s settle.

## Startup

| Build | Window + engine ready | First frame |
|---|---|---|
| Baseline | 105–302 ms | 165–384 ms |
| New | 96–229 ms | 156–353 ms |
| New, `--sandbox` | 76–77 ms | 127–171 ms |

(Range over two runs each; cold vs warm file cache.)

## Steady-state CPU

| Situation | Before | After | Notes |
|---|---|---|---|
| Start page only | 0.0–0.9% | 0.5–0.9% | |
| Static page (example.com) | — | 1.3% | |
| **Animated page in a background tab** (Wikipedia) | **19.3%** | **0.5%** | Fixed: hidden WebViews' frames no longer wake the UI (`Delegate::visible`). The background content process was already idle (0.3%, Servo stops ticking hidden WebViews); the browser process was redrawing egui for every hidden frame. |
| Animated page in the **foreground** (Wikipedia, a tiny always-running CSS animation) | 48–67% | 65–67% | **Upstream Servo bug** servo#50144: Servo rebuilds the full display list on every animation frame, even for invisible animated elements. Upstream nightly 2026-11-23 measures 46–47% on the same page. Not fixed upstream yet. |
| YouTube watch page | 18–26% (player broken) | 39–61% | The baseline player failed during init (no IntersectionObserver), so it did no video work; the new build decodes and plays. |

## Memory (RSS, browser + content processes)

| Phase | Baseline | New | New, sandbox |
|---|---|---|---|
| Start page | 145 MB | 147–153 MB | 147–151 MB |
| Wikipedia article | 301–313 MB | 331–333 MB | 315–320 MB |
| + YouTube tab (peak) | 754–765 MB | 788–860 MB | 814–843 MB |
| After closing the YouTube tab | 200–382 MB | 345–393 MB | 166–355 MB |

Processes: 1 (start page) → 2 (one site) → 4 (two sites + media). Threads: ~31 idle, ~75 with
one page, ~145–242 with YouTube playing (GStreamer pipelines).

Recovery: memory does not return to the start-page level after closing the heavy tab while
another content process is still alive; per-process breakdown and leak hunting (including the
deferred upstream player reference-cycle fix, servo#49784) are open items.

## Media (from earlier work, unchanged by this audit)

4K60 VP9/AV1 multiprocess: **61 fps** with GPU convert + download (re-measured 2026-11-24);
zero-copy GL path in single-process mode; HDR tone mapping. Under `--sandbox`, colour conversion
runs on the CPU (no window-server/GL access). Single-threaded `videoconvert`: ~50 fps with ~450
late frames per 14 s (allowing ORC's JIT did not help and was reverted). **Multithreaded
`videoconvert` (n-threads = cores, max 8): 60–61 fps, 0–5 late frames** — the sandbox is now the
default.

CPU cost of playback (whole process tree, 100% = one core, 10 s window):

| Clip | Unsandboxed (GPU convert) | Sandboxed (CPU convert) |
|---|---|---|
| VP9 2160p60 | 112% | 173% |
| AV1 2160p60 | 223% | 259% |
| VP9 1080p60 | 48% | 82% |

Fix path for the extra CPU (and HDR tone mapping in the sandbox): share decoded frames as
IOSurfaces with the browser process and convert on the GPU there.

## Not yet measured

Speedometer, JetStream, MotionMark; GPU memory; long soak (hours, hundreds of navigations);
sleep/wake; M1 8 GB.

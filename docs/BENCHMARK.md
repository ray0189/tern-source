# Tern benchmark

Measured 2026-12-02 on Apple M1, 8 GB RAM, macOS 27.2.1, release build, default settings (Shield on, sandboxed content processes), fresh profile per run, home internet connection. Script: `tests/bench/run.py`.

## Startup

Launch to first frame: median **151 ms** (375, 151, 135 ms).

## Page load (median of 3, fresh profile, no cache)

| Site | Load event | DOMContentLoaded |
|---|---|---|
| en.wikipedia.org | 1062 ms | 393 ms |
| github.com | 1205 ms | 884 ms |
| www.google.com | 1036 ms | 791 ms |
| www.bbc.co.uk | 1218 ms | 270 ms |
| news.ycombinator.com | 1673 ms | 1503 ms |
| www.amazon.co.uk | n/a | n/a |

Network-bound: these include DNS, TLS and server time on a home connection.

## Scrolling (3 s of scrolling, 6 px per frame, 60 Hz display)

| Site | Frames | Mean frame | 95th percentile | Frames > 25 ms |
|---|---|---|---|---|
| en.wikipedia.org | 180 | 16.7 ms | 17.7 ms | 0 |
| github.com | 180 | 16.8 ms | 17.5 ms | 1 |
| www.google.com | 182 | 16.6 ms | 17.1 ms | 0 |
| www.bbc.co.uk | 180 | 16.7 ms | 19.5 ms | 0 |

## Memory

Resident memory of the browser process plus its content processes after the tabs settled (median of 5 samples). Resident size counts shared system libraries once per process, so the real footprint is lower.

| Tabs | Memory |
|---|---|
| 1 | 390 MB |
| 5 | 937 MB |
| 10 | 1175 MB |

Tabs used: en.wikipedia.org, github.com, www.google.com, www.bbc.co.uk, news.ycombinator.com, www.youtube.com, www.reddit.com, www.apple.com, developer.mozilla.org, www.npmjs.com (first N).

### Compared with v0.2.0

Memory: 1 tab 681 -> 390 MB, 5 tabs 1087 -> 937 MB, 10 tabs 1426 -> 1175 MB (compositor-driven
animations and `MallocLargeCache=0`). Page loads measured back to back against v0.2.0 on the
same connection are unchanged within noise (Wikipedia 856 vs 874 ms, GitHub 658 vs 693 ms, BBC
1446 vs 1292 ms medians). Animated pages: Wikipedia CPU 85-89% -> 2-7%.
Amazon's navigation timing is still not recorded by the script (the page loads).

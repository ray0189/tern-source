<p align="center"><img src="packaging/macos/icon-1024.png" width="128" alt="Tern icon"></p>
<h1 align="center">Tern</h1>
<p align="center"><b>Browse light. Browse private.</b><br>
A fast, private web browser written in Rust on the Servo engine. No Chromium inside.</p>
<p align="center">
  <a href="https://github.com/ray0189/tern-source/releases/latest"><b>⬇ Download for macOS (Apple Silicon)</b></a> ·
  <a href="#build--run-macos-apple-silicon">Build from source</a> ·
  <a href="site/index.html">Landing page</a>
</p>
<p align="center"><img src="docs/screenshots/v03-dark.png" width="860" alt="Tern v0.3 in dark mode on GitHub"></p>

<p align="center">
  <img alt="Licence MPL-2.0" src="https://img.shields.io/badge/licence-MPL--2.0-teal">
  <img alt="Platform" src="https://img.shields.io/badge/platform-macOS%20(Apple%20Silicon)-lightgrey">
  <img alt="Engine" src="https://img.shields.io/badge/engine-Servo%200.8-orange">
  <img alt="Release" src="https://img.shields.io/badge/release-v0.3.0-teal">
</p>

> **Status:** v0.3.0. Tern is usable as a daily browser on most sites;
> some (YouTube playback, DRM video) don't work yet. See [ROADMAP.md](ROADMAP.md) for what's
> next, including the **Windows and Linux ports**: contributions welcome.

| | | |
|---|---|---|
| **390 MB** with one tab open | **60 FPS** scrolling and CSS animations | **~150 ms** to first frame |

<table><tr>
<td><img src="docs/screenshots/v03-light.png" alt="Light theme"></td>
<td><img src="docs/screenshots/shield-dark.png" alt="Shield blocking trackers"></td>
</tr><tr>
<td align="center">Light theme: the window takes your workspace's colour</td>
<td align="center">Shield: built-in ad and tracker blocking</td>
</tr></table>

## Install

Download the DMG from **[Releases](https://github.com/ray0189/tern-source/releases)**, drag
**Tern** into Applications, then on first launch right-click → **Open** (the app is ad-hoc
signed, not notarised yet).

## Features

* **Real rendering** via Servo 0.8 (Stylo, WebRender, SpiderMonkey).
* **Shield**: native ad and tracker blocking with Brave's open-source `adblock-rust` engine.
  Standard and Aggressive levels, per-site Protected / Strict / Off, cosmetic filtering, a
  popup blocker, user filters, auto-updated lists, and a dashboard with real statistics.
* **Workspaces** with their own tabs and colour, a native start page, bookmarks, history,
  session restore, private windows (separate in-memory process), and dark and light themes.
* **Downloads**: attachments, undisplayable types and `<a download>` links are saved (with the
  page's cookies) instead of replacing the page; a Downloads drawer with progress, cancel and
  resume. Needs a small Servo patch (`third_party/PATCHES.md`).
* **Process isolation**: web content runs in separate `tern --content-process` processes
  (Servo multiprocess); a crashing page takes down only its tab.
* **Efficient**: lazy tab restore, hidden background tabs, idle-tab unloading, a cached
  filter engine (~5 ms load) and an event loop that does nothing when nothing changes.
* **Media**: Servo's GStreamer backend with VideoToolbox hardware decoding (H.264, HEVC, VP9
  verified on M1), FFmpeg/libav and dav1d software fallback, a Media drawer with live decoder
  and dropped-frame telemetry, and `tern-player`, an out-of-process zero-copy local player.
  See [docs/media-audit.md](docs/media-audit.md).

See [docs/feasibility-audit.md](docs/feasibility-audit.md) for the audit, licences,
measurements and known limitations.

## Build & run (macOS, Apple Silicon)

```bash
cargo build --release -p tern
```

```bash
./target/release/tern https://servo.org
```

Media playback needs GStreamer (`brew install gstreamer`). Options: `--private` (private
window), `--profile DIR` (custom profile directory), `--play FILE` (open in Tern Player),
`--single-process` / `--multiprocess` (process isolation; multiprocess is the default, but
zero-copy GL video currently needs `--single-process`).
Default profile: `~/Library/Application Support/Tern/Default`.

## Shortcuts

| | |
|---|---|
| Cmd+T / Cmd+W / Shift+Cmd+T | new / close / reopen tab |
| Cmd+L | focus address bar |
| Cmd+[ / Cmd+] , Cmd+R | back / forward, reload |
| Cmd+1…9, Ctrl+Tab | switch tabs |
| Cmd+D | bookmark |
| Shift+Cmd+S, Cmd+Y, Shift+Cmd+J, Cmd+, | Shield, Library, Downloads, Settings |
| Cmd+= / Cmd+- / Cmd+0 | zoom |
| Shift+Cmd+N | private window |

## Layout

| Path | |
|---|---|
| `crates/tern-app` | the browser binary: window, GL, egui chrome, Servo glue |
| `crates/tern-shield` | blocking engine wrapper, settings, statistics, list catalogue |
| `crates/tern-store` | history, bookmarks, downloads, session, settings |
| `crates/tern-downloads` | download manager: transfers, naming, cancel, resume |
| `crates/tern-mse` | Media Source Extensions backend on GStreamer's MSE library (not exposed to pages yet) |
| `crates/tern-media` | GStreamer telemetry tracer, decoder policy, `tern-player`, `tern-mediabench` |
| `third_party/` | vendored epaint, servo-media-*, servo, servo-embedder-traits, servo-script with documented fixes (`PATCHES.md`) |

## Testing

```bash
cargo test --workspace
```

Scripted end-to-end suites (Linux uses `xvfb-run` when there is no display):

```bash
tests/downloads-e2e.sh
```

```bash
tests/multiprocess-e2e.sh
```

End-to-end runs drive the real browser with a script (see `crates/tern-app/src/automation.rs`):

```bash
TERN_TEST_SCRIPT=script.txt ./target/release/tern --profile /tmp/tern-test
```

`TERN_PERF=1` prints frame and wake-up counts every 5 s.

## Contributing

Tern is a small project and help is very welcome: start with [CONTRIBUTING.md](CONTRIBUTING.md)
and the issues labelled **good first issue** or **help wanted**. Engine changes live in
`third_party/` and every patch is documented in [third_party/PATCHES.md](third_party/PATCHES.md),
with exact diffs in [third_party/patches/](third_party/patches/). Much of Tern's code is AI-assisted;
[Servo's AI policy](https://book.servo.org/policy/ai-usage.html) does not accept such code, so do not
submit it upstream.

Security issues: please see [SECURITY.md](SECURITY.md) instead of opening a public issue.

## Licence

MPL-2.0. Servo and adblock-rust are MPL-2.0; Tern uses no Brave or Chromium branding or assets.

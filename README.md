<p align="center"><img src="packaging/macos/icon-1024.png" width="128" alt="Tern icon"></p>
<h1 align="center">Tern</h1>
<p align="center"><b>Browse light. Browse private.</b><br>
A fast, private web browser written in Rust on the Servo engine. No Chromium inside.</p>
<p align="center">
  <a href="https://github.com/ray0189/tern-source/releases/latest"><b>⬇ Download for macOS (Apple Silicon)</b></a> ·
  <a href="#build--run-macos-apple-silicon">Build from source</a> ·
  <a href="site/index.html">Landing page</a>
</p>
<p align="center"><img src="docs/screenshots/shield-dark.png" width="860" alt="Tern blocking 13 trackers on the Guardian"></p>

| | | |
|---|---|---|
| **0.2%** CPU when idle | **~5 ms** to load 140k blocking rules | **130 ms** to first frame (warm) |

<table><tr>
<td><img src="docs/screenshots/settings-workspaces.png" alt="Workspaces and settings"></td>
<td><img src="docs/screenshots/media-drawer.png" alt="Media drawer"></td>
</tr><tr>
<td align="center">Workspaces, dark theme and Settings</td>
<td align="center">Hardware video decoding with live stats</td>
</tr></table>

### Install
Download the DMG from **Releases**, drag **Tern** into Applications, then on first launch right-click → **Open** (the app is ad-hoc signed, not notarised).


A lightweight, private web browser written in Rust on the **Servo** engine. No Chromium.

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

## Licence

MPL-2.0. Servo and adblock-rust are MPL-2.0; Tern uses no Brave or Chromium branding or assets.

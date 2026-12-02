# Contributing to Tern

Thanks for helping. Tern is a Rust browser on the [Servo](https://servo.org) engine.

## Getting started

1. macOS on Apple Silicon (other platforms: see the ports in [ROADMAP.md](ROADMAP.md)).
2. Install Rust (stable) and GStreamer (`brew install gstreamer`).
3. Build and run:

   ```bash
   cargo build --release -p tern
   ./target/release/tern https://example.com
   ```

   The first build compiles Servo and takes a while (tens of minutes) and ~30-80 GB of disk
   for `target/`.

## Where things are

| Path | What |
|---|---|
| `crates/tern-app` | the browser: window, UI (egui), tabs, Servo embedding, automation driver |
| `crates/tern-shield` | ad and tracker blocking |
| `crates/tern-sandbox` | content-process sandbox (macOS Seatbelt) |
| `crates/tern-store` | history, bookmarks, settings, session |
| `third_party/` | vendored Servo crates with Tern's patches, listed in `third_party/PATCHES.md` |
| `tests/` | end-to-end, real-site, WPT and benchmark suites |

## Rules of the road

- **No site-specific hacks.** Fix the engine behaviour, not one website.
- **Never weaken security:** the sandbox, certificate validation, CORS, CSP and origin
  isolation stay on. Don't bypass site protections (bot checks, DRM, stream attestation).
- **Validate new IPC** between the browser and content processes.
- **Engine patches** go in `third_party/` with a section in `PATCHES.md`; run
  `tools/make-patches.py` after. Do not send AI-assisted code to Servo
  ([policy](https://book.servo.org/policy/ai-usage.html)).
- **Measure performance changes** with `tests/bench/run.py` against the last release and
  include the numbers in your PR. Regressions are not merged.

## Tests

```bash
python3 tests/e2e/core.py        # end-to-end (local server, ~5 min)
python3 tests/sites/run.py       # real sites, shield on and off
python3 tests/bench/run.py       # startup, page load, scrolling, memory
cargo test --workspace
```

## Pull requests

Keep them focused, describe what changed and how you tested it, and add an end-to-end case
for behaviour changes. By contributing you agree your work is licensed under MPL-2.0.

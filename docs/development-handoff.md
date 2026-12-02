# Development takeover — 2026-11-23

## Repository evidence

Audited README.md, CLAUDE.md, docs/feasibility-audit.md, docs/media-audit.md,
docs/mse-plan.md, third_party/PATCHES.md, manifests, lockfile, test scripts and
the complete fetched commit history. No AGENTS.md was found in /workspace.

`git ls-remote origin` exposed these branches:

| Branch | Head | Assessment |
| --- | --- | --- |
| main | 5a4fb8e46524f1fbcb4752690371f97c9765ee26 | Includes the committed multiprocess 4K60 GPU download and HDR improvements |
| claude/focused-clarke-ar2ewo | f7b615aff94bca0c0d6ae294c108fad97939e4eb | Entirely contained in main; zero unmerged commits |

PR ref `refs/pull/1/head` points to f7b615a. A retained Git PR ref does not
establish whether its PR is open or closed. GitHub API requests were denied by
the environment network proxy; open PR titles, status, reviews and checks have
**not** been audited. Git reads work through existing platform authentication.

The owner confirmed that unfinished work is still in separate Claude cloud
environments and has not been pushed:

| Workstream | Expected branch | Action when available |
| --- | --- | --- |
| Manifest V3 extensions | claude/nifty-rubin-74l6d | Review permission boundaries, content-script isolation, worker lifecycle and tests before a focused PR |
| HTTP/2, YouTube, MSE, compatibility | claude/eager-shannon-7tfgli | Review network changes and gated MSE DOM integration; reproduce failures before modifying transport behavior |
| Security, networking, performance, essentials | Not yet known | Obtain the pushed branch and compare against main and the download response fix |

Do not recreate these workstreams while waiting. Fetch and compare ancestry and
patches when they arrive; retain 5a4fb8e and its macOS media changes. No branches
have been merged by this takeover.

## Existing completed and incomplete work

Main already contains downloads and their E2E suite, process isolation and its
crash-recovery suite, media telemetry, the MSE backend, and the GPU/HDR work.
Historical verification is recorded in CLAUDE.md and PATCHES.md; it is not a new
validation on this machine. Older media-audit sections predate the later GPU/HDR
commits and must not be read as instructions to reimplement those improvements.

MSE is not exposed to pages. Its backend still has documented heuristic append
completion, an upstream no-op remove operation, and a macOS multi-track teardown
deadlock (one test ignored on macOS). Do not enable MSE by default on the strength
of backend tests alone. There is no MV3 implementation in the fetched workspace.
HTTP/2 PROTOCOL_ERROR on YouTube remains documented, not reproduced or fixed here;
servo-net 0.8.0 comes from crates.io and enables HTTP/1 and HTTP/2. Do not disable
TLS verification or globally downgrade HTTP to mask an unexplained failure.

Downloads still need entity validators for safe resume when a resource changes,
single-fetch/POST support, blob data transfer, and a referrer-policy audit. In
particular, the anchor hook currently supplies the document URL and the download
worker forwards it across redirects. File creation/finalisation also merits an
atomic no-clobber and symlink review. These are audit findings, not completed
fixes, and should be reconciled with Claude's security branch.

## Focused fix in this branch

Malformed Content-Range metadata could complete corrupt downloads because only
the start offset was checked. A 304 response could also complete an empty file.
Validate range syntax, bounds, total and declared length before opening the partial
file, check the received extent before finalising, and reject non-success statuses.
Preserve restart-on-200 and retry-after-416 behavior. This does not implement entity
validators or solve the other download gaps listed above.

New regression tests reproduced both bugs before the fix (16 existing tests
passed, 2 new tests failed). After the fix and additional no-Content-Length
coverage: **19 download, 13 Shield and 7 store tests pass**, zero ignored or failed.
Three doc-test suites contain zero tests and do not add functional coverage.

Command: `cargo +1.100.0 test --locked -p tern-downloads -p tern-store -p tern-shield -j 4`.

## Environment and remaining validation

This instance is Debian 13 x86_64, with 5 CPUs and about 33 GiB RAM. Rust 1.100.0
was installed in /workspace/.tern-rustup and /workspace/.tern-cargo; locked
dependencies were fetched. Activate with:

```sh
export CARGO_HOME=/workspace/.tern-cargo
export RUSTUP_HOME=/workspace/.tern-rustup
export PATH="$CARGO_HOME/bin:$PATH"
cd /workspace/tern-browser
```

`cargo check --locked -p tern-mse -j 4` fails because gstreamer-mse-1.0 >=1.24
is absent. Core GStreamer is also absent. Neither sudo nor the managed
cloud-agent-packages helper is installed; apt cannot write system directories.
Full browser build, workspace tests, launch and E2E tests remain **unrun**. The
environment is ready for these three independent components, not for the browser.
Native dependencies must be provisioned through a supported environment setup.

The saved environment draft contains Rust installation/fetch and startup/test
instructions, plus api.github.com as an additional allowed domain. Review/save
and publish in environment settings; a draft save does not apply access or prove
fresh-task restoration. PR creation still requires working GitHub API access.

## macOS verification before integration

Keep Apple Silicon/macOS primary. On a Mac with `brew install gstreamer pkgconf ffmpeg`:

1. Build `cargo build --locked --release -p tern -p tern-media` and run
   `cargo test --locked --workspace`. Record ignored tests separately, including
   the documented MSE teardown case; do not call that case passing.
2. Run `tests/downloads-e2e.sh` and `tests/multiprocess-e2e.sh`, and exercise
   download failure/retry against malformed and valid range responses.
3. Recheck the committed HEVC 4K60 multiprocess path, comparing against
   `TERN_NO_GPU_DOWNLOAD=1`; record actual frame rate, late frames, CPU and memory.
   The previous M1 measurement was 61 fps with 0–2 late frames, not a result here.
4. Verify single-process GLMemory/VideoToolbox playback and PQ/HLG screenshots
   in both process modes using the existing media corpus and ppm-patches.py.
5. Check crash recovery, macOS sandbox startup and download Open/Show in folder.
   MSE/YouTube and MV3 need separate functional checks once their branches arrive.

No UI redesign, sync, packaging or release work is included. Do not merge
unverified changes into main.

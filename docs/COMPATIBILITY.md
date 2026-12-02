# Website compatibility

Real-site results come from `tests/sites/run.py` (functional checks per site, Shield on and
off). Raw data: `tests/sites/results/*.json`. Site-specific hacks are not used: every fix is an
engine or embedder change that applies to all sites.

## Site results

Run 2026-11-24, app-bundle executable, cold profile, UK network.

| Site | Functional check | Shield on | Shield off | Sandboxed (Shield on) | Notes |
|---|---|---|---|---|---|
| google-search | ≥5 result headings | PASS | PASS | PASS |  |
| wikipedia-article | >500 content links + heading | PASS | PASS | PASS |  |
| wikipedia-search | search lands on article | PASS | PASS | PASS |  |
| github-repo | file list + README rendered | PASS | PASS | PASS |  |
| hackernews | 30 stories | PASS | PASS | PASS |  |
| reddit-sub | ≥3 posts | PASS | PASS | PASS |  |
| amazon-search | ≥5 search results | PASS | PASS | PASS |  |
| youtube-watch | video readyState≥2, frames, buffered | PASS | PASS | FAIL (timing; plays when re-run, see TEST-RESULTS) | Loads and plays; stops at ~20 s in some sessions (stream attestation), C19/C27 |
| mdn-docs | heading + >50 links | PASS | PASS | PASS |  |
| stackoverflow | question + ≥5 answers | PASS | PASS | PASS |  |
| bbc-news | ≥10 headlines | PASS | PASS | PASS |  |
| gmail-signin | sign-in identifier field | PASS | PASS | PASS |  |
| chatgpt | prompt input present | PASS | PASS | PASS |  |
| discord-login | email field | FAIL | FAIL | FAIL | Cache Storage API not implemented (Servo `Cache` has only `keys()`), C25 |
| google-maps | map canvas, no unsupported-browser text | PASS | PASS | PASS |  |
| outlook-signin | sign-in control (after silent-auth redirect) | PASS | PASS | PASS |  |
| x-login | username field | FAIL | FAIL | FAIL | `document.getAnimations` missing (Web Animations not implemented), C26 |

**15 / 17 pass with Shield on and off (identical → no Shield interference). Sandboxed: 14 / 17** (the YouTube miss was a 15 s timing window; `tests/sandbox/media_check.py` and a direct run show sandboxed YouTube playing).

Earlier runs of the same suite showed 8–9 / 17 before harness fixes (checks were evaluated on the previous page, and two checks used wrong selectors); those were harness bugs, recorded in CORE-AUDIT C30.

## YouTube — root-cause analysis

Evidence collected 2026-11-24 with `TERN_NET_DEBUG=1` (network-layer request log, host + first
path segment only), `TERN_CONSOLE=1`, in-page `fetch` instrumentation and real input events
(`click` driver command).

1. **Player initialisation threw `TypeError("Tg")`** (36 console errors per load). Source:
   `ytmainappweb…/m=kevlar_base…:3371` — `if(window.IntersectionObserver)return new …;throw new
   TypeError("Tg")`. Fixed by enabling IntersectionObserver (implemented in Servo, off by
   default). After: 0 console errors.
2. **Cookie consent (UK/EU)**: a fresh profile gets "Before you continue to YouTube"
   (`tp-yt-paper-dialog`), which blocks autoplay and intercepts clicks. Normal site behaviour;
   tests click *Reject all* (the privacy-preserving choice).
3. **Playback**: after consent, the video autoplays (hardware `vtdec_hw` / `dav1ddec` for AV1,
   `opusdec`), `readyState` 4, 854×480, currentTime advances.
4. **"CORS check failed" on `GET …googlevideo.com/videoplayback`**: not a CORS problem. Those
   requests target fallback hosts that do not resolve in DNS (`dig` returns no A/AAAA record;
   curl fails identically). Servo ran the CORS check on the resulting network-error response and
   reported "CORS check failed". Fixed the reporting (network errors are returned as-is); the
   requests still fail, as they would in any browser.
5. **Stall at ~20 s in some sessions**: YouTube streams over SABR (`POST /videoplayback`, UMP
   framing). Both POST bodies complete normally (1,077,374 B and 145 B). The 145-byte reply
   decodes to UMP parts `NEXT_REQUEST_POLICY`, **`STREAM_PROTECTION_STATUS` = 2
   (attestation pending)**, `PLAYBACK_START_POLICY`, `ALLOWED_CACHED_FORMATS`,
   `FORMAT_INITIALIZATION_METADATA`. YouTube's integrity-token request
   (`POST /api/jnn/v1/GenerateIT`) returns 200 with 98 bytes, but the stream stays unattested and
   YouTube stops requesting media once the unattested allowance (~20 s) is used. With Shield
   off the behaviour is identical, so ad blocking is not the cause.

   This is YouTube's anti-abuse check not accepting Servo's environment. It is treated as an
   engine-completeness problem: Tern does not spoof, bypass or tamper with the check. Upstream
   servoshell shows the same class of failure (servo#49396) and cannot play YouTube at all on
   the 2026-11-23 nightly ("Your browser can't play this video", no MSE).

Status: P1 open. Next steps are engine work that benefits every site — the missing media
APIs (`getVideoPlaybackQuality`, `mediaCapabilities`), and re-testing after each WPT-verified
feature is enabled.


## Extended functional site set (2026-11-25)

`python3 tests/sites/run.py --set extended --shield on` — 18 more sites, each with a functional
check (search results, map tiles loaded, translation output, issue rows, login form fields...).
First run: 16/18. Both failures led to engine fixes or stale selectors:

| Site | Finding | Result |
|---|---|---|
| github-issues | `adoptedStyleSheets` undefined (pref off) → enabled with styleSheets/baseURL fixes; selector updated for the new issue list | PASS |
| linkedin-login | form renders; LinkedIn's new markup uses `input[type=email]` (selector was stale) | PASS |
| excalidraw | `document.fonts.check` missing → implemented | PASS (2 remaining errors are FontFace rejections for empty sources, same in other engines) |

Results: `tests/sites/results/extended-2026-11-25.json` (first run, before fixes).

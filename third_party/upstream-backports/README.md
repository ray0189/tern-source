# Backports from Servo

These fixes were written by Servo's developers and merged to Servo's main branch after the
0.8.0 release. Tern copied them; they are not Tern's work. `.diff` is the original change,
`.diff.tern` is the part used in Tern with its paths. Tern's full changes are in `../patches/`.

| File | Servo change | Pull request |
|---|---|---|
| `dont-store-expired-cookies-22b793144b` | net: Don't store already-expired cookies | [servo/servo#49843](https://github.com/servo/servo/pull/49843) |
| `intersection-observer-iframe-panic-4071c84519` | script: Don't panic in `IntersectionObserver` when an iframe has no padding box | [servo/servo#49407](https://github.com/servo/servo/pull/49407) |
| `media-consider-stride-694501d2eb` | media: consider stride when rendering | [servo/servo#49661](https://github.com/servo/servo/pull/49661) |
| `media-ensure-player-elements-7ad52bb913` | media: ensure player has the factories and can load crucial elements | [servo/servo#50181](https://github.com/servo/servo/pull/50181) |
| `media-break-player-cycles-85c78cb89b` | media: break cyclic references in the player and GstPlay | [servo/servo#49784](https://github.com/servo/servo/pull/49784) |
| `media-duration-notification-d6b4660051` | media: fix duration notification and re-enable windows on disk buffering | [servo/servo#49889](https://github.com/servo/servo/pull/49889) |

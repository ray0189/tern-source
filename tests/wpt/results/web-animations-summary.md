# WPT `web-animations`: before / after script animations (2026-11-28, Linux, Xvfb)

`tests/wpt/run.py --batch 40 --timeout 15 web-animations`; before = main at 05c8d8c, after = this branch.

| | Before | After |
|---|---|---|
| Subtests passing | 143 / 1709 | 2925 / 3383 |
| Files OK / ERROR / TIMEOUT | 140 / 3 / 1 | 139 / 2 / 3 |

More subtests run after the change because files no longer abort at the first `element.animate()` call.

| Directory | Before | After |
|---|---|---|
| animation-model/animation-types | 0/17 | 1604/1660 |
| animation-model/combining-effects | 0/31 | 15/31 |
| animation-model/keyframe-effects | 3/102 | 38/102 |
| animation-trigger/event-trigger-before-handlers.tentative.html | 0/1 | 0/1 |
| animation-trigger/event-trigger-once.tentative.html | 0/1 | 0/1 |
| animation-trigger/event-trigger-repeat.tentative.html | 0/1 | 0/1 |
| idlharness.window.html | 62/218 | 151/218 |
| interfaces/Animatable | 60/194 | 171/194 |
| interfaces/Animation | 5/129 | 87/149 |
| interfaces/AnimationEffect | 5/109 | 109/109 |
| interfaces/AnimationPlaybackEvent | 0/2 | 2/2 |
| interfaces/Document | 1/1 | 1/1 |
| interfaces/DocumentOrShadowRoot | 1/11 | 4/11 |
| interfaces/DocumentTimeline | 0/7 | 2/7 |
| interfaces/KeyframeEffect | 1/376 | 346/387 |
| interfaces/TimelineTrigger | 0/9 | 0/9 |
| responsive | 0/99 | 50/99 |
| timing-model/animation-effects | 0/127 | 127/127 |
| timing-model/animations | 0/181 | 175/181 |
| timing-model/time-transformations | 0/33 | 32/33 |
| timing-model/timelines | 5/60 | 11/60 |

Subtests passing before and not after: 4, all in `interfaces/Animation/animation-range-invalid.html`. They passed only because
`animate` did not exist (calling it threw the expected `TypeError`); scroll-driven `rangeStart`/`rangeEnd` are not validated.
Files whose status changed for the worse without losing passes: `onremove.html`, `persist.html`,
`update-and-send-events-replacement.html` (TIMEOUT: replace state / `remove` events not implemented), `update-and-send-events.html`
(ERROR: no `CSSAnimation` interface), `start-time-compat.html` (ERROR: start time 10 ms off the reference in software-GL Xvfb).

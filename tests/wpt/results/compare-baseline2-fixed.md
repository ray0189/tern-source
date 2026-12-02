| area | files | pass before | pass after | delta | subtests before | subtests after | crash delta |
|---|---|---|---|---|---|---|---|
| IndexedDB | 436 | 32 | 2263 | +2231 | 2508 | 3120 | +0 |
| IndexedDB/crashtests | 2 | 0 | 2 | +2 | 2 | 2 | +0 |
| WebCryptoAPI/digest | 2 | 0 | 20 | +20 | 116 | 116 | +0 |
| css/css-font-loading | 24 | 14 | 54 | +40 | 98 | 99 | +0 |
| css/cssom-view | 236 | 1472 | 1450 | -22 | 2282 | 2259 | +0 |
| encoding | 59 | 15925 | 15909 | -16 | 16081 | 16081 | +0 |
| fetch/api | 315 | 4552 | 4550 | -2 | 4844 | 4843 | +0 |
| html/semantics | 133 | 1535 | 1493 | -42 | 1702 | 1702 | +0 |
| html/webappapis | 30 | 325 | 329 | +4 | 332 | 332 | +0 |
| intersection-observer | 115 | 5 | 260 | +255 | 211 | 344 | +0 |
| intersection-observer/v2 | 44 | 0 | 31 | +31 | 49 | 82 | +0 |
| permissions | 6 | 42 | 104 | +62 | 123 | 123 | +0 |
| resize-observer | 36 | 96 | 97 | +1 | 122 | 122 | +0 |
| storage | 25 | 52 | 91 | +39 | 100 | 100 | +0 |
| webstorage | 54 | 169 | 170 | +1 | 183 | 185 | +0 |
| workers/semantics | 31 | 411 | 426 | +15 | 428 | 428 | +0 |
| **TOTAL** | 3735 | 1152734 | 1155353 | +2619 | 1161538 | 1162295 | +0 |

files OK->not OK: 25   not OK->OK: 77   subtests PASS->not PASS: 16
  FILE  OK->ERROR  IndexedDB/idbcursor-iterating-update.any.html
  FILE  OK->ERROR  IndexedDB/idbcursor-iterating-update.any.worker.html
  FILE  OK->TIMEOUT  IndexedDB/interleaved-cursors-large.any.html
  FILE  OK->TIMEOUT  IndexedDB/interleaved-cursors-large.any.worker.html
  FILE  OK->TIMEOUT  IndexedDB/interleaved-cursors-small.any.html
  FILE  OK->TIMEOUT  IndexedDB/interleaved-cursors-small.any.worker.html
  FILE  OK->TIMEOUT  IndexedDB/open-request-queue.any.html
  FILE  OK->TIMEOUT  IndexedDB/open-request-queue.any.worker.html
  FILE  OK->TIMEOUT  css/css-font-loading/font-face-reject.html
  FILE  OK->ERROR  css/css-font-loading/fontface-invalid-family.tentative.html
  FILE  OK->ERROR  css/css-font-loading/fontfacesetloadevent-constructor.html
  FILE  OK->TIMEOUT  css/cssom-view/scroll-behavior-smooth-positions.html
  FILE  OK->TIMEOUT  fetch/api/redirect/redirect-keepalive.https.any.html
  FILE  OK->TIMEOUT  html/semantics/forms/the-input-element/focus-dynamic-type-change-on-blur.html
  FILE  OK->ERROR  intersection-observer/target-in-different-window.html
  FILE  OK->TIMEOUT  intersection-observer/transformed-iframe-001-same-origin.html
  FILE  OK->TIMEOUT  intersection-observer/transformed-iframe-002-cross-origin.html
  FILE  OK->TIMEOUT  intersection-observer/transformed-iframe-002-same-origin.html
  FILE  OK->TIMEOUT  intersection-observer/transformed-iframe-003-cross-origin.html
  FILE  OK->TIMEOUT  intersection-observer/transformed-iframe-003-same-origin.html
  FILE  OK->TIMEOUT  intersection-observer/transformed-iframe-004-cross-origin.html
  FILE  OK->TIMEOUT  intersection-observer/transformed-iframe-004-same-origin.html
  FILE  OK->TIMEOUT  intersection-observer/unclipped-root.html
  FILE  OK->TIMEOUT  intersection-observer/v2/3d-transform-flattened-preserve-3d-occlusion.html
  FILE  OK->ERROR  intersection-observer/v2/3d-transform-occlusion.html
  SUB   ->FAIL  encoding/unsupported-labels.window.html :: jis_x0212-1990 is not supported by the Encoding Standard
  SUB   ->FAIL  encoding/unsupported-labels.window.html :: johab is not supported by the Encoding Standard
  SUB   ->FAIL  encoding/unsupported-labels.window.html :: x-chinese-cns is not supported by the Encoding Standard
  SUB   ->FAIL  encoding/unsupported-labels.window.html :: x-chinese-eten is not supported by the Encoding Standard
  SUB   ->FAIL  encoding/unsupported-labels.window.html :: x-cp50227 is not supported by the Encoding Standard
  SUB   ->FAIL  encoding/unsupported-labels.window.html :: x-mac-croatian is not supported by the Encoding Standard
  SUB   ->FAIL  encoding/unsupported-labels.window.html :: x-mac-farsi is not supported by the Encoding Standard
  SUB   ->FAIL  encoding/unsupported-labels.window.html :: x-mac-greek is not supported by the Encoding Standard
  SUB   ->FAIL  encoding/unsupported-labels.window.html :: x-mac-gujarati is not supported by the Encoding Standard
  SUB   ->FAIL  encoding/unsupported-labels.window.html :: x-mac-icelandic is not supported by the Encoding Standard
  SUB   ->FAIL  encoding/unsupported-labels.window.html :: x-mac-japanese is not supported by the Encoding Standard
  SUB   ->FAIL  encoding/unsupported-labels.window.html :: x-mac-romanian is not supported by the Encoding Standard
  SUB   ->FAIL  encoding/unsupported-labels.window.html :: x-mac-tibetan is not supported by the Encoding Standard
  SUB   ->FAIL  encoding/unsupported-labels.window.html :: x-mac-vt100 is not supported by the Encoding Standard
  SUB   ->FAIL  encoding/unsupported-labels.window.html :: x-vps is not supported by the Encoding Standard
  SUB   ->FAIL  encoding/unsupported-labels.window.html :: _autodetect_all is not supported by the Encoding Standard

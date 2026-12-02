#!/usr/bin/env python3
"""Core browser end-to-end tests: run real Tern against tests/e2e/server.py and assert.

Usage: tests/e2e/core.py [--binary PATH] [--sandbox] [--out results.json] [-k SUBSTRING]

Each case runs JavaScript in a real page through the TERN_TEST_SCRIPT driver and checks the
result in Python. A case that produces no result is a FAIL (never skipped silently). Cases that
need something this harness cannot provide are reported as UNSUPPORTED with the reason.
"""
import argparse, json, os, shutil, subprocess, sys, tempfile, time, urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
A = "http://127.0.0.1:8790"
B = "http://localhost:8791"
WS = "ws://localhost:8888/echo"  # WPT's websocket server (wpt serve)
TLS_UNTRUSTED = "https://localhost:8443/resources/testharness.js"  # WPT's self-signed cert


def one_line(js):
    return " ".join(l.strip() for l in js.strip().splitlines())


def async_case(name, body, timeout=15):
    """Run `body` (an async function body returning a JSON-able value) in the current page."""
    js = one_line(f"""
        window.__r = window.__r || {{}};
        (async () => {{ try {{ window.__r['{name}'] = await (async () => {{ {body} }})(); }}
        catch (e) {{ window.__r['{name}'] = 'EXC ' + e.name + ': ' + e.message; }} }})();""")
    return [
        f"js {js}",
        f"waitfor {timeout} window.__r !== undefined && ('{name}' in window.__r)",
        f"eval 'E2E\\t{name}\\t' + JSON.stringify(window.__r && ('{name}' in window.__r) ? window.__r['{name}'] : '__NO_RESULT__')",
    ]


def go(url, ready="document.readyState === 'complete'", timeout=20):
    return [f"go {url}", f"waitfor {timeout} location.href.indexOf('{url.split('#')[0]}') === 0 && {ready}"]


# (name, script steps, check(result) -> (ok, note))
CASES = []


def case(name, steps, check):
    CASES.append((name, steps, check))


eq = lambda v: (lambda r: (r == v, f"got {r!r}"))

# --- Loading, cookies, storage -------------------------------------------------------------
case("load.basic", go(A + "/") + async_case("load.basic", "return document.getElementById('h').textContent;"), eq("home"))
case("cookies.document_cookie", go(A + "/set-cookies") + go(A + "/") + async_case("cookies.document_cookie",
     "return document.cookie.split('; ').sort().join(';');"),
     eq("laxc=1;persist=1;session=1;strictc=1"))
case("cookies.httponly_sent", async_case("cookies.httponly_sent",
     "const r = await fetch('/cookies'); return (await r.json()).cookie.split('; ').sort().join(';');"),
     eq("httponly=1;laxc=1;persist=1;session=1;strictc=1"))
case("cookies.cross_site_samesite", async_case("cookies.cross_site_samesite", f"""
     const r = await fetch('{B}/cookies', {{credentials: 'include'}}); return (await r.json()).cookie;"""),
     lambda r: (r == "", f"cross-site fetch carried cookies {r!r} (other host has none set, expect empty)"))
case("storage.write", async_case("storage.write", """
     localStorage.setItem('k', 'v1'); sessionStorage.setItem('s', 'v2');
     if (!self.indexedDB) return 'local+session (no indexedDB)';
     const db = await new Promise((ok, err) => { const q = indexedDB.open('e2e', 1);
        q.onupgradeneeded = () => q.result.createObjectStore('s'); q.onsuccess = () => ok(q.result); q.onerror = () => err(q.error); });
     await new Promise((ok, err) => { const t = db.transaction('s', 'readwrite'); t.objectStore('s').put('idb-v', 'k');
        t.oncomplete = ok; t.onerror = () => err(t.error); });
     return 'local+session+idb';"""), eq("local+session+idb"))

# --- Network engine -------------------------------------------------------------------------
case("net.gzip", async_case("net.gzip", "const t = await (await fetch('/gzip')).text(); return t.length + ':' + t.slice(0, 8);"), eq("8000:gzip-ok "))
case("net.deflate", async_case("net.deflate", "const t = await (await fetch('/deflate')).text(); return t.length + ':' + t.slice(0, 11);"), eq("11000:deflate-ok "))
for code in (301, 302, 303, 307, 308):
    case(f"net.redirect_{code}", async_case(f"net.redirect_{code}", f"""
         const r = await fetch('/redirect/{code}?n=3'); return r.redirected + ' ' + new URL(r.url).pathname + ' ' + r.status;"""),
         eq("true /landed 200"))
case("net.redirect_loop_fails", async_case("net.redirect_loop_fails", "await fetch('/redirect-loop'); return 'resolved';", 30),
     lambda r: (str(r).startswith("EXC TypeError"), f"got {r!r}"))
case("net.post_303_becomes_get", async_case("net.post_303_becomes_get",
     "const r = await fetch('/redirect/303', {method: 'POST', body: 'abc'}); return await r.text();"),
     lambda r: ("GET 0" in str(r), f"got {r!r}"))
case("net.post_307_keeps_post", async_case("net.post_307_keeps_post",
     "const r = await fetch('/redirect/307', {method: 'POST', body: 'abc'}); return await r.text();"),
     lambda r: ("POST 3" in str(r), f"got {r!r}"))
case("net.streaming", async_case("net.streaming", """
     const t0 = performance.now(); const r = await fetch('/stream'); const rd = r.body.getReader();
     let first = null, text = ''; for (;;) { const {done, value} = await rd.read(); if (done) break;
       if (first === null) first = performance.now() - t0; text += new TextDecoder().decode(value); }
     return {first: Math.round(first), total: Math.round(performance.now() - t0), text};"""),
     lambda r: (isinstance(r, dict) and r["text"] == "chunk0;chunk1;chunk2;chunk3;chunk4;" and r["first"] < r["total"] - 600,
                f"got {r!r} (first chunk must arrive well before the end)"))
case("net.event_source", async_case("net.event_source", """
     return await new Promise((ok) => { const got = []; const es = new EventSource('/sse');
       es.onmessage = e => { got.push(e.data); if (got.length === 3) { es.close(); ok(got.join(',')); } };
       setTimeout(() => { es.close(); ok('timeout:' + got.join(',')); }, 8000); });"""), eq("msg0,msg1,msg2"))
case("net.abort", async_case("net.abort", """
     const c = new AbortController(); const t0 = performance.now(); setTimeout(() => c.abort(), 200);
     try { await fetch('/slow?s=5', {signal: c.signal}); return 'not aborted'; }
     catch (e) { return e.name + ' ' + (performance.now() - t0 < 2000); }"""), eq("AbortError true"))
case("net.cors_preflight", async_case("net.cors_preflight", f"""
     const r = await fetch('{B}/cors', {{method: 'PUT', headers: {{'x-tern-test': 'yes', 'content-type': 'application/json'}}, body: '{{}}'}});
     return (await r.json()).hdr;"""), eq("yes"))
case("net.cors_blocks_unshared", async_case("net.cors_blocks_unshared", f"await fetch('{B}/'); return 'readable';"),
     lambda r: (str(r).startswith("EXC TypeError"), f"got {r!r} (cross-origin response without CORS must not be readable)"))
case("net.http_auth_401", async_case("net.http_auth_401", "const r = await fetch('/auth'); return r.status;"), eq(401))
case("net.websocket", async_case("net.websocket", f"""
     return await new Promise((ok) => {{ const ws = new WebSocket('{WS}'); ws.onopen = () => ws.send('hi');
       ws.onmessage = e => {{ ws.close(); ok(String(e.data)); }}; ws.onerror = () => ok('error');
       setTimeout(() => ok('timeout'), 8000); }});"""), eq("hi"))
case("security.untrusted_cert_rejected", async_case("security.untrusted_cert_rejected",
     f"await fetch('{TLS_UNTRUSTED}', {{mode: 'no-cors'}}); return 'loaded';"),
     lambda r: (str(r).startswith("EXC TypeError"), f"got {r!r} (self-signed certificate must be rejected)"))

# --- Forms and uploads --------------------------------------------------------------------
case("forms.urlencoded", go(A + "/form") + ["js document.getElementById('f1').submit()"] +
     [f"waitfor 15 location.pathname === '/echo' && document.getElementById('out') !== null"] +
     async_case("forms.urlencoded", "return JSON.parse(document.getElementById('out').textContent);"),
     lambda r: (isinstance(r, dict) and r["body"] == "a=hello+world&b=%C3%BC%26%3D"
                and r["ctype"].startswith("application/x-www-form-urlencoded"), f"got {r!r}"))
case("forms.file_upload", go(A + "/form") + ["js document.getElementById('file').click()",
     "waitfor 10 document.getElementById('file').files.length === 1",
     "js document.getElementById('f2').submit()",
     "waitfor 15 location.pathname === '/echo' && document.getElementById('out') !== null"] +
     async_case("forms.file_upload", "return JSON.parse(document.getElementById('out').textContent);"),
     lambda r: (isinstance(r, dict) and "multipart/form-data" in (r["ctype"] or "") and 'filename="upload.txt"' in r["body"]
                and "TERN-UPLOAD-CONTENT" in r["body"], f"got {str(r)[:300]}"))

# --- Page features ------------------------------------------------------------------------
case("page.csp", go(A + "/csp") + async_case("page.csp", "return String(window.inline_ran) + ' ' + String(window.external_ran);"),
     eq("undefined true"))
case("page.worker", go(A + "/") + async_case("page.worker", """
     return await new Promise((ok) => { const w = new Worker('/worker.js'); w.onmessage = e => ok(e.data);
       w.onerror = e => ok('error ' + e.message); w.postMessage(21); setTimeout(() => ok('timeout'), 5000); });"""), eq(42))
case("page.webcrypto", async_case("page.webcrypto", """
     if (!crypto.subtle) return 'no crypto.subtle';
     const d = await crypto.subtle.digest('SHA-256', new TextEncoder().encode('abc'));
     return [...new Uint8Array(d)].map(b => b.toString(16).padStart(2, '0')).join('').slice(0, 16);"""), eq("ba7816bf8f01cfea"))
case("page.webgl", async_case("page.webgl", """
     const c = document.createElement('canvas'); const gl = c.getContext('webgl'); const gl2 = document.createElement('canvas').getContext('webgl2');
     return (gl ? 'webgl' : 'no-webgl') + ' ' + (gl2 ? 'webgl2' : 'no-webgl2');"""), lambda r: (str(r).startswith("webgl "), f"got {r!r}"))
case("page.history", go(A + "/") + async_case("page.history", """
     history.pushState({n: 1}, '', '/pushed');
     const p = new Promise(ok => addEventListener('popstate', e => ok(location.pathname + ' ' + JSON.stringify(e.state)), {once: true}));
     history.back(); return await p;"""), eq("/ null"))
case("page.intersection_observer", async_case("page.intersection_observer", """
     if (!self.IntersectionObserver) return 'missing';
     return await new Promise(ok => { const d = document.createElement('div'); d.style.height = '10px'; document.body.appendChild(d);
       new IntersectionObserver(es => ok(es[0].isIntersecting)).observe(d); setTimeout(() => ok('timeout'), 3000); });"""), eq(True))
case("page.css_animations_api", go(A + "/") + async_case("page.css_animations_api", """
     const st = document.createElement('style');
     st.textContent = '@keyframes e2e-spin { from { opacity: 0 } to { opacity: 1 } } #wa { animation: e2e-spin 0.4s 2 both; transition: width 0.3s; width: 10px }';
     document.head.appendChild(st);
     const p = document.createElement('div'), d = document.createElement('div'); d.id = 'wa'; p.appendChild(d); document.body.appendChild(p);
     await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
     d.style.width = '50px';
     const all = document.getAnimations(), own = d.getAnimations(), sub = p.getAnimations({subtree: true}), parentOnly = p.getAnimations();
     const anim = own.find(a => a.effect.getTiming().iterations === 2);
     if (!anim) return 'no css animation: ' + own.length;
     const t = anim.effect.getTiming(), ct = anim.effect.getComputedTiming();
     const before = [anim.playState, anim.pending, anim.effect.target === d, t.duration, t.fill, ct.endTime, own.length, sub.length, parentOnly.length,
                     document.getAnimations().includes(anim), all.length >= 2];
     let fired = false; anim.onfinish = () => fired = true;
     const res = await anim.finished;
     await new Promise(r => setTimeout(r, 50));
     return before.concat([res === anim, anim.playState, fired]);"""),
     eq(["running", False, True, 400, "both", 800, 2, 2, 0, True, True, True, "finished", True]))
case("cache.api", go(A + "/") + async_case("cache.api", """
     if (!self.caches) return 'missing';
     const c = await caches.open('e2e');
     await c.put('/landed?x=1', new Response('hello', {headers: {'X-T': 'a'}}));
     await c.add('/gzip');
     const r = await c.match('/landed?x=1'), q = await c.match('/landed', {ignoreSearch: true});
     const miss = await c.match('/landed'), g = await caches.match('/gzip');
     const keys = (await c.keys()).map(k => new URL(k.url).pathname + new URL(k.url).search);
     const post = await c.match(new Request('/landed?x=1', {method: 'POST'}));
     const bad = await c.put('/x', new Response('', {status: 206})).then(() => 'stored', e => e.name);
     const del = await c.delete('/gzip');
     return [await r.text(), r.headers.get('X-T'), !!q, String(miss), (await g.text()).length, keys.sort().join(','),
             String(post), bad, del, (await c.keys()).length, (await caches.keys()).includes('e2e'), await caches.has('e2e')];"""),
     eq(["hello", "a", True, "undefined", 8000, "/gzip,/landed?x=1", "undefined", "TypeError", True, 1, True, True]))
case("cache.origin_isolated", go(B + "/") + async_case("cache.origin_isolated", """
     return [await caches.has('e2e'), String(await caches.match('http://127.0.0.1:8790/landed?x=1'))];"""),
     eq([False, "undefined"]))
case("page.window_close_ignored_for_user_tab", go(A + "/close-me") + ["js window.close()", "wait 1"] +
     async_case("page.window_close_ignored_for_user_tab", "return location.pathname;"), eq("/close-me"))

# --- User-activation-gated behaviour (real clicks via the `click` driver command) ----------
REPORTS = {}  # case name -> report file written by the driver


def report_case(name, steps_before, check):
    path = tempfile.mkstemp(suffix=".json")[1]
    REPORTS[name] = path
    case(name, steps_before + [f"report {path}"], check)


tab_urls = lambda rep: [t["url"].split("8790")[-1] for t in rep["tabs"]]
report_case("popup.blocked_without_gesture", go(A + "/opener") + ["js window.open('/landed')", "wait 1.5"],
            lambda rep: (tab_urls(rep) == ["/opener"], f"tabs {tab_urls(rep)} (script popup without a click must be blocked)"))
report_case("popup.opens_on_click", ["click #open", "wait 2"],
            lambda rep: (tab_urls(rep) == ["/opener", "/close-me"], f"tabs {tab_urls(rep)}"))
report_case("popup.script_close", ["click #b", "wait 1.5"],
            lambda rep: (tab_urls(rep) == ["/opener"], f"tabs {tab_urls(rep)} (window.close() from a script-opened popup must close it)"))
# HTTP authentication: a navigation to a 401 page asks the embedder; the driver answers the
# same prompt the sign-in sheet does (cancel first: sign-in caches the credentials).
report_case("auth.prompt_shown", go(A + "/") + [f"go {A}/auth", "wait 2"],
            lambda rep: (rep.get("auth_pending") == [A + "/auth"], f"pending {rep.get('auth_pending')}"))
case("auth.cancel_shows_401_page", ["auth cancel"] + go(A + "/auth") +
     async_case("auth.cancel_shows_401_page", "return document.body.textContent.trim();"), eq("denied"))
case("auth.sign_in", go(A + "/") + [f"go {A}/auth", "wait 2", "auth tern test"] + go(A + "/auth", "!!document.getElementById('h')") +
     async_case("auth.sign_in", "return document.getElementById('h').textContent;"), eq("authorized"))
case("forms.color_picker", go(A + "/") + ["js document.body.insertAdjacentHTML('beforeend', '<input type=color id=col value=#112233 style=\"width:80px;height:40px\">'); window.ev = []; ['input','change'].forEach(t => col.addEventListener(t, () => ev.push(t)));",
     "click #col", "wait 1", "color #ff8000", "wait 0.5"] +
     async_case("forms.color_picker", "return [col.value, ev.join(',')];"), eq(["#ff8000", "input,change"]))
case("ui.find_in_page", go(A + "/") + ["js document.body.insertAdjacentHTML('beforeend', '<p>Apple pie</p><div style=\"display:none\">apple hidden</div><p>an APPLE and an apple</p><script>var apple=1</script>');",
     "find apple", "wait 0.5", "find-next", "wait 0.3", "find-next", "wait 0.3", "find-next", "wait 0.3", "find-prev", "wait 0.3"] +
     async_case("ui.find_in_page", "return [window.__ternFind.ranges.length, window.__ternFind.i, String(getSelection())];"),
     eq([3, 2, "apple"]))
DL_DIR = tempfile.mkdtemp(prefix="tern-e2e-dl-")
report_case("downloads.blob_script_click", [f"download-dir {DL_DIR}"] + go(A + "/") +
            ["js const a = document.createElement('a'); a.href = URL.createObjectURL(new Blob(['TERN-BLOB-OK'])); a.download = 'blob-e2e.txt'; document.body.append(a); a.click(); URL.revokeObjectURL(a.href);",
             "wait 2"],
            lambda rep: ((Path(DL_DIR) / "blob-e2e.txt").is_file() and (Path(DL_DIR) / "blob-e2e.txt").read_text() == "TERN-BLOB-OK"
                         and rep["tabs"][rep["active_tab"]]["url"].endswith("8790/"),
                         f"files {[p.name for p in Path(DL_DIR).iterdir()]} downloads {[(d['filename'], d['state'], d['error']) for d in rep.get('downloads', [])]}"))
case("frames.cross_origin_named_and_indexed", go(f"{A}/frames-parent?child={B}") + ["waitfor 10 window.result !== null"] +
     async_case("frames.cross_origin_named_and_indexed", "return window.result;"), eq("found true len=2 idx=ok"))
case("media.capabilities", go(A + "/") + async_case("media.capabilities", """
     const mc = navigator.mediaCapabilities;
     const d = c => mc.decodingInfo(c).then(r => r.supported, e => e.name);
     const v = ct => ({type: 'media-source', video: {contentType: ct, width: 1920, height: 1080, bitrate: 4e6, framerate: 30}});
     return [await d(v('video/mp4; codecs="avc1.640028"')), await d(v('video/webm; codecs="vp9"')), await d(v('video/x-nope; codecs="zz"')),
             await d(v('video/mp4')), await d({type: 'file'}),
             (await mc.encodingInfo({type: 'record', audio: {contentType: 'audio/webm; codecs="opus"'}})).supported];"""),
     eq([True, True, False, "TypeError", "TypeError", False]))
case("page.fullscreen_api", go(A + "/opener") + ["click #fs", "waitfor 5 window.fsok !== undefined"] +
     async_case("page.fullscreen_api", "const r = [window.fsok, !!document.fullscreenElement]; await document.exitFullscreen(); return r;"),
     eq([1, True]))

# --- Web Animations: script animations and playback control ---------------------------------
WA_PPM = tempfile.mkstemp(suffix=".ppm")[1]
RAF2 = "await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));"
case("anim.element_animate", go(A + "/") + async_case("anim.element_animate", f"""
     const d = document.createElement('div'); d.style.opacity = '1'; document.body.appendChild(d);
     const a = d.animate({{opacity: [0, 1]}}, {{duration: 400, fill: 'forwards', id: 'fade'}});
     const start = [a.id, a.playState, a.pending, a.startTime, a instanceof Animation, a.effect instanceof KeyframeEffect];
     const r = await a.ready; const ready = [r === a, a.pending, typeof a.startTime, a.playState];
     await new Promise(r => setTimeout(r, 150)); {RAF2}
     const mid = parseFloat(getComputedStyle(d).opacity), midTime = a.currentTime, prog = a.effect.getComputedTiming().progress;
     let ev = null; a.onfinish = e => ev = e;
     const f = await a.finished; {RAF2}
     return start.concat(ready, [mid > 0.05 && mid < 0.95, midTime > 100 && midTime < 400, prog > 0.2 && prog < 1,
       f === a, a.playState, a.currentTime, getComputedStyle(d).opacity, ev instanceof AnimationPlaybackEvent, ev && ev.currentTime,
       d.getAnimations().includes(a), document.getAnimations().includes(a)]);"""),
     eq(["fade", "running", True, None, True, True, True, False, "number", "running",
         True, True, True, True, "finished", 400, "1", True, 400, True, True]))
case("anim.playback_control", async_case("anim.playback_control", f"""
     const d = document.createElement('div'); document.body.appendChild(d);
     const a = d.animate([{{transform: 'translateX(0px)'}}, {{transform: 'translateX(100px)'}}], 1000);
     a.pause(); a.currentTime = 500; {RAF2}
     const paused = [a.playState, a.currentTime, getComputedStyle(d).transform];
     a.playbackRate = 2; const rate = [a.playbackRate, a.currentTime];
     a.reverse(); const rev = [a.pending, a.playState];
     await a.ready; rev.push(a.playbackRate); await new Promise(r => setTimeout(r, 100));
     const goingBack = a.currentTime < 500;
     a.finish(); const fin = [a.playState, a.currentTime];
     const b = d.animate({{opacity: [0, 1]}}, 10000);
     let canceled = false; b.oncancel = () => canceled = true;
     const bf = b.finished.then(() => 'resolved', e => e.name);
     a.cancel(); b.cancel(); const err = await bf; {RAF2}
     const bad = (() => {{ try {{ d.animate([{{opacity: 1, offset: 0.8}}, {{opacity: 0, offset: 0.2}}]); return 'no throw'; }} catch (e) {{ return e.name; }} }})();
     a.updatePlaybackRate(0.5); const upd = a.playbackRate;
     return paused.concat(rate, rev, [goingBack], fin, [a.playState, a.currentTime, a.startTime, err, canceled,
       getComputedStyle(d).transform, d.getAnimations().length, bad, upd]);"""),
     eq(["paused", 500, "matrix(1, 0, 0, 1, 50, 0)", 2, 500, True, "running", -2, True, "finished", 0,
         "idle", None, None, "AbortError", True, "none", 0, "TypeError", 0.5]))
case("anim.css_animation_cancel", async_case("anim.css_animation_cancel", f"""
     const st = document.createElement('style');
     st.textContent = '@keyframes e2e-pulse {{ from {{ opacity: 0.2 }} to {{ opacity: 0.4 }} }} .pulse {{ animation: e2e-pulse 1s infinite; }}';
     document.head.appendChild(st);
     const d = document.createElement('div'); d.className = 'pulse'; document.body.appendChild(d); {RAF2}
     const [a] = d.getAnimations(); if (!a) return 'no css animation';
     const before = [a.playState, parseFloat(getComputedStyle(d).opacity) < 0.5];
     a.pause(); {RAF2} const t1 = a.currentTime; await new Promise(r => setTimeout(r, 120)); {RAF2}
     const paused = [a.playState, a.currentTime === t1];
     a.play(); {RAF2} const resumed = a.playState;
     let canceled = false; a.oncancel = () => canceled = true;
     a.cancel(); const err = await a.finished.then(() => 'resolved', e => e.name);
     /* New style rules and an unrelated style change must not restart the canceled animation. */
     const st2 = document.createElement('style'); st2.textContent = '.other {{ color: red }}'; document.head.appendChild(st2);
     d.style.color = 'blue'; {RAF2} {RAF2}
     const after = [a.playState, d.getAnimations().length, getComputedStyle(d).opacity, canceled, err];
     /* Removing the name and listing it again starts a new animation. */
     d.className = ''; {RAF2} d.className = 'pulse'; {RAF2}
     return before.concat(paused, [resumed], after, [d.getAnimations().length]);"""),
     eq(["running", True, "paused", True, "running", "idle", 0, "1", True, "AbortError", 1]))
case("anim.visual", async_case("anim.visual", f"""
     document.body.innerHTML = ''; document.body.style.margin = '0'; document.body.style.background = 'white';
     const box = (top, color) => {{ const b = document.createElement('div');
       Object.assign(b.style, {{position: 'absolute', left: '0px', top: top + 'px', width: '100px', height: '100px', background: color}});
       document.body.appendChild(b); return b; }};
     const moved = box(0, 'rgb(255, 0, 0)'), faded = box(150, 'rgb(0, 0, 255)'), paused = box(300, 'rgb(0, 128, 0)');
     const a1 = moved.animate({{transform: ['translateX(0px)', 'translateX(300px)']}}, {{duration: 200, fill: 'forwards'}});
     const a2 = faded.animate([{{opacity: 1}}, {{opacity: 0}}], {{duration: 200, fill: 'forwards', easing: 'ease-in'}});
     const a3 = paused.animate({{transform: ['translateX(0px)', 'translateX(400px)']}}, 10000);
     a3.pause(); a3.currentTime = 5000;
     await Promise.all([a1.finished, a2.finished]); {RAF2}
     return [getComputedStyle(moved).transform, getComputedStyle(faded).opacity, getComputedStyle(paused).transform];"""),
     eq(["matrix(1, 0, 0, 1, 300, 0)", "0", "matrix(1, 0, 0, 1, 200, 0)"]))


def wa_pixels(_):
    import re as _re
    data = Path(WA_PPM).read_bytes()
    m = _re.match(rb"P6\n# scale=([\d.]+)\n(\d+) (\d+)\n255\n", data)
    if not m:
        return False, "no screenshot"
    scale, w = float(m.group(1)), int(m.group(2))
    px = data[m.end():]
    at = lambda x, y: tuple(px[(int(y * scale) * w + int(x * scale)) * 3:][:3])
    got = {"old_red": at(50, 50), "new_red": at(350, 50), "faded": at(50, 200),
           "old_green": at(50, 350), "new_green": at(250, 350)}
    near = lambda c, ref: all(abs(a - b) < 40 for a, b in zip(c, ref))
    white, red, green = (255, 255, 255), (255, 0, 0), (0, 128, 0)
    ok = (near(got["old_red"], white) and near(got["new_red"], red) and near(got["faded"], white)
          and near(got["old_green"], white) and near(got["new_green"], green))
    return ok, f"pixels {got}"


case("anim.visual_screenshot", ["wait 0.5", f"screenshot {WA_PPM}", "wait 1"] +
     async_case("anim.visual_screenshot", "return true;"), wa_pixels)

case("anim.pseudo_and_transitions", async_case("anim.pseudo_and_transitions", f"""
     const st = document.createElement('style'); st.textContent = '.pb::before {{ content: "x"; opacity: 1 }}';
     document.head.appendChild(st);
     const d = document.createElement('div'); d.className = 'pb'; document.body.appendChild(d);
     const a = d.animate({{opacity: [0.25, 0.25]}}, {{duration: 10000, pseudoElement: '::before'}});
     await a.ready; {RAF2}
     const err = p => {{ try {{ d.animate(null, {{pseudoElement: p}}); return 'ok'; }} catch (e) {{ return e.name; }} }};
     const t = document.createElement('div'); document.body.appendChild(t);
     t.style.transition = 'opacity 100s'; getComputedStyle(t).opacity; let ran = false;
     t.addEventListener('transitionrun', () => ran = true);
     t.style.opacity = '0.5'; const b = t.animate({{opacity: [0, 1]}}, 100000); await b.ready; {RAF2} {RAF2}
     const r = [getComputedStyle(d, '::before').opacity, getComputedStyle(d).opacity, a.effect.pseudoElement,
             d.getAnimations().length, d.getAnimations({{subtree: true}}).length, err('::abc'), err('before'), err('::marker'), ran];
     a.cancel(); b.cancel(); /* running animations would keep later screenshots waiting */
     return r;"""),
     eq(["0.25", "1", "::before", 0, 1, "SyntaxError", "SyntaxError", "NotSupportedError", False]))

# --- Range client rects: only the selected characters of a partially selected text node ------
case("range.partial_text_rects", go(A + "/") + async_case("range.partial_text_rects", """
     document.body.innerHTML = '<p id=p style="font: 20px monospace; margin: 0; white-space: nowrap">abcdefghij</p>' +
       '<p id=q style="font: 20px monospace; margin: 0; width: 60px">aaa bbb ccc ddd</p>';
     const t = document.getElementById('p').firstChild, all = document.createRange(); all.selectNodeContents(t);
     const whole = all.getBoundingClientRect();
     const r = document.createRange(); r.setStart(t, 2); r.setEnd(t, 5);
     const part = r.getBoundingClientRect(), n = r.getClientRects().length;
     const w1 = whole.width / 10;  /* monospace: one character */
     const near = (a, b) => Math.abs(a - b) < 1.5;
     const q = document.getElementById('q').firstChild, wrapped = document.createRange();
     /* 60px fits one word per line: "aaa" / "bbb" / "ccc" / "ddd". */
     wrapped.setStart(q, 0); wrapped.setEnd(q, 3);  /* "aaa": the first line only */
     const two = document.createRange(); two.setStart(q, 2); two.setEnd(q, 9);  /* "a bbb c": three lines */
     return [n, near(part.width, 3 * w1), near(part.left - whole.left, 2 * w1), near(part.height, whole.height),
             wrapped.getClientRects().length, two.getClientRects().length];"""),
     eq([1, True, True, True, 1, 3]))

# --- Third-party cookies: blocked for cross-site requests and frames (A = 127.0.0.1, B = localhost)
TP_FRAME = A + f"/frame-parent?src={B}/tp-frame"
case("cookies.third_party_setup", go(B + "/set-cookies") + go(B + "/") + async_case("cookies.third_party_setup",
     "return document.cookie.includes('persist=1');"), eq(True))
case("cookies.third_party_fetch_blocked", go(A + "/") + async_case("cookies.third_party_fetch_blocked", f"""
     const r = await fetch('{B}/cookies', {{credentials: 'include'}}); return (await r.json()).cookie;"""), eq(""))
case("cookies.third_party_frame_blocked", go(TP_FRAME) + ["waitfor 10 window.result !== null"]
     + async_case("cookies.third_party_frame_blocked", "return window.result;"), eq(["", "", ""]))
case("cookies.first_party_unaffected", go(B + "/") + async_case("cookies.first_party_unaffected", """
     return [document.cookie.includes('persist=1'), document.cookie.includes('fromframe'),
             (await (await fetch('/cookies')).json()).cookie.includes('persist=1')];"""), eq([True, False, True]))
case("cookies.third_party_site_exception", [f"third-party-cookies allow {A}/"] + go(TP_FRAME) + ["waitfor 10 window.result !== null"]
     + async_case("cookies.third_party_site_exception", f"""
     const r = await fetch('{B}/cookies', {{credentials: 'include'}});
     return [window.result[0].includes('persist=1'), window.result[1].includes('persist=1'), (await r.json()).cookie.includes('persist=1')];"""),
     eq([True, True, True]))
case("cookies.third_party_exception_reset", ["third-party-cookies reset"] + go(A + "/") + async_case("cookies.third_party_exception_reset", f"""
     const r = await fetch('{B}/cookies', {{credentials: 'include'}}); return (await r.json()).cookie;"""), eq(""))

# --- SameSite on cross-site top-level navigations (B has persist, laxc and strictc cookies)
SS_COOKIES = "Array.from(document.getElementById('out').textContent.split('; '), c => c.split('=')[0]).filter(n => ['persist', 'laxc', 'strictc'].includes(n)).sort()"
case("cookies.samesite_same_site_nav", go(B + "/cookie-page") + [f"eval 'E2E\tcookies.samesite_same_site_nav\t' + JSON.stringify({SS_COOKIES})"],
     eq(["laxc", "persist", "strictc"]))
case("cookies.samesite_cross_site_get", go(A + "/") + [f"js location.href = '{B}/cookie-page'", "waitfor 10 location.host.startsWith('localhost') && document.getElementById('out')",
     f"eval 'E2E\tcookies.samesite_cross_site_get\t' + JSON.stringify({SS_COOKIES})"], eq(["laxc", "persist"]))
case("cookies.samesite_cross_site_post", go(A + "/") + [f"js (() => {{ const f = document.createElement('form'); f.method = 'POST'; f.action = '{B}/cookie-page'; document.body.appendChild(f); f.submit(); }})()",
     "waitfor 10 location.host.startsWith('localhost') && document.getElementById('out')",
     f"eval 'E2E\tcookies.samesite_cross_site_post\t' + JSON.stringify({SS_COOKIES})"], eq(["persist"]))

# --- Inline SVG paint from page CSS (servo#45318): currentColor from a stylesheet class, and a
# color change after the first paint (GitHub's icons were black on its dark header).
SVG_PPM = tempfile.mkstemp(suffix=".ppm")[1]
case("svg.css_color_setup", go(A + "/") + async_case("svg.css_color_setup", """
     document.body.innerHTML = '<style>body{margin:0;background:#000} .a{color:rgb(0,200,0)} .b{color:rgb(0,0,255)} .late{color:rgb(255,0,0)}</style>' +
       '<svg class=a width=100 height=100 viewBox="0 0 16 16" fill="currentColor" style="position:absolute;left:0;top:0"><path d="M0 0h16v16H0z"/></svg>' +
       '<svg id=s2 class=b width=100 height=100 viewBox="0 0 16 16" fill="currentColor" style="position:absolute;left:200px;top:0"><path d="M0 0h16v16H0z"/></svg>';
     await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
     document.getElementById('s2').setAttribute('class', 'late');
     await new Promise(r => setTimeout(r, 300)); return true;"""), eq(True))


def svg_pixels(_):
    import re as _re
    data = Path(SVG_PPM).read_bytes()
    m = _re.match(rb"P6\n# scale=([\d.]+)\n(\d+) (\d+)\n255\n", data)
    if not m:
        return False, "no screenshot"
    scale, w = float(m.group(1)), int(m.group(2))
    px = data[m.end():]
    at = lambda x, y: tuple(px[(int(y * scale) * w + int(x * scale)) * 3:][:3])
    got = {"class_color": at(50, 50), "changed_color": at(250, 50)}
    near = lambda c, ref: all(abs(a - b) < 40 for a, b in zip(c, ref))
    return near(got["class_color"], (0, 200, 0)) and near(got["changed_color"], (255, 0, 0)), f"pixels {got}"


case("svg.css_color_paint", ["wait 0.5", f"screenshot {SVG_PPM}", "wait 1.5"] + async_case("svg.css_color_paint", "return true;"), svg_pixels)

# --- CSS container queries (container sized by layout, subtree restyled when it changes) ------
case("css.container_queries", go(A + "/") + async_case("css.container_queries", """
     document.body.innerHTML = '<style>.c{container: box / inline-size; width: 400px} .t{color: rgb(255,0,0)}' +
       '@container box (min-width: 300px) { .t { color: rgb(0,128,0) } }' +
       '@container box (max-width: 299px) { .t { color: rgb(0,0,255) } }' +
       '@container (min-width: 1000px) { .t { font-weight: 900 } }</style>' +
       '<div class=c id=c><span class=t id=t>x</span></div>';
     const raf = () => new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
     await raf();
     const t = document.getElementById('t'), c = document.getElementById('c');
     const wide = [getComputedStyle(t).color, getComputedStyle(t).fontWeight];
     c.style.width = '200px'; await raf();
     const narrow = getComputedStyle(t).color;
     const rules = [...document.body.querySelector('style').sheet.cssRules].map(r => r.constructor.name + (r.conditionText ? ':' + r.conditionText : ''));
     return [wide[0], wide[1], narrow, CSS.supports('container-type: inline-size'), rules.join(',')];"""),
     eq(["rgb(0, 128, 0)", "400", "rgb(0, 0, 255)", True,
         "CSSStyleRule,CSSStyleRule,CSSContainerRule:box (min-width: 300px),CSSContainerRule:box (max-width: 299px),CSSContainerRule:(min-width: 1000px)"]))

# --- Compositor-driven animations: opacity/transform CSS animations update WebRender property
# bindings without a new display list; after running on that path and pausing at a known time,
# the pixels must show the paused values.
CA_PPM = tempfile.mkstemp(suffix=".ppm")[1]
case("anim.compositor_setup", go(A + "/") + async_case("anim.compositor_setup", """
     document.body.innerHTML = '<style>body{margin:0;background:#fff} .a{position:absolute;left:0;top:0;width:100px;height:100px;background:rgb(255,0,0)}' +
       '.b{position:absolute;left:0;top:200px;width:100px;height:100px;background:rgb(0,128,0)}</style><div class=a></div><div class=b></div>';
     const a = document.querySelector('.a').animate({opacity: [1, 0]}, {duration: 2000, iterations: Infinity});
     const b = document.querySelector('.b').animate({transform: ['translateX(0px)', 'translateX(200px)']}, {duration: 2000, iterations: Infinity});
     await new Promise(r => setTimeout(r, 700));  /* frames on the compositor path */
     a.pause(); b.pause(); a.currentTime = 1000; b.currentTime = 1000;
     await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
     return [getComputedStyle(document.querySelector('.a')).opacity, getComputedStyle(document.querySelector('.b')).transform];"""),
     eq(["0.5", "matrix(1, 0, 0, 1, 100, 0)"]))


def ca_pixels(_):
    import re as _re
    data = Path(CA_PPM).read_bytes()
    m = _re.match(rb"P6\n# scale=([\d.]+)\n(\d+) (\d+)\n255\n", data)
    if not m:
        return False, "no screenshot"
    scale, w = float(m.group(1)), int(m.group(2))
    px = data[m.end():]
    at = lambda x, y: tuple(px[(int(y * scale) * w + int(x * scale)) * 3:][:3])
    got = {"half_red": at(50, 50), "moved_green": at(150, 250), "old_green": at(50, 250)}
    near = lambda c, ref: all(abs(a - b) < 40 for a, b in zip(c, ref))
    ok = near(got["half_red"], (255, 128, 128)) and near(got["moved_green"], (0, 128, 0)) and near(got["old_green"], (255, 255, 255))
    return ok, f"pixels {got}"


case("anim.compositor_pixels", ["wait 0.5", f"screenshot {CA_PPM}", "wait 1.5"] + async_case("anim.compositor_pixels", "return true;"), ca_pixels)

# --- Inline SVG: painted from a snapshot of the subtree. Changes deep in it must be repainted,
# also while it keeps changing every frame, with CSS colors, var(), gradients and <image>.
SVG_DYN_PPM = tempfile.mkstemp(suffix=".ppm")[1]
case("svg.dynamic_setup", go(A + "/") + async_case("svg.dynamic_setup", """
     const c = document.createElement('canvas'); c.width = c.height = 20; const g = c.getContext('2d'); g.fillStyle = 'rgb(0,0,255)'; g.fillRect(0, 0, 20, 20);
     const blob = URL.createObjectURL(await new Promise(r => c.toBlob(r)));
     document.body.innerHTML = '<style>body{margin:0;background:#fff} :root{--k:rgb(255,0,0);--g:color(srgb 0 0.5 0)} .t{fill:rgb(0,0,255);transition:fill .3s} .t.on{fill:rgb(255,0,255)}</style>' +
       '<svg width=600 height=100 style="display:block"><defs><linearGradient id=lg><stop offset=0 stop-color="rgb(255,128,0)"/><stop offset=1 stop-color="rgb(255,128,0)"/></linearGradient></defs>' +
       '<g id=fade opacity=0><svg width=600 height=100><path d="M0 50H100" stroke="var(--k)" stroke-width=100 fill=none /></svg></g>' +
       '<rect style="fill:var(--g);transition:fill .2s" x=100 width=100 height=100 /><rect x=200 width=100 height=100 fill="url(#lg)"/>' +
       '<image x=300 width=100 height=100 href="' + blob + '"/><rect class=t x=400 width=100 height=100 /><g id=move><rect x=500 y=45 width=10 height=10 /></g></svg>';
     await new Promise(r => setTimeout(r, 400));
     document.getElementById('fade').setAttribute('opacity', '1');
     document.querySelector('.t').classList.add('on');
     let n = 0; window.__svgSpin = () => { document.getElementById('move').setAttribute('transform', 'translate(' + (n++ % 80) + ',0)'); requestAnimationFrame(window.__svgSpin); };
     window.__svgSpin();
     await new Promise(r => setTimeout(r, 1500));
     return n > 20;"""), eq(True))


def svg_dyn_pixels(_):
    import re as _re
    data = Path(SVG_DYN_PPM).read_bytes()
    m = _re.match(rb"P6\n# scale=([\d.]+)\n(\d+) (\d+)\n255\n", data)
    if not m:
        return False, "no screenshot"
    scale, w = float(m.group(1)), int(m.group(2))
    px = data[m.end():]
    at = lambda x, y: tuple(px[(int(y * scale) * w + int(x * scale)) * 3:][:3])
    want = {50: (255, 0, 0), 150: (0, 128, 0), 250: (255, 128, 0), 350: (0, 0, 255), 450: (255, 0, 255)}
    got = {x: at(x, 50) for x in want}
    return all(all(abs(a - b) < 30 for a, b in zip(got[x], want[x])) for x in want), f"pixels {got}"


case("svg.dynamic_pixels", [f"screenshot-now {SVG_DYN_PPM}"] + async_case("svg.dynamic_pixels", "window.__svgSpin = () => {}; return true;"), svg_dyn_pixels)

# --- Service workers (server routes /sw/*: tests/e2e/server.py) ----------------------------
# register + lifecycle + claim, fetch interception (synthesized, pass-through, cache), messages,
# an offline navigation answered from Cache Storage, and (RESTART) the same after a restart.
case("sw.register", go(A + "/sw/page") + async_case("sw.register", f"""
     if (!navigator.serviceWorker) return 'missing';
     const sw = navigator.serviceWorker;
     const crossOrigin = await sw.register('{B}/sw/sw.js').then(() => 'ok', e => e.name);
     const outsideScope = await sw.register('/sw/sw.js', {{scope: '/'}}).then(() => 'ok', e => e.name);
     const reg = await sw.register('/sw/sw.js', {{scope: '/sw/'}});
     const ready = await sw.ready;
     const w = ready.active;
     if (w.state !== 'activated') await new Promise(ok => w.addEventListener('statechange', () => w.state === 'activated' && ok()));
     if (!sw.controller) await new Promise(ok => {{ sw.addEventListener('controllerchange', ok, {{once: true}}); setTimeout(ok, 5000); }});
     return [crossOrigin, outsideScope, new URL(reg.scope).pathname, ready === reg, w.state, new URL(w.scriptURL).pathname,
             !!sw.controller, (await sw.getRegistrations()).length];""", 30),
     eq(["SecurityError", "SecurityError", "/sw/", True, "activated", "/sw/sw.js", True, 1]))
case("sw.intercept_fetch", async_case("sw.intercept_fetch", """
     const r = await fetch('/sw/hello');
     const reply = await new Promise(ok => { navigator.serviceWorker.addEventListener('message', e => ok(e.data), {once: true});
       navigator.serviceWorker.controller.postMessage('ping'); setTimeout(() => ok('timeout'), 5000); });
     return [await r.text(), r.headers.get('X-SW'), await (await fetch('/sw/pass')).text(),
             await (await fetch('/sw/data')).text(), reply];"""),
     eq(["from-sw imported-ok GET client", "1", "from-network", "precached-data", "echo:ping"]))
case("sw.offline_from_cache", async_case("sw.offline_on", "return await (await fetch('/sw-offline?on=1')).text();") +
     go(A + "/sw/page") + async_case("sw.offline_from_cache", """
     return [document.getElementById('h') ? document.getElementById('h').textContent : document.body.textContent.slice(0, 40),
             !!navigator.serviceWorker.controller, await (await fetch('/sw/data')).text(), (await fetch('/sw/pass')).status];"""),
     eq(["sw page", True, "precached-data", 503]))

# --- Downloads: one fetch, POST results, one-time URLs; folder upload (2026-11-28) ---------
# A navigation download is the engine's own fetch handed to the download manager, so a POST
# form result keeps its method and body, a URL that serves its file once still works, and the
# page stays where it was. `<input webkitdirectory>` selects a folder's files recursively.
ONCE_KEY = f"k{os.getpid()}"
dl_file = lambda name: (Path(DL_DIR) / name)
dl_note = lambda rep: f"files {sorted(p.name for p in Path(DL_DIR).iterdir())} downloads {[(d['filename'], d['state'], d['error']) for d in rep.get('downloads', [])]}"
report_case("downloads.post_result", go(A + "/dl-form") + ["js document.getElementById('f').submit()", "wait 2.5"],
            lambda rep: (dl_file("post-result.csv").is_file() and dl_file("post-result.csv").read_text() == "POST-RESULT:q=tern+post"
                         and rep["tabs"][rep["active_tab"]]["url"].endswith("/dl-form"), dl_note(rep)))
report_case("downloads.one_time_url", go(A + "/") + [f"js location.href = '/dl-once?k={ONCE_KEY}'", "wait 2.5"],
            lambda rep: (dl_file("once.bin").is_file() and dl_file("once.bin").read_bytes() == f"ONCE-{ONCE_KEY}".encode() * 1000
                         and rep["tabs"][rep["active_tab"]]["url"].endswith("8790/"), dl_note(rep)))
# Cross-site: the navigation runs in another content process, which exits after the abort.
report_case("downloads.cross_site", go(A + "/") + [f"js location.href = '{B}/dl-once?k=x{ONCE_KEY}'", "wait 3"],
            lambda rep: (dl_file("once (1).bin").is_file() and dl_file("once (1).bin").read_bytes() == f"ONCE-x{ONCE_KEY}".encode() * 1000
                         and rep["tabs"][rep["active_tab"]]["url"].endswith("8790/"), dl_note(rep)))
case("downloads.single_fetch", async_case("downloads.single_fetch", f"""
     const log = await (await fetch('/log')).json();
     const n = (path, method) => log.filter(e => e[0] === path && e[1] === method).length;
     return [n('/dl-post', 'POST'), n('/dl-post', 'GET'), n('/dl-once', 'GET')];"""), eq([1, 0, 2]))
case("forms.folder_upload", go(A + "/dir-form") + ["js document.getElementById('dir').click()",
     "waitfor 10 document.getElementById('dir').files.length === 3"] +
     async_case("forms.folder_upload", """
     const input = document.getElementById('dir');
     const files = Array.from(input.files, f => f.webkitRelativePath + '=' + f.size).sort();
     return [input.webkitdirectory, 'webkitdirectory' in HTMLInputElement.prototype, files,
             typeof FileSystemEntry];"""),
     eq([True, True, ["e2e-folder/a.txt=2", "e2e-folder/sub/b.txt=3", "e2e-folder/sub/deep/c.txt=4"], "undefined"]))
case("forms.folder_upload_submits", ["js document.getElementById('f').submit()",
     "waitfor 15 location.pathname === '/echo' && document.getElementById('out') !== null"] +
     async_case("forms.folder_upload_submits", """
     const r = JSON.parse(document.getElementById('out').textContent);
     return ['a\\n', 'bb\\n', 'ccc\\n'].map(c => r.body.includes(c)).concat([r.ctype.startsWith('multipart/form-data')]);"""),
     eq([True, True, True, True]))

# --- Cases that need a profile of their own (they delete site data) -------------------------
ISOLATED = []


def isolated(name, steps, check):
    ISOLATED.append((name, steps, check))


isolated("privacy.clear_site_data_setup", go(A + "/set-cookies") + go(A + "/") + async_case("privacy.clear_site_data_setup", """
     localStorage.setItem('cl', '1'); await (await caches.open('cl')).put('/cl', new Response('x'));
     const db = await new Promise((ok, err) => { const q = indexedDB.open('cldb', 1);
       q.onupgradeneeded = () => q.result.createObjectStore('s'); q.onsuccess = () => ok(q.result); q.onerror = () => err(q.error); });
     await new Promise((ok, err) => { const t = db.transaction('s', 'readwrite'); t.objectStore('s').put('v', 'k'); t.oncomplete = ok; t.onerror = () => err(t.error); });
     db.close();
     return document.cookie.includes('persist=1') && localStorage.getItem('cl') === '1' && !!(await caches.match('/cl'));"""), eq(True))
isolated("privacy.clear_site_data", ["clear-data site cache", "wait 0.5"] + go(A + "/") + async_case("privacy.clear_site_data", """
     const idb = await new Promise((ok, err) => { const q = indexedDB.open('cldb');
       q.onupgradeneeded = () => ok('recreated (was cleared)'); q.onsuccess = () => ok(q.result.objectStoreNames.length ? 'still there' : 'empty'); q.onerror = () => err(q.error); });
     return [document.cookie, localStorage.getItem('cl'), String(await caches.match('/cl')), await caches.has('cl'), idb];"""),
     eq(["", None, "undefined", False, "recreated (was cleared)"]))


# --- Persistence across a restart (second process, same profile) ---------------------------
RESTART = [
    ("persist.cookies_after_restart", go(A + "/") + async_case("persist.cookies_after_restart",
        "return document.cookie.split('; ').sort().join(';');"),
        # Session cookies survive because Tern restores the previous session by default
        # (restore_session = true), as Chrome and Firefox do in that mode.
        eq("laxc=1;persist=1;session=1;strictc=1")),
    ("persist.storage_after_restart", async_case("persist.storage_after_restart", """
        let idb = 'no-idb';
        if (self.indexedDB) { const db = await new Promise((ok, err) => { const q = indexedDB.open('e2e', 1);
            q.onupgradeneeded = () => q.result.createObjectStore('s'); q.onsuccess = () => ok(q.result); q.onerror = () => err(q.error); });
          idb = await new Promise((ok, err) => { const g = db.transaction('s').objectStore('s').get('k'); g.onsuccess = () => ok(String(g.result)); g.onerror = () => err(g.error); }); }
        return [localStorage.getItem('k'), String(sessionStorage.getItem('s')), idb].join(',');"""),
        eq("v1,null,idb-v")),
    ("persist.cache_after_restart", go(A + "/") + async_case("persist.cache_after_restart", """
        const r = await caches.match('/landed?x=1'); return r ? await r.text() : 'gone';"""), eq("hello")),
    # The server is still "offline" for /sw/*: the persisted worker (and its stored imported
    # script) must answer the navigation from Cache Storage.
    ("sw.persists_after_restart", go(A + "/sw/page") + async_case("sw.persists_after_restart", """
        return [document.getElementById('h') ? document.getElementById('h').textContent : document.body.textContent.slice(0, 40),
                !!navigator.serviceWorker.controller, await (await fetch('/sw/hello')).text(),
                (await navigator.serviceWorker.getRegistrations()).length];"""),
        eq(["sw page", True, "from-sw imported-ok GET client", 1])),
]


PRIVATE_MARKER = "TERN-PRIVATE-MARKER-7731"
# The page assembles the marker at runtime, so the driver's own script file never contains it.
JS_MARKER = "'TERN-PRIVATE-' + 'MARKER-' + (7000 + 731)"
PRIVATE_STEPS = go(A + "/set-cookies") + go(A + "/") + async_case("private.session_works", f"""
    const M = {JS_MARKER};
    localStorage.setItem('pk', M);
    const db = await new Promise((ok, err) => {{ const q = indexedDB.open('privdb', 1);
      q.onupgradeneeded = () => q.result.createObjectStore('s'); q.onsuccess = () => ok(q.result); q.onerror = () => err(q.error); }});
    await new Promise((ok, err) => {{ const t = db.transaction('s', 'readwrite'); t.objectStore('s').put(M, 'k');
      t.oncomplete = ok; t.onerror = () => err(t.error); }});
    await (await caches.open('privcache')).put('/pc', new Response(M));
    if (await (await caches.match('/pc')).text() !== M) return 'cache-miss';
    return document.cookie.includes('persist=1') && localStorage.getItem('pk') === M;""")


def private_leak_check(binary, env, sandbox):
    """A private window must leave no site data on disk once Tern has quit."""
    profile = tempfile.mkdtemp(prefix="tern-e2e-private-")
    start = time.time() - 1
    res, _ = run(binary, PRIVATE_STEPS, profile, env, sandbox, extra_args=["--private"])
    hits = []
    for root in [Path(profile), Path(tempfile.gettempdir())]:
        for f in root.rglob("*"):
            try:
                if f.is_file() and f.stat().st_mtime >= start and f.stat().st_size < 64 << 20 and PRIVATE_MARKER.encode() in f.read_bytes():
                    hits.append(str(f))
            except OSError:
                pass
    leftovers = [str(p) for p in Path(tempfile.gettempdir()).glob("tern-private-*")]
    return {"private.session_works": res.get("private.session_works"),
            "private.no_data_on_disk_after_quit": {"marker_files": hits, "leftover_dirs": leftovers}}


NO_SANDBOX = []


def run(binary, steps, profile, env_extra, sandbox, timeout=600, extra_args=()):
    script = Path(tempfile.mkstemp(suffix=".txt")[1])
    script.write_text("\n".join(steps + ["wait 1.5", "quit"]))
    env = dict(os.environ, TERN_TEST_SCRIPT=str(script), **env_extra)
    args = [binary, "--profile", profile] + (["--sandbox"] if sandbox else []) + list(extra_args) + NO_SANDBOX
    try:
        p = subprocess.run(args, env=env, capture_output=True, text=True, timeout=timeout)
        out = p.stderr + p.stdout
    except subprocess.TimeoutExpired as e:
        out = (e.stderr or b"").decode(errors="ignore") if isinstance(e.stderr, bytes) else (e.stderr or "")
    results = {}
    for name, path in REPORTS.items():
        try:
            results[name] = json.loads(Path(path).read_text())
        except (OSError, json.JSONDecodeError):
            pass
    for line in out.splitlines():
        if line.startswith("tern-eval: E2E\t"):
            _, name, payload = line.split("\t", 2)
            try:
                results[name] = json.loads(payload)
            except json.JSONDecodeError:
                results[name] = payload
    return results, out


# --- Site permissions (permission sheet answered by the `permission` driver command) --------
# Origin A remembers "persistent-storage: allowed" and "notifications: blocked" (later reset);
# origin B answers once (nothing stored) and dismisses. The restart run checks what persisted.
A_ORIGIN, B_ORIGIN = A, B
prompts = lambda rep: [(q["name"], q["origin"], q["blocking"]) for q in rep.get("permission_prompts", [])]
case("perm.initial_state", go(A + "/") + async_case("perm.initial_state", """
     return [(await navigator.permissions.query({name: 'persistent-storage'})).state,
             (await navigator.permissions.query({name: 'notifications'})).state, Notification.permission,
             (await navigator.permissions.query({name: 'camera'})).state, typeof navigator.geolocation];"""),
     eq(["prompt", "prompt", "default", "denied", "undefined"]))
report_case("perm.persist_prompt_shown", ["js window.__pv = undefined; navigator.storage.persist().then(v => window.__pv = v); window.__after = 1;", "wait 1"],
            lambda rep: (prompts(rep) == [("persistent-storage", A_ORIGIN, False)], f"prompts {prompts(rep)} (one non-blocking prompt for A)"))
case("perm.page_runs_while_prompt_open", async_case("perm.page_runs_while_prompt_open", "return [window.__after, String(window.__pv)];"),
     eq([1, "undefined"]))
case("perm.persist_allowed", ["permission allow", "waitfor 10 window.__pv !== undefined"] + async_case("perm.persist_allowed", """
     return [window.__pv, await navigator.storage.persisted(), (await navigator.permissions.query({name: 'persistent-storage'})).state];"""),
     eq([True, True, "granted"]))
report_case("perm.notifications_prompt_shown", ["js window.__np = undefined; Notification.requestPermission(r => window.__cb = r).then(r => window.__np = r);", "wait 1"],
            lambda rep: (prompts(rep) == [("notifications", A_ORIGIN, False)], f"prompts {prompts(rep)}"))
case("perm.notifications_blocked", ["permission block", "waitfor 10 window.__np !== undefined"] + async_case("perm.notifications_blocked", """
     let shown = 'constructed'; try { const n = new Notification('should not show'); n.onerror = () => shown = 'error'; } catch (e) { shown = e.name; }
     await new Promise(r => setTimeout(r, 300));
     return [window.__np, window.__cb, Notification.permission, (await navigator.permissions.query({name: 'notifications'})).state, shown];"""),
     eq(["denied", "denied", "denied", "denied", "error"]))
case("perm.remembered_after_reload", go(A + "/") + async_case("perm.remembered_after_reload", """
     return [Notification.permission, await Notification.requestPermission(), await navigator.storage.persist(),
             (await navigator.permissions.query({name: 'persistent-storage'})).state];"""),
     eq(["denied", "denied", True, "granted"]))
report_case("perm.no_prompt_when_remembered", [],
            lambda rep: (prompts(rep) == [] and sorted((e["name"], e["allow"]) for e in rep["site_permissions"] if e["origin"] == A_ORIGIN)
                         == [("notifications", False), ("persistent-storage", True)], f"prompts {prompts(rep)} stored {rep.get('site_permissions')}"))
# A cross-origin iframe cannot prompt or use the top-level site's (or its own) stored decision:
# the requesting origin is the content process's claim, so only the top-level origin is trusted.
case("perm.cross_origin_iframe_denied", go(A + f"/perm-parent?child={B}") + ["waitfor 10 window.result !== null"]
     + async_case("perm.cross_origin_iframe_denied", "return window.result;"), eq(["denied", False]))
report_case("perm.cross_origin_iframe_no_prompt", [], lambda rep: (prompts(rep) == [], f"prompts {prompts(rep)}"))
report_case("perm.once_prompt_on_other_origin", go(B + "/") + ["js window.__np = undefined; Notification.requestPermission().then(r => window.__np = r);", "wait 1"],
            lambda rep: (prompts(rep) == [("notifications", B_ORIGIN, False)], f"prompts {prompts(rep)} (B is asked separately)"))
case("perm.once_allows_and_notifies", ["permission allow once", "waitfor 10 window.__np !== undefined"] + async_case("perm.once_allows_and_notifies", """
     const n = new Notification('tern-e2e-hello', {body: 'from B'});
     const ev = await new Promise(r => { n.onshow = () => r('show'); n.onerror = () => r('error'); setTimeout(() => r('none'), 3000); });
     return [window.__np, Notification.permission, ev];"""), eq(["granted", "granted", "show"]))
report_case("perm.notification_delivered", ["wait 0.5"],
            lambda rep: ({"site": "localhost:8791", "title": "tern-e2e-hello"} in rep.get("notifications", [])
                         and not any(e["origin"] == B_ORIGIN for e in rep["site_permissions"]),
                         f"notifications {rep.get('notifications')} stored {rep.get('site_permissions')}"))
case("perm.once_forgotten_on_reload", go(B + "/") + async_case("perm.once_forgotten_on_reload", """
     return [Notification.permission, (await navigator.permissions.query({name: 'notifications'})).state];"""), eq(["default", "prompt"]))
# Dismissing (Escape) answers "deny" to this document (Servo has no "dismissed" answer) but
# stores nothing, so the next page load is asked again.
case("perm.dismiss_denies_without_storing", ["js window.__pv = undefined; navigator.storage.persist().then(v => window.__pv = v);", "wait 1", "permission dismiss",
     "waitfor 10 window.__pv !== undefined", "eval 'E2E\tperm.dismiss_pv\t' + JSON.stringify(window.__pv)"] + go(B + "/") +
     async_case("perm.dismiss_denies_without_storing", """
     return (await navigator.permissions.query({name: 'persistent-storage'})).state;"""), eq("prompt"))
case("perm.dismiss_pv", [], eq(False))
case("perm.reset_asks_again", [f"permission-revoke {A_ORIGIN} notifications"] + go(A + "/") + async_case("perm.reset_asks_again", """
     return [Notification.permission, (await navigator.permissions.query({name: 'notifications'})).state,
             (await navigator.permissions.query({name: 'persistent-storage'})).state];"""), eq(["default", "prompt", "granted"]))
RESTART.append(("perm.decisions_after_restart", go(A + "/") + async_case("perm.decisions_after_restart", """
     return [(await navigator.permissions.query({name: 'persistent-storage'})).state, await navigator.storage.persist(),
             Notification.permission];"""), eq(["granted", True, "default"])))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--binary", default=str(ROOT / "target/release/tern"))
    ap.add_argument("--sandbox", action="store_true", help="force the sandbox (it is the default)")
    ap.add_argument("--no-sandbox", dest="no_sandbox", action="store_true", help="run content processes unsandboxed")
    ap.add_argument("--out")
    ap.add_argument("-k", default="")
    a = ap.parse_args()
    if a.no_sandbox:
        NO_SANDBOX.append("--no-sandbox")

    server = subprocess.Popen([sys.executable, str(ROOT / "tests/e2e/server.py"), "8790", "8791"], stdout=subprocess.PIPE, text=True)
    server.stdout.readline()
    upload = Path(tempfile.mkdtemp()) / "upload.txt"
    upload.write_text("TERN-UPLOAD-CONTENT\n")
    profile = tempfile.mkdtemp(prefix="tern-e2e-")
    folder = Path(tempfile.mkdtemp()) / "e2e-folder"
    (folder / "sub" / "deep").mkdir(parents=True)
    (folder / "a.txt").write_text("a\n")
    (folder / "sub" / "b.txt").write_text("bb\n")
    (folder / "sub" / "deep" / "c.txt").write_text("ccc\n")
    env = {"TERN_TEST_FILE_PICKER": str(upload), "TERN_TEST_FOLDER_PICKER": str(folder), "TERN_CONSOLE": "1"}
    try:
        cases = [c for c in CASES if a.k in c[0]]
        steps = [s for _, st, _ in cases for s in st]
        res1, log1 = run(a.binary, steps, profile, env, a.sandbox)
        restart = [c for c in RESTART if a.k in c[0] or not a.k]
        res2, log2 = run(a.binary, [s for _, st, _ in restart for s in st], profile, env, a.sandbox) if restart else ({}, "")
        res3 = private_leak_check(a.binary, env, a.sandbox) if (not a.k or "private" in a.k) else {}
        iso = [c for c in ISOLATED if a.k in c[0]]
        iso_profile = tempfile.mkdtemp(prefix="tern-e2e-iso-")
        res4, log4 = run(a.binary, [s for _, st, _ in iso for s in st], iso_profile, env, a.sandbox) if iso else ({}, "")
        log2 += "\n===== isolated run =====\n" + log4
        iso_restart = [c for c in ISOLATED_RESTART if a.k in c[0]] if iso else []
        res5, log5 = run(a.binary, [s for _, st, _ in iso_restart for s in st], iso_profile, env, a.sandbox) if iso_restart else ({}, "")
        res4.update(res5)
        iso += iso_restart
        log2 += "\n===== isolated restart run =====\n" + log5
    finally:
        server.terminate()
    rows, failed = [], 0
    private_cases = [
        ("private.session_works", None, eq(True)),
        ("private.no_data_on_disk_after_quit", None,
         lambda r: (not r["marker_files"] and not r["leftover_dirs"], f"leaked: {r}")),
    ] if res3 else []
    for name, _, check in cases + restart + private_cases + iso:
        res = {**res1, **res2, **res3, **res4}
        if name not in res or res[name] == "__NO_RESULT__":
            ok, note = False, "no result (timed out or page failed)"
        else:
            ok, note = check(res[name])
        failed += not ok
        rows.append({"name": name, "status": "PASS" if ok else "FAIL", "detail": "" if ok else note})
    for r in rows:
        print(f"{r['status']:5s} {r['name']:42s} {r['detail'][:150]}")
    print(f"\n{len(rows)} cases: {len(rows) - failed} passed, {failed} failed" + (" (sandboxed content processes)" if a.sandbox else ""))
    if a.out:
        Path(a.out).write_text(json.dumps({"rows": rows, "sandbox": a.sandbox}, indent=1))
    if a.out:
        Path(a.out).with_suffix(".log").write_text(log1 + "\n===== restart run =====\n" + log2)
    crashes = [l for l in (log1 + log2).splitlines() if "panicked" in l or "crashed" in l.lower()]
    if crashes:
        print("\ncrash/panic lines:\n  " + "\n  ".join(crashes[:10]))
    sys.exit(1 if failed else 0)


# --- WebExtensions (MV3): the two sample extensions in tests/extensions/ ------------------
# Isolated profile: install both (consent prompt answered by the driver), then content
# scripts, chrome.storage, runtime messaging, declarativeNetRequest (counted by Shield),
# toolbar action + popup, page isolation, disable/enable.
EXT_DIR = ROOT / "tests/extensions"
NOTES, BLOCKER = "Tern Sample Notes", "Tern Sample Blocker"
ext_of = lambda rep, name: next((e for e in rep["extensions"].get("extensions", []) if e["name"] == name), None)
notes_ready = "document.documentElement.dataset.ternNotesReport !== undefined"


def ext_report_case(name, steps_before, check):
    path = tempfile.mkstemp(suffix=".json")[1]
    REPORTS[name] = path
    isolated(name, steps_before + [f"report {path}"], check)


ext_report_case("ext.install_prompt", [f"ext-install {EXT_DIR / 'notes'}", "wait 0.5"],
                lambda rep: ((rep["extensions"].get("prompt") or {}).get("title") == f"Add “{NOTES}”?"
                             and any("127.0.0.1" in l for l in rep["extensions"]["prompt"]["lines"]), f"prompt {rep['extensions'].get('prompt')}"))
ext_report_case("ext.installed", ["ext-consent yes", f"ext-install {EXT_DIR / 'blocker'}", "wait 0.5", "ext-consent yes", "wait 2"],
                lambda rep: (all(ext_of(rep, n) and ext_of(rep, n)["enabled"] for n in (NOTES, BLOCKER)) and rep["extensions"]["prompt"] is None
                             and ext_of(rep, BLOCKER)["dnr_rules"] == 3,
                             f"extensions {[(e['name'], e['enabled'], e['dnr_rules'], e['errors']) for e in rep['extensions'].get('extensions', [])]} broken {rep['extensions'].get('broken')}"))
isolated("ext.content_script_messaging_storage", go(A + "/") + [f"waitfor 15 {notes_ready}"] + async_case("ext.content_script_messaging_storage", """
     const d = document.documentElement.dataset, r = JSON.parse(d.ternNotesReport);
     return [d.ternNotes, r.reply && r.reply.fromBackground, r.reply && r.reply.visits, typeof (r.reply && r.reply.tabId), r.storedVisits, r.hasTabs,
             getComputedStyle(document.body).outlineStyle, r.replyError || r.storageError || null];"""),
     eq(["loaded", True, 1, "number", 1, False, "solid", None]))
isolated("ext.page_cannot_use_extension_apis", async_case("ext.page_cannot_use_extension_apis", """
     const id = document.documentElement.dataset.ternNotesId;
     const h = {'x-tern-token': 'forged', 'x-tern-call': encodeURIComponent(JSON.stringify({m: 'storage.get', a: ['local', null]}))};
     const forged = await fetch('tern-ext://bridge/call', {headers: h}).then(r => r.text(), e => 'EXC ' + e.name);
     const reg = await fetch('tern-ext://bridge/register', {headers: {'x-tern-boot': 'guess', 'x-tern-call': encodeURIComponent(JSON.stringify({ext: id, url: location.href, top: true}))}})
       .then(r => r.status, e => 'EXC ' + e.name);
     const file = await fetch('chrome-extension://' + id + '/background.js').then(r => r.status, e => 'EXC ' + e.name);
     return [typeof id, typeof window.chrome === 'undefined' || !window.chrome.storage, String(forged).indexOf('"ok":false') >= 0 || String(forged).startsWith('EXC'),
             reg === 403 || String(reg).startsWith('EXC'), file === 404 || String(file).startsWith('EXC')];"""),
     eq(["string", True, True, True, True]))
isolated("ext.dnr_static_dynamic_allow", async_case("ext.dnr_static_dynamic_allow", """
     const f = (q) => fetch('/landed?' + q).then(r => r.status, e => e.name);
     return [await f('ext-block-static'), await f('ext-block-static-allowed'), await f('ext-block-dynamic'), await f('plain')];"""),
     eq(["TypeError", 200, "TypeError", 200]))
ext_report_case("ext.dnr_counted_by_shield", [],
                lambda rep: (rep["tabs"][rep["active_tab"]]["blocked"] >= 2 and rep["extensions"]["dnr_blocked"] >= 2
                             and rep["shield"]["session_blocked"] >= 2,
                             f"tab blocked {rep['tabs'][rep['active_tab']]['blocked']} dnr {rep['extensions']['dnr_blocked']} shield {rep['shield']['session_blocked']}"))
ext_report_case("ext.action_click_and_badge", [f"ext-action {BLOCKER}", "wait 1.5", f"ext-action {BLOCKER}", "wait 1.5"],
                lambda rep: (ext_of(rep, BLOCKER)["badge"] == "2" and ext_of(rep, NOTES)["badge"] == "1" and rep["extensions"]["popup"] is None,
                             f"badges {ext_of(rep, BLOCKER)['badge']!r} {ext_of(rep, NOTES)['badge']!r} popup {rep['extensions']['popup']}"))
isolated("ext.popup", [f"ext-action {NOTES}", "wait 2.5",
                       "ext-popup-js 'E2E\\text.popup\\t' + JSON.stringify([document.getElementById('visits').textContent, typeof chrome.tabs.query, location.protocol])",
                       "wait 0.5", "ext-popup-close"],
         eq(["1", "function", "chrome-extension:"]))
isolated("ext.disabled_does_not_run", [f"ext-disable {NOTES}", f"ext-disable {BLOCKER}", "wait 0.5"] + go(A + "/landed") + ["wait 1.5"] +
         async_case("ext.disabled_does_not_run", """
     const s = await fetch('/landed?ext-block-static').then(r => r.status, e => e.name);
     return [String(document.documentElement.dataset.ternNotes), s];"""), eq(["undefined", 200]))
isolated("ext.reenabled_runs_again", [f"ext-enable {NOTES}", f"ext-enable {BLOCKER}", "wait 1"] + go(A + "/") + [f"waitfor 15 {notes_ready}"] +
         async_case("ext.reenabled_runs_again", """
     const r = JSON.parse(document.documentElement.dataset.ternNotesReport);
     const s = await fetch('/landed?ext-block-static').then(r => r.status, e => e.name);
     return [r.reply && r.reply.visits, r.storedVisits, s];"""), eq([2, 2, "TypeError"]))

# Second launch on the same isolated profile: installed extensions, their storage and their
# dynamic rules are restored.
ISOLATED_RESTART = []
ISOLATED_RESTART.append(("ext.restored_after_restart", ["wait 1"] + go(A + "/") + [f"waitfor 15 {notes_ready}"] +
     async_case("ext.restored_after_restart", """
     const r = JSON.parse(document.documentElement.dataset.ternNotesReport);
     const f = (q) => fetch('/landed?' + q).then(r => r.status, e => e.name);
     return [r.reply && r.reply.visits, await f('ext-block-static'), await f('ext-block-dynamic')];"""), 
     # The restored session reloads the last tab before `go`, so visits is 3 or 4.
     lambda r: (isinstance(r, list) and isinstance(r[0], int) and r[0] >= 3 and r[1:] == ["TypeError", "TypeError"], f"got {r!r}")))

if __name__ == "__main__":
    main()

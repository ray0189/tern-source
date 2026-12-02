#!/usr/bin/env python3
"""Run Tern's feature/compatibility probes against an upstream servoshell build via WebDriver.

Usage: tests/upstream/servoshell_check.py --servoshell PATH [--experimental] [--multiprocess] [--sandbox]
           [--out results.json] [--youtube]

Used by docs/UPSTREAM-AUDIT.md to compare upstream Servo (nightly) with Tern on the same probes.
Needs tests/e2e/server.py (started automatically on :8790/:8791).
"""
import argparse, json, subprocess, sys, tempfile, time, urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
A = "http://127.0.0.1:8790"

FEATURES = """
const c = () => document.createElement('canvas');
return {
  subtle: typeof crypto.subtle, webgl: !!c().getContext('webgl'), webgl2: !!c().getContext('webgl2'),
  indexedDB: typeof indexedDB, IntersectionObserver: typeof IntersectionObserver, ResizeObserver: typeof ResizeObserver,
  MediaSource: typeof MediaSource, getVideoPlaybackQuality: typeof HTMLVideoElement.prototype.getVideoPlaybackQuality,
  mediaCapabilities: typeof navigator.mediaCapabilities, requestMediaKeySystemAccess: typeof navigator.requestMediaKeySystemAccess,
  FontFace: typeof FontFace, adoptedStyleSheets: 'adoptedStyleSheets' in Document.prototype,
  permissions: typeof navigator.permissions, visualViewport: typeof visualViewport, storage: typeof navigator.storage,
  cookieStore: typeof self.cookieStore, serviceWorker: typeof navigator.serviceWorker, Notification: typeof Notification,
  WebSocket: typeof WebSocket, Worker: typeof Worker, SharedWorker: typeof SharedWorker, RTCPeerConnection: typeof RTCPeerConnection,
  clipboard: typeof navigator.clipboard, credentials: typeof navigator.credentials, PublicKeyCredential: typeof PublicKeyCredential,
  WebAssembly: typeof WebAssembly, OffscreenCanvas: typeof OffscreenCanvas, BroadcastChannel: typeof BroadcastChannel,
  CompressionStream: typeof CompressionStream, structuredClone: typeof structuredClone, userActivation: typeof navigator.userActivation,
  userAgent: navigator.userAgent,
};
"""

YOUTUBE_PROBE = """
const v = document.querySelector('video'); const b = [];
if (v) for (let i = 0; i < v.buffered.length; i++) b.push(v.buffered.start(i).toFixed(1) + '-' + v.buffered.end(i).toFixed(1));
const errs = (window.__net || []).filter(e => e.err).map(e => e.err).slice(0, 3);
return {video: !!v, rs: v && v.readyState, t: v && +v.currentTime.toFixed(1), paused: v && v.paused, w: v && v.videoWidth, buffered: b.join(','),
        src: v && String(v.src).slice(0, 30), state: document.getElementById('movie_player') && document.getElementById('movie_player').getPlayerState
        ? document.getElementById('movie_player').getPlayerState() : null, netErrors: errs,
        error: document.querySelector('.ytp-error') ? document.querySelector('.ytp-error').innerText.slice(0, 120) : null};
"""

NET_HOOK = """
window.__net = []; const of = window.fetch;
window.fetch = function (r) { const e = {u: String(r && r.url || r).slice(0, 80)}; __net.push(e);
  return of.apply(this, arguments).then(x => { e.st = x.status; return x; }, err => { e.err = String(err).slice(0, 100); throw err; }); };
"""


class WD:
    def __init__(self, port):
        self.base = f"http://127.0.0.1:{port}"
        self.sid = None

    def call(self, method, path, body=None, timeout=60):
        req = urllib.request.Request(self.base + path, method=method,
                                     data=json.dumps(body).encode() if body is not None else None,
                                     headers={"Content-Type": "application/json"})
        with urllib.request.urlopen(req, timeout=timeout) as r:
            return json.loads(r.read() or b"{}").get("value")

    def start(self):
        for _ in range(60):
            try:
                self.sid = self.call("POST", "/session", {"capabilities": {}})["sessionId"]
                return
            except Exception:
                time.sleep(0.5)
        raise RuntimeError("no WebDriver session")

    def go(self, url):
        self.call("POST", f"/session/{self.sid}/url", {"url": url}, timeout=90)

    def js(self, body, args=()):
        return self.call("POST", f"/session/{self.sid}/execute/sync", {"script": body, "args": list(args)}, timeout=90)

    def click(self, css):
        el = self.call("POST", f"/session/{self.sid}/element", {"using": "css selector", "value": css})
        eid = list(el.values())[0]
        self.call("POST", f"/session/{self.sid}/element/{eid}/click", {})


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--servoshell", required=True)
    ap.add_argument("--experimental", action="store_true")
    ap.add_argument("--multiprocess", action="store_true")
    ap.add_argument("--sandbox", action="store_true")
    ap.add_argument("--youtube", action="store_true")
    ap.add_argument("--out")
    a = ap.parse_args()
    srv = subprocess.Popen([sys.executable, str(ROOT / "tests/e2e/server.py"), "8790", "8791"], stdout=subprocess.PIPE, text=True)
    srv.stdout.readline()
    port = 7317
    args = [a.servoshell, "--webdriver", str(port), "--config-dir", tempfile.mkdtemp(prefix="servoshell-")]
    if a.experimental:
        args.append("--enable-experimental-web-platform-features")
    if a.multiprocess:
        args.append("--multiprocess")
    if a.sandbox:
        args.append("--sandbox")
    log = open(tempfile.mkstemp(suffix=".log")[1], "w")
    shell = subprocess.Popen(args + ["about:blank"], stdout=log, stderr=subprocess.STDOUT)
    out = {"args": args[1:], "features": None, "youtube": None}
    try:
        wd = WD(port)
        wd.start()
        wd.go(A + "/")
        out["features"] = wd.js(FEATURES)
        if a.youtube:
            wd.go("https://www.youtube.com/watch?v=aqz-KE-bpKQ")
            time.sleep(6)
            wd.js(NET_HOOK)
            try:
                wd.click('tp-yt-paper-dialog button[aria-label^="Reject"]')
            except Exception as e:
                out["consent"] = f"no consent dialog ({str(e)[:60]})"
            samples = []
            for _ in range(4):
                time.sleep(15)
                samples.append(wd.js(YOUTUBE_PROBE))
            out["youtube"] = samples
    except Exception as e:
        out["error"] = str(e)[:300]
    finally:
        shell.terminate()
        try:
            shell.wait(10)
        except subprocess.TimeoutExpired:
            shell.kill()
        srv.terminate()
    out["exit"] = shell.returncode
    out["log_tail"] = Path(log.name).read_text(errors="ignore").splitlines()[-8:]
    print(json.dumps(out, indent=1))
    if a.out:
        Path(a.out).write_text(json.dumps(out, indent=1))


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""Deterministic local HTTP server for Tern's core end-to-end tests (tests/e2e/core.py).

Two origins: http://127.0.0.1:PORT (main) and http://localhost:PORT2 (cross-origin peer).
Every endpoint is tiny and records what it received so the test can assert on it.
"""
import gzip, http.server, json, socketserver, sys, threading, time, zlib, urllib.parse

LOG = []  # (path, method, headers) of interesting requests
OFFLINE = [False]  # /sw-offline?on=1 makes /sw/page, /sw/data and /sw/pass fail with 503

SW_SCRIPT = b"""
importScripts('/sw/imported.js');
const CACHE = 'sw-e2e-v1';
self.addEventListener('install', e => {
  e.waitUntil(caches.open(CACHE).then(c => c.addAll(['/sw/page', '/sw/data'])));
});
self.addEventListener('activate', e => { e.waitUntil(self.clients.claim()); });
self.addEventListener('fetch', e => {
  const url = new URL(e.request.url);
  if (url.pathname === '/sw/hello') {
    e.respondWith(new Response('from-sw ' + self.IMPORTED + ' ' + e.request.method + ' ' + (e.clientId ? 'client' : 'noclient'),
                               {headers: {'X-SW': '1'}}));
  } else if (url.pathname === '/sw/page' || url.pathname === '/sw/data') {
    e.respondWith(caches.match(e.request).then(r => r || fetch(e.request)));
  }
});
self.addEventListener('message', e => { e.source.postMessage('echo:' + e.data); });
"""
ONCE_SERVED = set()  # /dl-once keys already served
ONCE_LOCK = threading.Lock()


def page(body, extra_head=""):
    return f"<!doctype html><meta charset=utf-8>{extra_head}<title>e2e</title><body>{body}</body>".encode()


class H(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *a):
        pass

    def send(self, code, body=b"", ctype="text/html; charset=utf-8", headers=()):
        self.send_response(code)
        self.send_header("Content-Type", ctype)
        for k, v in headers:
            self.send_header(k, v)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(body)

    def body(self):
        n = int(self.headers.get("Content-Length") or 0)
        return self.rfile.read(n) if n else b""

    def do_OPTIONS(self):
        LOG.append((self.path, "OPTIONS", dict(self.headers)))
        if self.path.startswith("/cors"):
            self.send(204, b"", headers=[
                ("Access-Control-Allow-Origin", self.headers.get("Origin", "*")),
                ("Access-Control-Allow-Methods", "PUT, POST, GET"),
                ("Access-Control-Allow-Headers", "x-tern-test, content-type"),
            ])
        else:
            self.send(405)

    def do_PUT(self):
        self.do_POST()

    def do_POST(self):
        data = self.body()
        u = urllib.parse.urlparse(self.path)
        LOG.append((u.path, self.command, dict(self.headers)))
        if u.path == "/echo":
            out = {"method": self.command, "ctype": self.headers.get("Content-Type"), "len": len(data),
                   "body": data.decode("latin-1")[:4000]}
            self.send(200, page(f"<pre id=out>{json.dumps(out)}</pre>"))
        elif u.path.startswith("/redirect/"):
            code = int(u.path.rsplit("/", 1)[1])
            self.send(code, b"", headers=[("Location", "/method")])
        elif u.path == "/method":
            self.send(200, page(f"<pre id=out>{self.command} {len(data)}</pre>"))
        elif u.path == "/cookie-page":
            # Navigation target for SameSite checks: the Cookie header it was requested with.
            self.send(200, page(f"<pre id=out>{self.headers.get('Cookie', '')}</pre>"))
        elif u.path.startswith("/cors"):
            self.send(200, json.dumps({"ok": True, "hdr": self.headers.get("x-tern-test")}).encode(), "application/json",
                      headers=[("Access-Control-Allow-Origin", self.headers.get("Origin", "*"))])
        elif u.path == "/dl-post":
            # A form result that is a download: only a POST with the original body gets it.
            self.send(200, b"POST-RESULT:" + data, "text/csv",
                      headers=[("Content-Disposition", 'attachment; filename="post-result.csv"')])
        else:
            self.send(404)

    def do_GET(self):
        u = urllib.parse.urlparse(self.path)
        q = urllib.parse.parse_qs(u.query)
        LOG.append((u.path, "GET", dict(self.headers)))
        p = u.path
        if p == "/":
            self.send(200, page("<h1 id=h>home</h1>"))
        elif p == "/log":
            self.send(200, json.dumps(LOG[-200:]).encode(), "application/json",
                      headers=[("Access-Control-Allow-Origin", "*")])
        elif p == "/set-cookies":
            self.send(200, page("set"), headers=[
                ("Set-Cookie", "persist=1; Max-Age=86400; Path=/"),
                ("Set-Cookie", "session=1; Path=/"),
                ("Set-Cookie", "httponly=1; Max-Age=86400; Path=/; HttpOnly"),
                ("Set-Cookie", "laxc=1; Max-Age=86400; Path=/; SameSite=Lax"),
                ("Set-Cookie", "strictc=1; Max-Age=86400; Path=/; SameSite=Strict"),
            ])
        elif p == "/cookies":
            self.send(200, json.dumps({"cookie": self.headers.get("Cookie", "")}).encode(), "application/json",
                      headers=[("Access-Control-Allow-Origin", self.headers.get("Origin", "*")),
                               ("Access-Control-Allow-Credentials", "true")])
        elif p == "/form":
            self.send(200, page("""
<form id=f1 method=post action=/echo><input name=a value="hello world"><input name=b value="ü&="></form>
<form id=f2 method=post action=/echo enctype=multipart/form-data><input name=t value=x><input id=file type=file name=up></form>
"""))
        elif p.startswith("/redirect/"):
            code = int(p.rsplit("/", 1)[1])
            hops = int(q.get("n", ["1"])[0])
            loc = f"/redirect/{code}?n={hops - 1}" if hops > 1 else "/landed"
            self.send(code, b"", headers=[("Location", loc)])
        elif p == "/redirect-loop":
            self.send(302, b"", headers=[("Location", "/redirect-loop")])
        elif p == "/method":
            self.send(200, page("<pre id=out>GET 0</pre>"))
        elif p == "/landed":
            self.send(200, page("<h1 id=h>landed</h1>"))
        elif p == "/gzip":
            raw = b"gzip-ok " * 1000
            self.send(200, gzip.compress(raw), "text/plain", headers=[("Content-Encoding", "gzip")])
        elif p == "/frames-parent":
            # Parent page: a named same-origin frame plus a cross-origin child that looks it up.
            other = q.get("child", [""])[0]
            self.send(200, page(f"""<iframe name=target src="/"></iframe><iframe src="{other}/frames-child"></iframe>
<script>window.result = null; addEventListener('message', e => {{ window.result = e.data; }});</script>"""))
        elif p == "/cookie-page":
            self.send(200, page(f"<pre id=out>{self.headers.get('Cookie', '')}</pre>"))
        elif p == "/frame-parent":
            # Parent page embedding ?src=<url>; the child's postMessage lands in window.result.
            src = q.get("src", [""])[0]
            self.send(200, page(f"""<iframe src="{src}"></iframe>
<script>window.result = null; addEventListener('message', e => {{ window.result = e.data; }});</script>"""))
        elif p == "/tp-frame":
            # Third-party frame: what it sees in document.cookie and the Cookie header, then tries to set one.
            seen = self.headers.get("Cookie", "")
            self.send(200, page(f"""<script>
const before = document.cookie; document.cookie = 'fromframe=1; Path=/; Max-Age=600';
parent.postMessage([before, {json.dumps(seen)}, document.cookie], '*');
</script>"""))
        elif p == "/perm-parent":
            # A cross-origin iframe asks for a permission its top-level page may already hold.
            other = q.get("child", [""])[0]
            self.send(200, page(f"""<iframe src="{other}/perm-child"></iframe>
<script>window.result = null; addEventListener('message', e => {{ window.result = e.data; }});</script>"""))
        elif p == "/perm-child":
            self.send(200, page("""<script>
(async () => { const q = (await navigator.permissions.query({name: 'persistent-storage'})).state;
  const p = await navigator.storage.persist(); parent.postMessage([q, p], '*'); })();
</script>"""))
        elif p == "/frames-child":
            self.send(200, page("""<script>
let r; try { const w = parent.frames['target']; r = w ? 'found ' + (w === parent.frames[0]) : 'missing'; }
catch (e) { r = 'EXC ' + e.name; }
let n; try { n = parent.frames.length; } catch (e) { n = 'EXC ' + e.name; }
let i; try { i = String(parent.frames[0] && 'ok'); } catch (e) { i = 'EXC ' + e.name; } parent.postMessage(r + ' len=' + n + ' idx=' + i, '*');
</script>"""))
        elif p == "/deflate":
            raw = b"deflate-ok " * 1000
            self.send(200, zlib.compress(raw), "text/plain", headers=[("Content-Encoding", "deflate")])
        elif p == "/stream":
            # Chunked response delivered over ~1.5 s: the page must see chunks before the end.
            self.send_response(200)
            self.send_header("Content-Type", "text/plain")
            self.send_header("Transfer-Encoding", "chunked")
            self.end_headers()
            for i in range(5):
                chunk = f"chunk{i};".encode()
                self.wfile.write(f"{len(chunk):x}\r\n".encode() + chunk + b"\r\n")
                self.wfile.flush()
                time.sleep(0.3)
            self.wfile.write(b"0\r\n\r\n")
        elif p == "/sse":
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Cache-Control", "no-cache")
            self.send_header("Connection", "close")
            self.end_headers()
            for i in range(3):
                self.wfile.write(f"data: msg{i}\n\n".encode())
                self.wfile.flush()
                time.sleep(0.2)
            self.close_connection = True
        elif p == "/csp":
            self.send(200, page("<script>window.inline_ran = true</script><script src=/csp-ext.js></script>"),
                      headers=[("Content-Security-Policy", "script-src 'self'")])
        elif p == "/csp-ext.js":
            self.send(200, b"window.external_ran = true;", "text/javascript")
        elif p == "/auth":
            if self.headers.get("Authorization") == "Basic dGVybjp0ZXN0":  # tern:test
                self.send(200, page("<h1 id=h>authorized</h1>"))
            else:
                self.send(401, page("denied"), headers=[("WWW-Authenticate", 'Basic realm="e2e"')])
        elif p == "/cache":
            self.send(200, f"v{time.time()}".encode(), "text/plain", headers=[("Cache-Control", "max-age=300"), ("ETag", '"e1"')])
        elif p == "/opener":
            self.send(200, page("<button id=open style='width:200px;height:80px' onclick=\"window.w = window.open('/close-me')\">open</button>"
                                "<button id=fs style='width:200px;height:80px' onclick='document.documentElement.requestFullscreen().then(() => window.fsok = 1, e => window.fsok = String(e))'>fs</button>"))
        elif p == "/close-me":
            self.send(200, page("<button id=b style='width:200px;height:80px' onclick='window.close()'>close</button>"))
        elif p == "/worker.js":
            self.send(200, b"onmessage = e => postMessage(e.data * 2);", "text/javascript")
        elif p == "/sw/sw.js":
            # Service worker for the sw.* e2e cases: precache on install, claim on activate,
            # synthesize /sw/hello, cache-first for precached URLs, network for the rest.
            self.send(200, SW_SCRIPT, "text/javascript")
        elif p == "/sw/imported.js":
            self.send(200, b"self.IMPORTED = 'imported-ok';", "text/javascript")
        elif p == "/sw-offline":
            OFFLINE[0] = q.get("on", ["1"])[0] == "1"
            self.send(200, b"offline=" + str(OFFLINE[0]).encode(), "text/plain")
        elif p in ("/sw/page", "/sw/data", "/sw/pass"):
            if OFFLINE[0]:
                self.send(503, b"server offline", "text/plain")
            elif p == "/sw/page":
                self.send(200, page("<h1 id=h>sw page</h1>"))
            elif p == "/sw/data":
                self.send(200, b"precached-data", "text/plain")
            else:
                self.send(200, b"from-network", "text/plain")
        elif p == "/dl-post":
            self.send(405, page("GET is not allowed here"))
        elif p == "/dl-form":
            self.send(200, page('<form id=f method=post action=/dl-post><input name=q value="tern post"></form>'))
        elif p == "/dl-once":
            # One-time URL: the file is served to the first request only.
            key = q.get("k", [""])[0]
            with ONCE_LOCK:
                first = key not in ONCE_SERVED
                ONCE_SERVED.add(key)
            if first:
                self.send(200, f"ONCE-{key}".encode() * 1000, "application/octet-stream",
                          headers=[("Content-Disposition", 'attachment; filename="once.bin"')])
            else:
                self.send(410, page("already used"))
        elif p == "/dir-form":
            self.send(200, page("<form id=f method=post action=/echo enctype=multipart/form-data>"
                                "<input id=dir type=file name=d webkitdirectory></form>"))
        elif p == "/slow":
            time.sleep(float(q.get("s", ["5"])[0]))
            self.send(200, b"slow", "text/plain")
        else:
            self.send(404, page("not found"))


class TS(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    allow_reuse_address = True


def main():
    ports = [int(x) for x in sys.argv[1:3]] or [8790, 8791]
    servers = [TS(("127.0.0.1", ports[0]), H), TS(("127.0.0.1", ports[1]), H)]
    for s in servers:
        threading.Thread(target=s.serve_forever, daemon=True).start()
    print("ready", flush=True)
    threading.Event().wait()


if __name__ == "__main__":
    main()

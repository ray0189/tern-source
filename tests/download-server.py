#!/usr/bin/env python3
"""Local HTTP server for the downloads end-to-end test (tests/downloads-e2e.sh).

Routes:
  /                 page with links that exercise each download path
  /files/report.pdf application/pdf: Servo cannot display it -> "unsupported type" download
  /files/notes.txt  text/plain: displayable, only a download via <a download>
  /attach           text/html with Content-Disposition: attachment -> download, not render
  /private.bin      403 unless the request carries the cookie the page set (session handoff)
  /next.html        an ordinary page, to check normal navigation still works
"""
import http.server
import sys

PDF = b"%PDF-1.4\n% Tern download test\n" + bytes(range(256)) * 64 + b"\n%%EOF\n"
PAGE = b"""<!doctype html><meta charset=utf-8><title>Downloads test</title>
<body style="background:#204060">
<script>document.cookie = "tern_session=s3cret; path=/";</script>
<a id=pdf href="/files/report.pdf">PDF</a>
<a id=attr href="/files/notes.txt" download="renamed notes.txt">notes</a>
<a id=attach href="/attach">attachment</a>
<a id=cookie href="/private.bin">cookie</a>
<a id=next href="/next.html">next</a>
</body>"""


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def send(self, status, body, headers):
        self.send_response(status)
        for k, v in headers.items():
            self.send_header(k, v)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        path = self.path.split("?")[0]
        if path in ("/", "/index.html"):
            self.send(200, PAGE, {"Content-Type": "text/html; charset=utf-8"})
        elif path == "/next.html":
            self.send(200, b"<!doctype html><title>Next page</title><p>next", {"Content-Type": "text/html"})
        elif path == "/files/report.pdf":
            self.send(200, PDF, {"Content-Type": "application/pdf"})
        elif path == "/files/notes.txt":
            self.send(200, b"plain text notes\n", {"Content-Type": "text/plain"})
        elif path == "/attach":
            self.send(200, b"<html>saved, not shown</html>", {
                "Content-Type": "text/html",
                "Content-Disposition": "attachment; filename=\"attached page.html\"",
            })
        elif path == "/private.bin":
            if "tern_session=s3cret" in (self.headers.get("Cookie") or ""):
                self.send(200, b"secret payload", {
                    "Content-Type": "application/octet-stream",
                    "Content-Disposition": "attachment; filename*=UTF-8''priv%C3%A9.bin",
                })
            else:
                self.send(403, b"no cookie", {"Content-Type": "text/plain"})
        else:
            self.send(404, b"not found", {"Content-Type": "text/plain"})

    def log_message(self, fmt, *args):
        sys.stderr.write("download-server: " + (fmt % args) + "\n")


if __name__ == "__main__":
    port = int(sys.argv[1]) if len(sys.argv) > 1 else 8766
    http.server.ThreadingHTTPServer(("127.0.0.1", port), Handler).serve_forever()

#!/usr/bin/env bash
# End-to-end test for downloads: drives the real browser against tests/download-server.py.
#
#   tests/downloads-e2e.sh [path/to/tern] [extra tern args...]
#
# Checks that (1) an undisplayable type, (2) <a download>, (3) Content-Disposition: attachment
# and (4) a cookie-protected attachment are all saved with the right names and bytes, that the
# page stays put while doing so, that ordinary navigation still works, and that the downloads
# are recorded in the profile database. On Linux without a display it uses xvfb-run.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
tern="${1:-$here/../target/release/tern}"
shift || true
work="$(mktemp -d "${TMPDIR:-/tmp}/tern-dl-e2e.XXXXXX")"
port="${TERN_TEST_PORT:-8766}"
base="http://127.0.0.1:$port"

python3 -I "$here/download-server.py" "$port" 2>"$work/server.log" &
server=$!
trap 'kill $server 2>/dev/null || true' EXIT
for _ in $(seq 50); do curl -sf "$base/" >/dev/null 2>&1 && break; sleep 0.1; done

cat >"$work/script.txt" <<EOF
download-dir $work/downloads
go $base/
wait 3
js document.getElementById('pdf').click()
wait 2
js document.getElementById('attr').click()
wait 2
js document.getElementById('attach').click()
wait 2
js document.getElementById('cookie').click()
wait 3
report $work/during.json
panel downloads
wait 1
screenshot $work/downloads-panel.ppm
js document.getElementById('next').click()
wait 3
report $work/after.json
quit
EOF

run=("$tern" --profile "$work/profile" "$@")
if [[ "$(uname)" == Linux && -z "${DISPLAY:-}" ]]; then
  run=(xvfb-run -a -s "-screen 0 1280x900x24" "${run[@]}")
fi
to=(); command -v timeout >/dev/null && to=(timeout 120)  # macOS has no timeout(1) by default
TERN_TEST_SCRIPT="$work/script.txt" ${to[@]+"${to[@]}"} "${run[@]}" >"$work/tern.log" 2>&1 || {
  echo "tern exited with $?"; tail -30 "$work/tern.log"; exit 1; }

python3 -I - "$work" "$base" <<'EOF'
import json, os, sqlite3, sys
work, base = sys.argv[1], sys.argv[2]
during = json.load(open(f"{work}/during.json"))
after = json.load(open(f"{work}/after.json"))
dl = os.path.join(work, "downloads")
failures = []
def check(cond, msg):
    print(("ok   " if cond else "FAIL ") + msg)
    if not cond:
        failures.append(msg)

expected = {
    "report.pdf": None,
    "renamed notes.txt": b"plain text notes\n",
    "attached page.html": b"<html>saved, not shown</html>",
    "privé.bin": b"secret payload",
}
items = {d["filename"]: d for d in during["downloads"]}
for name, body in expected.items():
    d = items.get(name)
    check(d is not None and d["state"] == "completed", f"{name}: completed ({d and d['state']}, {d and d['error']})")
    path = os.path.join(dl, name)
    check(os.path.isfile(path), f"{name}: file exists")
    if body is not None and os.path.isfile(path):
        check(open(path, "rb").read() == body, f"{name}: content matches")
pdf = os.path.join(dl, "report.pdf")
check(os.path.isfile(pdf) and open(pdf, "rb").read().startswith(b"%PDF-1.4"), "report.pdf: is the PDF")
check(not any(f.endswith(".part") for f in os.listdir(dl)), "no .part files left")
check(len(during["downloads"]) == 4, f"exactly 4 downloads ({len(during['downloads'])})")

tab = during["tabs"][during["active_tab"]]
check(tab["url"] == base + "/", f"page stayed put while downloading ({tab['url']})")
check(tab["title"] == "Downloads test", f"page title intact ({tab['title']})")
check(not tab["loading"], "tab is not stuck loading")
tab = after["tabs"][after["active_tab"]]
check(tab["url"] == base + "/next.html" and tab["title"] == "Next page", f"normal navigation still works ({tab['url']})")

db = sqlite3.connect(os.path.join(work, "profile", "places.sqlite"))
rows = db.execute("SELECT filename, state, received_bytes FROM downloads").fetchall()
check(sorted(r[0] for r in rows) == sorted(expected), f"downloads recorded in places.sqlite: {rows}")
check(all(r[1] == "completed" for r in rows), "recorded as completed")

print(f"\n{len(failures)} failure(s); artefacts in {work}")
sys.exit(1 if failures else 0)
EOF

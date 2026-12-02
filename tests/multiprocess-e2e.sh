#!/usr/bin/env bash
# End-to-end test for process isolation (Servo multiprocess).
#
#   tests/multiprocess-e2e.sh [path/to/tern] [extra tern args, e.g. --sandbox]
#
# Opens two sites in two tabs, checks they run in separate `tern --content-process` children,
# kills the first site's content process, and checks that the browser survives, the other tab
# is untouched, the killed tab reports a crash, and reloading it recovers. On Linux without a
# display it uses xvfb-run.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
tern="$(cd "$(dirname "${1:-$here/../target/release/tern}")" && pwd)/$(basename "${1:-tern}")"
shift || true
work="$(mktemp -d "${TMPDIR:-/tmp}/tern-mp-e2e.XXXXXX")"
p1="${TERN_TEST_PORT:-8768}"; p2=$((p1 + 1))

mkdir -p "$work/a" "$work/b"
echo '<!doctype html><title>Site A</title><body style="background:#a00">A<script>document.title="Site A ok"</script>' >"$work/a/index.html"
echo '<!doctype html><title>Site B</title><body style="background:#0a0">B<script>document.title="Site B ok"</script>' >"$work/b/index.html"
python3 -I -m http.server "$p1" --bind 127.0.0.1 --directory "$work/a" >/dev/null 2>&1 & s1=$!
python3 -I -m http.server "$p2" --bind 127.0.0.1 --directory "$work/b" >/dev/null 2>&1 & s2=$!
trap 'kill $s1 $s2 2>/dev/null || true' EXIT
sleep 0.5

# Site A and site B on different ports are different origins (and, for Servo, different
# event loops). `localhost` vs `127.0.0.1` makes them different sites as well.
cat >"$work/script.txt" <<EOF
go http://127.0.0.1:$p1/
wait 3
newtab http://localhost:$p2/
wait 3
report $work/before.json
wait 4
report $work/killed.json
tab 0
reload
wait 3
report $work/detected.json
reload
wait 4
report $work/after.json
quit
EOF

cat >"$work/run.sh" <<EOF
#!/usr/bin/env bash
TERN_TEST_SCRIPT="$work/script.txt" "$tern" --profile "$work/profile" $* >"$work/tern.log" 2>&1 &
tern_pid=\$!
sleep 6.5
# pgrep -P works on Linux and macOS (ps --ppid is Linux-only).
for c in \$(pgrep -P \$tern_pid); do ps -o pid=,args= -p \$c; done | grep -- --content-process | sort -n >"$work/children.txt" || true
# The first content process was spawned for the first tab (site A).
victim=\$(head -1 "$work/children.txt" | awk '{print \$1}')
[ -n "\$victim" ] && kill -9 "\$victim" && echo "\$victim" >"$work/victim.txt"
wait \$tern_pid
echo \$? >"$work/exit.txt"
EOF
chmod +x "$work/run.sh"
to=(); command -v timeout >/dev/null && to=(timeout 120)  # macOS has no timeout(1) by default
if [[ "$(uname)" == Linux && -z "${DISPLAY:-}" ]]; then
  ${to[@]+"${to[@]}"} xvfb-run -a -s "-screen 0 1280x900x24" "$work/run.sh"
else
  ${to[@]+"${to[@]}"} "$work/run.sh"
fi

python3 -I - "$work" <<'EOF'
import json, sys
work = sys.argv[1]
failures = []
def check(cond, msg):
    print(("ok   " if cond else "FAIL ") + msg)
    if not cond:
        failures.append(msg)
children = [l for l in open(f"{work}/children.txt").read().splitlines() if l.strip()]
check(len(children) >= 2, f"{len(children)} content processes for 2 sites")
check(open(f"{work}/exit.txt").read().strip() == "0", "browser survived the kill and quit with status 0")
log = open(f"{work}/tern.log").read()
check("multiprocess" in log, "started in multiprocess mode")
before = json.load(open(f"{work}/before.json"))
check([t["title"] for t in before["tabs"]] == ["Site A ok", "Site B ok"], f"both sites ran script: {[t['title'] for t in before['tabs']]}")
killed = json.load(open(f"{work}/killed.json"))
a, b = killed["tabs"]
# Servo 0.8 notices a dead content process only when it next sends it a message.
check(b["crashed"] is None and b["title"] == "Site B ok", "other tab unaffected after the kill")
detected = json.load(open(f"{work}/detected.json"))
a, b = detected["tabs"]
check(a["crashed"] is not None, f"killed tab reports a crash on next use: {a['crashed']!r}")
check(b["crashed"] is None and b["title"] == "Site B ok", "other tab still unaffected")
after = json.load(open(f"{work}/after.json"))
a = after["tabs"][0]
check(a["crashed"] is None and a["title"] == "Site A ok", f"reload recovers the crashed tab: {a['title']!r}, crashed={a['crashed']!r}")
print(f"\n{len(failures)} failure(s); artefacts in {work}")
sys.exit(1 if failures else 0)
EOF

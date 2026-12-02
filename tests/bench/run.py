#!/usr/bin/env python3
"""Tern benchmark: startup, page load, scrolling and memory on real sites.

Usage: tests/bench/run.py [--binary PATH] [--runs 3] [--out docs/BENCHMARK.md]

Every measurement runs a fresh profile with the default settings (Shield on, sandboxed
content processes). Memory is the resident size of the browser process plus all its content
processes, sampled after the tabs have settled; it double-counts shared system libraries, so
it overstates the true footprint a little.
"""
import argparse, os, platform, re, statistics, subprocess, tempfile, time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
LOAD_SITES = [
    "https://en.wikipedia.org/wiki/Rust_(programming_language)",
    "https://github.com/servo/servo",
    "https://www.google.com/search?q=weather&hl=en",
    "https://www.bbc.co.uk/news",
    "https://news.ycombinator.com/",
    "https://www.amazon.co.uk/",
]
SCROLL_SITES = LOAD_SITES[:4]
TABS = LOAD_SITES[:5] + [
    "https://www.youtube.com/",
    "https://www.reddit.com/r/rust/",
    "https://www.apple.com/",
    "https://developer.mozilla.org/en-US/docs/Web/CSS",
    "https://www.npmjs.com/package/react",
]


def run(binary, steps, timeout=180):
    path = Path(tempfile.mkstemp(suffix=".txt")[1])
    path.write_text("\n".join(steps + ["quit"]))
    env = dict(os.environ, TERN_TEST_SCRIPT=str(path))
    p = subprocess.run([binary, "--profile", tempfile.mkdtemp(prefix="tern-bench-")], env=env,
                       capture_output=True, text=True, timeout=timeout)
    return p.stderr + p.stdout


def evals(out, tag):
    return [line.split(f"tern-eval: {tag} ", 1)[1] for line in out.splitlines() if line.startswith(f"tern-eval: {tag} ")]


def startup(binary, runs):
    times = []
    for _ in range(runs):
        out = run(binary, ["wait 1"])
        m = re.search(r"first frame after (\d+) ms", out)
        if m:
            times.append(int(m.group(1)))
    return times


def page_loads(binary, runs):
    results = {}
    for url in LOAD_SITES:
        samples = []
        for _ in range(runs):
            out = run(binary, [f"go {url}", "waitfor 45 document.readyState === 'complete'", "wait 1",
                               "eval 'L ' + (() => { const n = performance.getEntriesByType('navigation')[0];"
                               " if (n) return Math.round(n.loadEventEnd || n.domComplete) + ' ' + Math.round(n.domContentLoadedEventEnd);"
                               " const t = performance.timing; return (t.loadEventEnd - t.navigationStart) + ' ' + (t.domContentLoadedEventEnd - t.navigationStart); })()"])
            for v in evals(out, "L"):
                load, dcl = (int(x) for x in v.split())
                if load > 0:
                    samples.append((load, dcl))
        results[url] = samples
    return results


def scrolling(binary):
    results = {}
    for url in SCROLL_SITES:
        out = run(binary, [f"go {url}", "waitfor 45 document.readyState === 'complete'", "wait 4",
                           "js window.__f = []; (() => { let last = performance.now(); const t0 = last; const step = (t) => { window.__f.push(t - last); last = t; window.scrollBy(0, 6); if (t - t0 < 3000 && scrollY + innerHeight < document.documentElement.scrollHeight - 10) requestAnimationFrame(step); else window.__done = 1; }; requestAnimationFrame(step); })()",
                           "waitfor 10 window.__done === 1",
                           "eval 'S ' + (() => { const f = window.__f.slice(1).sort((a,b)=>a-b); const n = f.length; return [n, (f.reduce((a,b)=>a+b,0)/n).toFixed(1), f[Math.floor(n*0.95)].toFixed(1), f.filter(x => x > 25).length].join(' '); })()"])
        v = evals(out, "S")
        results[url] = v[0].split() if v else None
    return results


def tern_rss_mb(browser_pid):
    ps = subprocess.run(["ps", "-axo", "pid,ppid,rss,command"], capture_output=True, text=True).stdout
    total = 0
    for line in ps.splitlines()[1:]:
        parts = line.split(None, 3)
        if len(parts) < 4:
            continue
        pid, ppid, rss, cmd = int(parts[0]), int(parts[1]), int(parts[2]), parts[3]
        if pid == browser_pid or (ppid == browser_pid and "--content-process" in cmd):
            total += rss
    return total / 1024


def memory(binary, counts=(1, 5, 10)):
    results = {}
    for n in counts:
        steps = [f"go {TABS[0]}", "wait 6"]
        for url in TABS[1:n]:
            steps += [f"newtab {url}", "wait 6"]
        steps += ["wait 60"]
        path = Path(tempfile.mkstemp(suffix=".txt")[1])
        path.write_text("\n".join(steps + ["quit"]))
        env = dict(os.environ, TERN_TEST_SCRIPT=str(path))
        p = subprocess.Popen([binary, "--profile", tempfile.mkdtemp(prefix="tern-bench-")], env=env,
                             stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        time.sleep(6 * n + 25)  # tabs loaded and settled
        samples = []
        for _ in range(5):
            samples.append(tern_rss_mb(p.pid))
            time.sleep(2)
        p.terminate()
        try:
            p.wait(20)
        except subprocess.TimeoutExpired:
            p.kill()
        results[n] = statistics.median(samples)
        time.sleep(3)
    return results


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--binary", default=str(ROOT / "target/release/tern"))
    ap.add_argument("--runs", type=int, default=3)
    ap.add_argument("--out", default=str(ROOT / "docs/BENCHMARK.md"))
    a = ap.parse_args()
    machine = subprocess.run(["sysctl", "-n", "machdep.cpu.brand_string"], capture_output=True, text=True).stdout.strip()
    mem_gb = int(subprocess.run(["sysctl", "-n", "hw.memsize"], capture_output=True, text=True).stdout) / 2**30
    print("startup...", flush=True)
    st = startup(a.binary, a.runs)
    print("page loads...", flush=True)
    pl = page_loads(a.binary, a.runs)
    print("scrolling...", flush=True)
    sc = scrolling(a.binary)
    print("memory...", flush=True)
    mem = memory(a.binary)

    lines = ["# Tern benchmark", "",
             f"Measured {time.strftime('%Y-%m-%d')} on {machine}, {mem_gb:.0f} GB RAM, macOS {platform.mac_ver()[0]}, "
             f"release build, default settings (Shield on, sandboxed content processes), fresh profile per run, "
             f"home internet connection. Script: `tests/bench/run.py`.", "",
             "## Startup", "",
             f"Launch to first frame: median **{statistics.median(st):.0f} ms** ({', '.join(map(str, st))} ms).", "",
             "## Page load (median of %d, fresh profile, no cache)" % a.runs, "",
             "| Site | Load event | DOMContentLoaded |", "|---|---|---|"]
    for url, s in pl.items():
        host = url.split("/")[2]
        if s:
            lines.append(f"| {host} | {statistics.median(x[0] for x in s):.0f} ms | {statistics.median(x[1] for x in s):.0f} ms |")
        else:
            lines.append(f"| {host} | n/a | n/a |")
    lines += ["", "Network-bound: these include DNS, TLS and server time on a home connection.", "",
              "## Scrolling (3 s of scrolling, 6 px per frame, 60 Hz display)", "",
              "| Site | Frames | Mean frame | 95th percentile | Frames > 25 ms |", "|---|---|---|---|---|"]
    for url, v in sc.items():
        host = url.split("/")[2]
        lines.append(f"| {host} | {v[0]} | {v[1]} ms | {v[2]} ms | {v[3]} |" if v else f"| {host} | n/a | | | |")
    lines += ["", "## Memory", "",
              "Resident memory of the browser process plus its content processes after the tabs settled "
              "(median of 5 samples). Resident size counts shared system libraries once per process, so the "
              "real footprint is lower.", "", "| Tabs | Memory |", "|---|---|"]
    for n, mb in mem.items():
        lines.append(f"| {n} | {mb:.0f} MB |")
    lines += ["", f"Tabs used: {', '.join(u.split('/')[2] for u in TABS)} (first N).", ""]
    Path(a.out).write_text("\n".join(lines))
    print("\n".join(lines))


if __name__ == "__main__":
    main()

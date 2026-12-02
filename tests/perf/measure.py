#!/usr/bin/env python3
"""Measure Tern's resource use: startup, idle CPU, memory, threads, processes, recovery.

Usage: tests/perf/measure.py [--binary PATH] [--sandbox] [--out results.json]

Scenario (one browser process tree, sampled with `ps` every second):
  start page idle (20 s) -> static page (Wikipedia article) idle (20 s) -> heavy page
  (YouTube watch) for 30 s -> close that tab, back to start page, idle (20 s).
CPU is computed from cumulative CPU time (ps `time`) of the browser and all its child
processes between samples (macOS `%cpu` is a decaying average and lags badly).
"""
import argparse, json, os, re, statistics, subprocess, sys, tempfile, threading, time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


def tree(root_pid):
    out = subprocess.run(["ps", "-A", "-o", "pid=,ppid=,rss=,time=,comm="], capture_output=True, text=True).stdout
    rows = []
    for l in out.splitlines():
        f = l.split(None, 4)
        if len(f) < 5:
            continue
        t = f[3].replace("-", ":").split(":")  # [[dd-]hh:]mm:ss.ss
        secs = 0.0
        for part in t:
            secs = secs * 60 + float(part)
        rows.append((f[0], f[1], f[2], secs, f[4]))
    kids = {}
    for pid, ppid, rss, cpu, comm in rows:
        kids.setdefault(int(ppid), []).append((int(pid), int(rss), float(cpu), comm))
    found, stack = [], [root_pid]
    for pid, ppid, rss, cpu, comm in rows:
        if int(pid) == root_pid:
            found.append((int(pid), int(rss), float(cpu), comm))
    while stack:
        p = stack.pop()
        for c in kids.get(p, []):
            found.append(c)
            stack.append(c[0])
    return found


def threads(pids):
    n = 0
    for p in pids:
        out = subprocess.run(["ps", "-M", "-p", str(p)], capture_output=True, text=True).stdout
        n += max(0, len(out.splitlines()) - 1)
    return n


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--binary", default=str(ROOT / "target/release/tern"))
    ap.add_argument("--sandbox", action="store_true", help="force the sandbox (it is the default)")
    ap.add_argument("--no-sandbox", dest="no_sandbox", action="store_true", help="run content processes unsandboxed")
    ap.add_argument("--out")
    a = ap.parse_args()
    phases = [("start-idle", 20), ("static-page", 20), ("heavy-page", 30), ("after-close", 20)]
    script = [
        "wait 20",
        "go https://en.wikipedia.org/wiki/Web_browser", "wait 20",
        "newtab https://www.youtube.com/watch?v=aqz-KE-bpKQ", "wait 30",
        "close", "tab 0", "go about:blank", "wait 20", "quit"]
    sp = Path(tempfile.mkstemp(suffix=".txt")[1])
    sp.write_text("\n".join(script))
    env = dict(os.environ, TERN_TEST_SCRIPT=str(sp))
    args = [a.binary, "--profile", tempfile.mkdtemp(prefix="tern-perf-")] + (["--sandbox"] if a.sandbox else []) + (["--no-sandbox"] if a.no_sandbox else [])
    t0 = time.time()
    proc = subprocess.Popen(args, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    log = []
    threading.Thread(target=lambda: log.extend(proc.stdout), daemon=True).start()
    samples, prev = [], None
    while proc.poll() is None:
        t = tree(proc.pid)
        now = time.time()
        if t:
            pids = [x[0] for x in t]
            cpu_s = sum(x[2] for x in t)
            cpu = 100.0 * (cpu_s - prev[1]) / (now - prev[0]) if prev else 0.0
            prev = (now, cpu_s)
            samples.append({"t": now - t0, "rss_mb": sum(x[1] for x in t) / 1024, "cpu": max(cpu, 0.0),
                            "procs": len(t), "threads": threads(pids) if len(samples) % 5 == 0 else None})
        time.sleep(1)
    text = "".join(log)
    m = re.search(r"window \+ engine up in (\d+) ms", text)
    f = re.search(r"first frame after (\d+) ms", text)
    res = {"startup_engine_ms": int(m.group(1)) if m else None, "first_frame_ms": int(f.group(1)) if f else None, "phases": {}}
    edges, t = [], 0.0
    for name, dur in phases:
        edges.append((name, t + 3, t + dur))  # skip the first 3 s of each phase (navigation)
        t += dur
    for name, lo, hi in edges:
        ss = [s for s in samples if lo <= s["t"] < hi]
        if not ss:
            continue
        th = [s["threads"] for s in ss if s["threads"] is not None]
        res["phases"][name] = {
            "cpu_pct_median": round(statistics.median(s["cpu"] for s in ss), 1),
            "cpu_pct_max": round(max(s["cpu"] for s in ss), 1),
            "rss_mb_max": round(max(s["rss_mb"] for s in ss)),
            "rss_mb_end": round(ss[-1]["rss_mb"]),
            "processes": max(s["procs"] for s in ss),
            "threads": max(th) if th else None,
        }
    res["exit_code"] = proc.returncode
    print(json.dumps(res, indent=1))
    if a.out:
        Path(a.out).write_text(json.dumps({"result": res, "samples": samples}, indent=1))


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""Compare two WPT runs from tests/wpt/run.py: per-area deltas and every regression.

Usage: tests/wpt/compare.py BEFORE_LABEL AFTER_LABEL [--markdown]
Reads tests/wpt/results/<label>-*.json. A regression is a subtest that PASSed before and does
not now, or a file whose harness status went from OK to anything else. Files present in only
one run are listed, never silently dropped.
"""
import glob, json, sys
from collections import defaultdict
from pathlib import Path, PurePosixPath

R = Path(__file__).resolve().parent / "results"
before_l, after_l = sys.argv[1], sys.argv[2]
md = "--markdown" in sys.argv


def load(label):
    files = {}
    for p in sorted(glob.glob(str(R / f"{label}-[0-9]*.json"))):
        files.update(json.load(open(p))["files"])
    return files


def area(u):
    parts = PurePosixPath(u).parts
    return "/".join(parts[:2]) if len(parts) > 2 else parts[0]


B, A = load(before_l), load(after_l)
agg = defaultdict(lambda: [0, 0, 0, 0, 0, 0])  # files, b_pass, a_pass, b_total, a_total, crash_delta
regress_sub, regress_file, improve_file = [], [], []
for u in sorted(set(B) | set(A)):
    b, a = B.get(u), A.get(u)
    g = agg[area(u)]
    g[0] += 1
    bt = {n: s for n, s, _ in (b or {}).get("tests", [])}
    at = {n: s for n, s, _ in (a or {}).get("tests", [])}
    g[1] += sum(s == "PASS" for s in bt.values())
    g[2] += sum(s == "PASS" for s in at.values())
    g[3] += len(bt)
    g[4] += len(at)
    bs, as_ = (b or {}).get("status", "MISSING"), (a or {}).get("status", "MISSING")
    g[5] += (as_ in ("CRASH", "HANG")) - (bs in ("CRASH", "HANG"))
    if bs == "OK" and as_ != "OK":
        regress_file.append((u, bs, as_))
    if bs != "OK" and as_ == "OK":
        improve_file.append((u, bs, as_))
    for n, s in bt.items():
        if s == "PASS" and at.get(n) != "PASS" and as_ == "OK":
            regress_sub.append((u, n, at.get(n, "MISSING")))

rows = sorted(agg.items())
tot = [sum(v[i] for _, v in rows) for i in range(6)]
hdr = ["area", "files", "pass before", "pass after", "delta", "subtests before", "subtests after", "crash delta"]
line = lambda k, v: [k, str(v[0]), str(v[1]), str(v[2]), f"{v[2] - v[1]:+d}", str(v[3]), str(v[4]), f"{v[5]:+d}"]
if md:
    print("| " + " | ".join(hdr) + " |\n|" + "---|" * len(hdr))
    for k, v in rows:
        if v[1] != v[2] or v[5]:
            print("| " + " | ".join(line(k, v)) + " |")
    print("| " + " | ".join(line("**TOTAL**", tot)) + " |")
else:
    for k, v in rows:
        if v[1] != v[2] or v[5]:
            print("  ".join(x.ljust(12) for x in line(k, v)))
    print("TOTAL", line("", tot)[1:])
print(f"\nfiles OK->not OK: {len(regress_file)}   not OK->OK: {len(improve_file)}   subtests PASS->not PASS: {len(regress_sub)}")
for u, bs, as_ in regress_file[:40]:
    print(f"  FILE  {bs}->{as_}  {u}")
for u, n, s in regress_sub[:60]:
    print(f"  SUB   ->{s}  {u} :: {n[:90]}")

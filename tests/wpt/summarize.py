#!/usr/bin/env python3
"""Summarise tests/wpt/run.py result files: per-directory totals and the most common causes.

Usage: tests/wpt/summarize.py results/*.json [--markdown]
"""
import json, re, sys
from collections import Counter, defaultdict
from pathlib import PurePosixPath

files = [a for a in sys.argv[1:] if not a.startswith("--")]
markdown = "--markdown" in sys.argv

by_dir = defaultdict(Counter)
harness_msgs, fail_msgs = Counter(), Counter()
total = Counter()
unsupported = 0
for path in files:
    d = json.load(open(path))
    unsupported += len(d.get("unsupported", []))
    for url, f in d["files"].items():
        parts = PurePosixPath(url).parts
        key = "/".join(parts[:2]) if len(parts) > 2 else parts[0]
        c = by_dir[key]
        c["files"] += 1
        c["f_" + f["status"]] += 1
        total["files"] += 1
        total["f_" + f["status"]] += 1
        if f["status"] == "ERROR" and f.get("message"):
            harness_msgs[re.sub(r"\d+", "N", f["message"])[:140]] += 1
        for name, st, msg in f["tests"]:
            c["s_total"] += 1
            c["s_" + st] += 1
            total["s_total"] += 1
            total["s_" + st] += 1
            if st == "FAIL" and msg:
                fail_msgs[re.sub(r"\d+", "N", msg)[:120]] += 1

cols = ["files", "f_OK", "f_ERROR", "f_TIMEOUT", "f_CRASH", "s_total", "s_PASS", "s_FAIL", "s_TIMEOUT", "s_NOTRUN", "s_PRECONDITION_FAILED"]
head = ["area", "files", "ok", "harness err", "timeout", "crash", "subtests", "pass", "fail", "timeout", "notrun", "precond", "pass %"]


def row(name, c):
    crash = c["f_CRASH"] + c["f_HANG"]
    vals = [c["files"], c["f_OK"], c["f_ERROR"], c["f_TIMEOUT"], crash, c["s_total"], c["s_PASS"], c["s_FAIL"], c["s_TIMEOUT"], c["s_NOTRUN"], c["s_PRECONDITION_FAILED"]]
    pct = f"{100 * c['s_PASS'] / c['s_total']:.1f}" if c["s_total"] else "-"
    return [name] + [str(v) for v in vals] + [pct]


rows = [row(k, v) for k, v in sorted(by_dir.items())] + [row("TOTAL", total)]
if markdown:
    print("| " + " | ".join(head) + " |")
    print("|" + "---|" * len(head))
    for r in rows:
        print("| " + " | ".join(r) + " |")
    print(f"\nUnsupported by the runner (reftests, manual, https/h2-only): {unsupported} files")
else:
    w = [max(len(h), *(len(r[i]) for r in rows)) for i, h in enumerate(head)]
    print("  ".join(h.ljust(w[i]) for i, h in enumerate(head)))
    for r in rows:
        print("  ".join(x.ljust(w[i]) for i, x in enumerate(r)))
    print(f"unsupported files: {unsupported}")
print("\nTop harness errors:")
for m, n in harness_msgs.most_common(15):
    print(f"  {n:4d}  {m}")
print("\nTop subtest failure messages:")
for m, n in fail_msgs.most_common(25):
    print(f"  {n:4d}  {m}")

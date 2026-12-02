#!/usr/bin/env python3 -I
"""Runs tern-mediabench over the corpus and prints a markdown table. Results are measured."""
import json, subprocess, sys, pathlib
root = pathlib.Path(__file__).resolve().parent.parent
bench = root / "target/release/tern-mediabench"
media = root / "tests/media"
files = sys.argv[1].split(",") if len(sys.argv) > 1 and sys.argv[1] else sorted(p.name for p in media.iterdir())
modes = (sys.argv[2] if len(sys.argv) > 2 else "servo,gpu").split(",")
policy = sys.argv[3] if len(sys.argv) > 3 else "default"
secs = sys.argv[4] if len(sys.argv) > 4 else "8"
rows = []
for f in files:
    for m in modes:
        out = subprocess.run([bench, "--mode", m, "--policy", policy, "--seconds", secs, media / f],
                             capture_output=True, text=True, timeout=120).stdout.strip().splitlines()
        r = json.loads(out[-1]) if out else {"file": f, "mode": m, "ok": False, "error": "crashed", "stats": None}
        rows.append(r)
        s = r.get("stats") or {}
        vdec = [d for d in s.get("decoders", []) if d["klass"].find("Video") >= 0 and d["frames_out"] > 0]
        adec = [d for d in s.get("decoders", []) if d["klass"].find("Audio") >= 0 and d["frames_out"] > 0]
        failed = [d["factory"] for d in s.get("decoders", []) if d["frames_out"] == 0]
        def fmt(ds): return "+".join(f"{d['factory']}{' (HW)' if d['hardware'] else ''}" for d in ds) or "-"
        mem = "GPU" if any("GLMemory" in d["output_caps"] for d in vdec) else ("sys " + (vdec[0]["output_caps"].split("format=(string)")[1].split(",")[0] if vdec and "format=(string)" in vdec[0]["output_caps"] else "")) if vdec else "-"
        err = (r.get("error") or "")[:50]
        print(f"| {f} | {m} | {'ok' if r.get('ok') else 'FAIL'} | {fmt(vdec)} | {fmt(adec)} | {mem} | "
              f"{r.get('effective_fps', 0):.1f} | {s.get('late_frames', '-')} | {r.get('cpu_percent', 0):.0f}% | "
              f"{r.get('peak_rss_mb', 0):.0f} | {s.get('first_frame_ms') and round(s['first_frame_ms'])} | "
              f"{', '.join(failed) or ''} {err} |", flush=True)
json.dump(rows, open(root / f"target/media-bench-{policy}.json", "w"), indent=1)

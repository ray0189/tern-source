#!/usr/bin/env python3
"""Sandboxed media regression checks (app bundle executable, content processes under Seatbelt).

Usage: tests/sandbox/media_check.py [--binary dist/Tern.app/Contents/MacOS/tern]
Needs tests/media/{a_only.webm,vp9_1080p60.webm} (tests/make-media.sh).

1. audio: GStreamer must open the real CoreAudio sink (osxaudiosink), not fall back to the
   silent fakesink, and playback must run at real-time speed (media time / wall time ~ 1).
2. video: 1080p60 VP9 must decode and present frames (videoWidth 1920, time advancing).
3. 4K60: VP9 and AV1 2160p60 must hold >= 58 fps at the sink (multithreaded CPU conversion;
   the single-threaded path managed ~50 fps).
"""
import argparse, os, re, subprocess, sys, tempfile, time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
BASE = "http://127.0.0.1:8767"


def run(binary, steps, env_extra):
    p = Path(tempfile.mkstemp(suffix=".txt")[1])
    p.write_text("\n".join(steps + ["wait 1.5", "quit"]))
    env = dict(os.environ, TERN_TEST_SCRIPT=str(p), **env_extra)
    out = subprocess.run([binary, "--sandbox", "--profile", tempfile.mkdtemp()], env=env,
                         capture_output=True, text=True, timeout=120)
    return out.stderr + out.stdout


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--binary", default=str(ROOT / "dist/Tern.app/Contents/MacOS/tern"))
    a = ap.parse_args()
    srv = subprocess.Popen([sys.executable, "-m", "http.server", "8767", "--bind", "127.0.0.1", "-d", str(ROOT / "tests/media")],
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    time.sleep(1)
    failed = 0
    try:
        log = run(a.binary, [
            f"go {BASE}/video.html?src=a_only.webm&bare=1",
            "waitfor 15 document.querySelector('video, audio') && document.querySelector('video, audio').currentTime > 0.5",
            "js window.__t0 = [performance.now(), document.querySelector('video, audio').currentTime]",
            "wait 4",
            "eval 'RATE ' + ((document.querySelector('video, audio').currentTime - __t0[1]) / ((performance.now() - __t0[0]) / 1000)).toFixed(3)",
        ], {"TERN_MEDIA_DEBUG": "1"})
        sandboxed = "content process sandboxed" in log
        real_sink = "sink osxaudiosink" in log
        m = re.search(r"tern-eval: RATE ([0-9.]+)", log)
        rate = float(m.group(1)) if m else None
        ok = sandboxed and real_sink and rate is not None and 0.9 <= rate <= 1.1
        failed += not ok
        print(f"{'PASS' if ok else 'FAIL'}  sandbox.audio  sandboxed={sandboxed} osxaudiosink={real_sink} rate={rate}")

        log = run(a.binary, [
            f"go {BASE}/video.html?src=vp9_1080p60.webm&bare=1",
            "waitfor 20 document.querySelector('video') && document.querySelector('video').currentTime > 2",
            "eval (() => { const v = document.querySelector('video'); return 'VIDEO ' + v.videoWidth + ' ' + v.currentTime.toFixed(1) + ' ' + v.readyState; })()",
        ], {})
        m = re.search(r"tern-eval: VIDEO (\d+) ([0-9.]+) (\d)", log)
        ok = bool(m) and m.group(1) == "1920" and float(m.group(2)) > 2 and m.group(3) == "4"
        failed += not ok
        print(f"{'PASS' if ok else 'FAIL'}  sandbox.video_1080p60  {m.groups() if m else 'no result'}")
        import json
        for f in ("vp9_2160p60.webm", "av1_2160p60.webm"):
            rep = Path(tempfile.mkstemp(suffix=".json")[1])
            run(a.binary, [f"go {BASE}/video.html?src={f}&bare=1", "wait 14", f"report {rep}"], {})
            try:
                media = json.loads(rep.read_text()).get("media", [])
            except (OSError, json.JSONDecodeError):
                media = []
            best = max(media, key=lambda m: m.get("frames_at_sink", 0), default={})
            fps = best.get("sink_fps") or 0
            ok = fps >= 58
            failed += not ok
            print(f"{'PASS' if ok else 'FAIL'}  sandbox.4k60.{f.split('_')[0]}  fps={fps:.1f} late={best.get('late_frames')}")
    finally:
        srv.terminate()
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()

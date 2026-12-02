#!/usr/bin/env python3
"""Run a Web Platform Tests subset in Tern and report real results.

Requirements:
  * A WPT checkout (default ~/Documents/wpt) with `./wpt serve --config tests/wpt/wpt-config.json`
    running, and tests/wpt/testharnessreport.js copied over resources/testharnessreport.js
    (it only exposes results to the driver; it does not change pass/fail logic).
  * A built Tern (default target/release/tern).

Usage: tests/wpt/run.py [--out results.json] [--batch 40] [--timeout 30] DIR_OR_FILE...

Every test file is classified as exactly one of OK (harness completed), ERROR (harness error),
TIMEOUT (no result before the deadline), CRASH (the browser process died) - and every subtest
as PASS / FAIL / TIMEOUT / NOTRUN / PRECONDITION_FAILED. Nothing is skipped silently: files the
runner cannot execute (reftests, manual tests, https-only, tentative) are listed as UNSUPPORTED.
"""
import argparse, json, os, re, subprocess, sys, tempfile, time
from collections import Counter
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
WPT = Path(os.environ.get("WPT_ROOT", Path.home() / "Documents/wpt"))
BASE = "http://localhost:8000"
HOSTS = ROOT / "tests/wpt/hosts"
# --https-via-http: load `.https.` tests from http://localhost (a secure context). Opt-in, for
# features gated on secure contexts (service workers); the same for both sides of an A/B run.
HTTPS_VIA_HTTP = [False]


def test_urls(path: Path):
    rel = path.relative_to(WPT).as_posix()
    name = path.name
    if any(seg.startswith(("resources", "support")) for seg in path.relative_to(WPT).parts[:-1]) or "/resources/" in "/" + rel:
        return [], None
    if "-manual" in name or name.startswith("."):
        return [], "manual"
    if name.endswith(".any.js"):
        src = path.read_text(errors="ignore")
        m = re.search(r"^//\s*META:\s*global=(.+)$", src, re.M)
        globs = [g.strip() for g in (m.group(1).split(",") if m else ["window", "dedicatedworker"])]
        out = []
        for g in globs:
            stem = rel[: -len(".js")]
            if g in ("window", "default"):
                out.append(stem + ".html")
            if g in ("dedicatedworker", "worker", "default"):
                out.append(stem + ".worker.html")
        return out, None
    if name.endswith(".window.js"):
        return [rel[: -len(".js")] + ".html"], None
    if name.endswith(".worker.js"):
        return [rel[: -len(".js")] + ".html"], None
    if name.endswith((".html", ".htm", ".xhtml")):
        src = path.read_text(errors="ignore")
        if "testharness.js" not in src:
            return [], "not-testharness (reftest/visual)"
        if ".h2." in name or (".https." in name and not HTTPS_VIA_HTTP[0]):
            return [], "needs https/h2 host"
        return [rel], None
    return [], None


def collect(targets):
    tests, unsupported = [], []
    for t in targets:
        p = (WPT / t) if not Path(t).is_absolute() else Path(t)
        files = [p] if p.is_file() else sorted(x for x in p.rglob("*") if x.is_file())
        for f in files:
            if f.suffix not in (".js", ".html", ".htm", ".xhtml"):
                continue
            urls, why = test_urls(f)
            tests += urls
            if why and why != "manual":
                unsupported.append((f.relative_to(WPT).as_posix(), why))
            elif why == "manual":
                unsupported.append((f.relative_to(WPT).as_posix(), "manual"))
    return sorted(set(tests)), unsupported


def run_batch(binary, urls, timeout, profile):
    script = []
    for u in urls:
        script += [
            f"go {BASE}/{u}",
            # Only accept results from the page we navigated to (not the previous test's page).
            f"waitfor {timeout} location.href === '{BASE}/{u}' && typeof window.__wpt === 'string'",
            f"eval 'WPT\\t' + location.href + '\\t' + (location.href === '{BASE}/{u}' && typeof window.__wpt === 'string' ? window.__wpt : 'TIMEOUT')",
            "wait 0.2",
        ]
    script.append("quit")
    with tempfile.NamedTemporaryFile("w", suffix=".txt", delete=False) as f:
        f.write("\n".join(script))
        path = f.name
    env = dict(os.environ, TERN_TEST_SCRIPT=path, HOST_FILE=str(HOSTS))
    deadline = len(urls) * (timeout + 3) + 30
    try:
        proc = subprocess.run([binary, "--profile", profile], env=env, capture_output=True, text=True, timeout=deadline)
        out, code = proc.stderr + proc.stdout, proc.returncode
    except subprocess.TimeoutExpired as e:
        out, code = (e.stderr or b"").decode(errors="ignore") if isinstance(e.stderr, bytes) else (e.stderr or ""), "hang"
    results = {}
    for line in out.splitlines():
        if line.startswith("tern-eval: WPT\t"):
            _, href, payload = line.split("\t", 2)
            if href.startswith(BASE + "/"):
                results[href[len(BASE) + 1 :]] = payload
    return results, code, out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("targets", nargs="+")
    ap.add_argument("--binary", default=str(ROOT / "target/release/tern"))
    ap.add_argument("--out", default=None)
    ap.add_argument("--batch", type=int, default=40)
    ap.add_argument("--timeout", type=float, default=30)
    ap.add_argument("--https-via-http", action="store_true",
                    help="run .https. tests over http://localhost (secure context; see HTTPS_VIA_HTTP)")
    a = ap.parse_args()
    HTTPS_VIA_HTTP[0] = a.https_via_http
    tests, unsupported = collect(a.targets)
    print(f"{len(tests)} test files, {len(unsupported)} unsupported files", file=sys.stderr)
    files, sub = {}, Counter()
    pending = list(tests)
    while pending:
        batch, pending = pending[: a.batch], pending[a.batch :]
        profile = tempfile.mkdtemp(prefix="tern-wpt-")
        res, code, log = run_batch(a.binary, batch, a.timeout, profile)
        missing = [u for u in batch if u not in res]
        if missing and code not in (0,):
            # The process died or hung: the first missing test is the culprit; rerun the rest.
            culprit = missing[0]
            files[culprit] = {"status": "CRASH" if code != "hang" else "HANG", "tests": []}
            pending = missing[1:] + pending
        elif missing:
            for u in missing:
                files[u] = {"status": "TIMEOUT", "tests": []}
        for u, payload in res.items():
            if payload == "TIMEOUT":
                files[u] = {"status": "TIMEOUT", "tests": []}
                continue
            try:
                d = json.loads(payload)
            except json.JSONDecodeError:
                files[u] = {"status": "ERROR", "message": "unparseable result", "tests": []}
                continue
            files[u] = {"status": d["harness"], "message": d.get("message"), "tests": d["tests"]}
        done = len(files)
        print(f"  {done}/{len(tests)} files", file=sys.stderr)
    for f in files.values():
        for _, st, _ in f["tests"]:
            sub[st] += 1
    fstat = Counter(f["status"] for f in files.values())
    summary = {
        "files": {"total": len(tests), **fstat, "UNSUPPORTED": len(unsupported)},
        "subtests": {"total": sum(sub.values()), **sub},
    }
    print(json.dumps(summary, indent=1))
    if a.out:
        Path(a.out).write_text(json.dumps({"summary": summary, "files": files, "unsupported": unsupported}, indent=1))


if __name__ == "__main__":
    main()

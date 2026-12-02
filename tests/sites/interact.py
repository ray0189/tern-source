#!/usr/bin/env python3
"""Interactive real-site flows: type, press keys and click like a user, then check the outcome.

Usage: tests/sites/interact.py [--binary PATH] [-k NAME] [--out results.json]

Each flow runs in a fresh page with real input events (driver `click`, `type`, `key`), so it
exercises focus, keyboard input, form submission and client-side navigation, not just loading.
"""
import argparse, json, os, subprocess, tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]

# name, start url, steps after load, check (JS expression -> JSON), predicate
FLOWS = [
    ("wikipedia-type-search", "https://en.wikipedia.org/wiki/Main_Page",
     ["click input[name=search]", "type Rust programming language", "key Enter", "wait 5"],
     "[location.pathname, document.querySelector('h1') && document.querySelector('h1').innerText]",
     lambda v: "Rust" in (v[1] or "")),
    ("ddg-type-search", "https://duckduckgo.com/",
     ["click textarea[name=q], input[name=q]", "type servo web engine", "key Enter", "wait 6"],
     "[location.search, document.querySelectorAll('[data-testid=result], article').length]",
     lambda v: "servo" in v[0] and v[1] >= 5),
    ("translate-typing", "https://translate.google.com/?sl=en&tl=de&op=translate",
     ["click textarea", "type thank you very much", "wait 7"],
     "document.body.innerText.toLowerCase().includes('vielen dank')", lambda v: v is True),
    ("github-spa-tab", "https://github.com/servo/servo",
     ["click a[href='/servo/servo/pulls']", "wait 6"],
     "[location.pathname, document.querySelectorAll('[data-testid=listitem-title-link], [data-testid=issue-listitem-title-link], .js-issue-row').length]",
     lambda v: v[0].endswith("/pulls") and v[1] >= 5),
    ("hn-more-link", "https://news.ycombinator.com/",
     ["click a.morelink", "wait 3"],
     "[location.search, document.querySelectorAll('tr.athing').length]",
     lambda v: "p=2" in v[0] and v[1] == 30),
    ("mdn-sidebar-link", "https://developer.mozilla.org/en-US/docs/Web/CSS",
     ["click a[href='/en-US/docs/Web/CSS/Guides/Flexible_box_layout']", "wait 5"],
     "[location.pathname, document.querySelector('h1') && document.querySelector('h1').innerText]",
     lambda v: v[0].endswith("/Flexible_box_layout") and bool(v[1])),
    ("amazon-type-search", "https://www.amazon.com/",
     ["click #twotabsearchtextbox, input[name=field-keywords]", "type usb c cable", "key Enter", "wait 7"],
     "[location.pathname + location.search, document.querySelectorAll('[data-component-type=s-search-result]').length]",
     lambda v: "k=usb" in v[0] and v[1] >= 5),
    ("youtube-type-search", "https://www.youtube.com/",
     ["click input[name=search_query]", "type servo browser", "key Enter", "wait 8"],
     "[location.pathname + location.search, document.querySelectorAll('ytd-video-renderer, yt-lockup-view-model').length]",
     lambda v: "search_query=servo" in v[0] and v[1] >= 3),
    ("bing-type-search", "https://www.bing.com/",
     ["click textarea[name=q], input[name=q]", "type rust language", "key Enter", "wait 6"],
     "[location.search, document.querySelectorAll('#b_results .b_algo').length]",
     lambda v: "q=rust" in v[0] and v[1] >= 5),
    ("osm-type-search", "https://www.openstreetmap.org/",
     ["click #sidebar input[name=query], input[name=query]", "type Paris", "key Enter", "wait 7"],
     "[location.pathname + location.search, document.querySelectorAll('#sidebar_content li, .search_results_entry').length]",
     lambda v: "query=Paris" in v[0] and v[1] >= 1),
    ("google-type-search", "https://www.google.com/?hl=en",
     ["click textarea[name=q], input[name=q]", "type servo engine", "key Enter", "wait 6"],
     "[location.pathname + location.search, document.querySelectorAll('#search a h3, #rso a h3').length]",
     lambda v: "q=servo" in v[0] and v[1] >= 3),
    ("stackoverflow-type-search", "https://stackoverflow.com/questions",
     ["click input[name=q]", "type rust borrow checker", "key Enter", "wait 6"],
     "[location.pathname + location.search, document.querySelectorAll('.s-post-summary, .question-summary').length]",
     lambda v: "q=rust" in v[0] and v[1] >= 3),
    ("wikipedia-link-click", "https://en.wikipedia.org/wiki/Servo_(software)",
     ["click #mw-content-text a[href$='/wiki/Mozilla_Public_License']", "wait 4"],
     "location.pathname", lambda v: v == "/wiki/Mozilla_Public_License"),
]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--binary", default=str(ROOT / "target/release/tern"))
    ap.add_argument("-k", default="")
    ap.add_argument("--out")
    a = ap.parse_args()
    flows = [f for f in FLOWS if a.k in f[0]]
    steps = []
    for name, url, actions, check, _ in flows:
        steps += ["go about:blank", "waitfor 10 location.href === 'about:blank'", f"eval 'FLOW-BEGIN\\t{name}'", f"go {url}",
                  "waitfor 30 location.protocol.startsWith('http') && document.readyState === 'complete'", "wait 3",
                  # Decline cookie consent like a user would (privacy-preserving), if shown.
                  "js (() => { const b = [...document.querySelectorAll('button, [role=button], input[type=submit]')].find(e => /^\\s*reject all\\s*$/i.test(e.innerText || e.value || '') && e.offsetWidth > 0); if (b) b.setAttribute('data-tern-consent', '1'); })()",
                  "click [data-tern-consent]", "wait 3"]
        steps += actions
        steps.append(f"eval 'FLOW\\t{name}\\t' + (() => {{ try {{ return JSON.stringify({check}); }} catch (e) {{ return JSON.stringify('EXC ' + e.message); }} }})()")
    steps += ["wait 1.5", "quit"]
    path = Path(tempfile.mkstemp(suffix=".txt")[1])
    path.write_text("\n".join(steps))
    env = dict(os.environ, TERN_TEST_SCRIPT=str(path), TERN_CONSOLE="1")
    try:
        p = subprocess.run([a.binary, "--profile", tempfile.mkdtemp(prefix="tern-flows-")], env=env,
                           capture_output=True, text=True, timeout=90 * len(flows) + 60)
        out = p.stderr + p.stdout
    except subprocess.TimeoutExpired as e:
        # Keep what ran; the flow that never reported is where the browser hung.
        out = (e.stderr or b"").decode(errors="ignore") if isinstance(e.stderr, bytes) else (e.stderr or "")
        print("TIMEOUT: browser did not finish (hang)")
    got, current = {}, None
    for line in out.splitlines():
        if line.startswith("tern-eval: FLOW-BEGIN\t"):
            current = line.split("\t")[1]
            print(f"  started {current}")
        if line.startswith("tern-eval: FLOW\t"):
            _, name, payload = line.split("\t", 2)
            got[name] = json.loads(payload)
    passed, report = 0, {}
    for name, _, _, _, pred in flows:
        v = got.get(name)
        try:
            ok = v is not None and not (isinstance(v, str) and v.startswith("EXC")) and bool(pred(v))
        except Exception:
            ok = False
        passed += ok
        report[name] = {"status": "PASS" if ok else "FAIL", "check": v}
        print(f"{name:24s} {'PASS' if ok else 'FAIL':5s} {json.dumps(v)[:140]}")
    print(f"{passed}/{len(flows)} flows pass")
    if a.out:
        Path(a.out).write_text(json.dumps(report, indent=1))


if __name__ == "__main__":
    main()

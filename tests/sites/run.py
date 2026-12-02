#!/usr/bin/env python3
"""Real-world site compatibility runs: functional checks, not just "did the homepage paint".

Usage: tests/sites/run.py [--binary PATH] [--shield on|off|both] [--out results.json] [-k NAME]

For every site: navigate, wait for the document to finish, give dynamic content time to load,
then evaluate a site-specific functional check plus generic metrics (title, text length, links,
scrollability, JS console errors attributed to that site). A site is PASS only if its
functional check passes. Shield on/off runs separate engine failures from ad-blocking ones.
"""
import argparse, json, os, re, subprocess, sys, tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]

# name, url, settle seconds, functional check (JS expression -> JSON-able), pass predicate
SITES = [
    ("google-search", "https://www.google.com/search?q=servo+web+engine&hl=en", 4,
     "document.querySelectorAll('#search a h3, #rso a h3').length", lambda v: isinstance(v, int) and v >= 5),
    ("wikipedia-article", "https://en.wikipedia.org/wiki/Rust_(programming_language)", 3,
     "[document.querySelectorAll('#mw-content-text a').length, !!document.querySelector('#firstHeading')]",
     lambda v: v[0] > 500 and v[1]),
    ("wikipedia-search", "https://en.wikipedia.org/w/index.php?search=Servo+(software)&title=Special:Search", 3,
     "document.querySelector('#firstHeading') ? document.querySelector('#firstHeading').textContent : null",
     lambda v: bool(v) and "Servo" in v),
    ("github-repo", "https://github.com/servo/servo", 5,
     "[document.querySelectorAll('[aria-labelledby=folders-and-files] tr, .react-directory-row').length, !!document.querySelector('article.markdown-body')]",
     lambda v: v[0] >= 10 and v[1]),
    ("hackernews", "https://news.ycombinator.com/", 2,
     "document.querySelectorAll('tr.athing').length", lambda v: v == 30),
    ("reddit-sub", "https://www.reddit.com/r/rust/", 6,
     "document.querySelectorAll('shreddit-post, [data-testid=post-container]').length", lambda v: isinstance(v, int) and v >= 3),
    ("amazon-search", "https://www.amazon.com/s?k=usb+c+cable", 5,
     "document.querySelectorAll('[data-component-type=s-search-result]').length", lambda v: isinstance(v, int) and v >= 5),
    ("youtube-watch", "https://www.youtube.com/watch?v=aqz-KE-bpKQ", 15,
     "(() => { const v = document.querySelector('video'); return v ? [v.readyState, v.videoWidth, v.buffered.length ? +v.buffered.end(0).toFixed(1) : 0] : null })()",
     lambda v: bool(v) and v[0] >= 2 and v[1] > 0 and v[2] > 0),
    ("mdn-docs", "https://developer.mozilla.org/en-US/docs/Web/JavaScript", 4,
     "[!!document.querySelector('h1') && /JavaScript/.test(document.querySelector('h1').textContent), document.querySelectorAll('main a').length]",
     lambda v: v[0] and v[1] > 50),
    ("stackoverflow", "https://stackoverflow.com/questions/11227809", 4,
     "[!!document.querySelector('#question'), document.querySelectorAll('.answer').length]", lambda v: v[0] and v[1] >= 5),
    ("bbc-news", "https://www.bbc.com/news", 5,
     "document.querySelectorAll('a[href*=\"/news/articles\"], a[href*=\"/news/\"] h2, [data-testid=card-headline]').length",
     lambda v: isinstance(v, int) and v >= 10),
    ("gmail-signin", "https://mail.google.com/", 6,
     "[location.host, !!document.querySelector('input[type=email], input#identifierId')]", lambda v: v[1]),
    ("chatgpt", "https://chatgpt.com/", 8,
     "[!!document.querySelector('#prompt-textarea, textarea, [contenteditable=true]'), document.title]", lambda v: v[0]),
    ("discord-login", "https://discord.com/login", 8,
     "!!document.querySelector('input[name=email]')", lambda v: v is True),
    ("google-maps", "https://www.google.com/maps/@51.5072,-0.1276,13z?hl=en", 10,
     "[document.querySelectorAll('canvas').length, /unsupported|not supported|upgrade your browser/i.test(document.body.innerText)]",
     lambda v: v[0] >= 1 and not v[1]),
    # Logged out, Outlook runs a silent sign-in in an iframe, then redirects to the product page.
    ("outlook-signin", "https://outlook.live.com/owa/", 15,
     "[location.host, [...document.querySelectorAll('a, button')].filter(e => /^\\s*sign in\\s*$/i.test(e.textContent)).length]",
     lambda v: v[1] >= 1),
    ("x-login", "https://x.com/i/flow/login", 14,
     # X's 2026 login page names the field username_or_email; older builds used name=text.
     "!!document.querySelector('input[autocomplete=username], input[name=text], input[name=username_or_email]')", lambda v: v is True),
]

# Extended set (2026-11-25): more sites, each with a functional check. `--set extended`.
EXTENDED = [
    ("duckduckgo-search", "https://duckduckgo.com/?q=servo+browser+engine", 4,
     "document.querySelectorAll('[data-testid=result], article[data-nrn=result]').length", lambda v: v >= 5),
    ("bing-search", "https://www.bing.com/search?q=servo+web+engine", 4,
     "document.querySelectorAll('#b_results .b_algo').length", lambda v: v >= 5),
    ("osm-map", "https://www.openstreetmap.org/#map=13/51.5072/-0.1276", 6,
     "document.querySelectorAll('img.leaflet-tile-loaded').length", lambda v: v >= 6),
    ("excalidraw", "https://excalidraw.com/", 6,
     "[document.querySelectorAll('canvas').length, !!document.querySelector('.excalidraw'), /unsupported|not supported/i.test(document.body.innerText)]",
     lambda v: v[0] >= 1 and v[1] and not v[2]),
    ("crates-io", "https://crates.io/search?q=servo", 6,
     "document.querySelectorAll('[class*=crate-row], li[class*=row]').length", lambda v: v >= 5),
    ("npm-package", "https://www.npmjs.com/package/react", 4,
     "[!!document.querySelector('#readme'), /weekly downloads/i.test(document.body.innerText)]", lambda v: v[0] and v[1]),
    ("imdb-title", "https://www.imdb.com/title/tt0111161/", 5,
     "document.querySelector('h1') ? document.querySelector('h1').innerText : null", lambda v: bool(v) and "Shawshank" in v),
    ("devto-feed", "https://dev.to/", 5,
     "document.querySelectorAll('.crayons-story, article').length", lambda v: v >= 5),
    ("google-translate", "https://translate.google.com/?sl=en&tl=fr&text=good%20morning%20friends&op=translate", 8,
     "document.body.innerText.toLowerCase().includes('bonjour')", lambda v: v is True),
    ("tailwind-docs", "https://tailwindcss.com/docs/installation", 4,
     "[document.querySelectorAll('nav a').length, document.querySelectorAll('pre').length]", lambda v: v[0] >= 20 and v[1] >= 1),
    ("react-dev", "https://react.dev/learn", 5,
     "[document.querySelector('h1') && document.querySelector('h1').innerText, document.querySelectorAll('pre, .sp-wrapper').length]",
     lambda v: bool(v[0]) and v[1] >= 1),
    ("apple-home", "https://www.apple.com/", 5,
     "[document.querySelectorAll('nav a').length, [...document.images].filter(i => i.complete && i.naturalWidth > 0).length]",
     lambda v: v[0] >= 10 and v[1] >= 3),
    ("ebay-search", "https://www.ebay.com/sch/i.html?_nkw=mechanical+keyboard", 5,
     "document.querySelectorAll('.s-item, .s-card, li[data-viewport]').length", lambda v: v >= 10),
    ("github-issues", "https://github.com/servo/servo/issues", 5,
     "document.querySelectorAll('[data-testid=issue-listitem-title-link], [data-testid=issue-row], div[id^=issue_]').length", lambda v: v >= 10),
    ("hn-comments", "https://news.ycombinator.com/item?id=1", 2,
     "document.querySelectorAll('.comtr').length", lambda v: v >= 3),
    ("linkedin-login", "https://www.linkedin.com/login", 4,
     "!!document.querySelector('input#username, input[name=session_key], input[type=email]')", lambda v: v is True),
    ("twitch-directory", "https://www.twitch.tv/directory", 8,
     "document.querySelectorAll('[data-a-target^=card], .tw-card, article').length", lambda v: v >= 6),
    ("spotify-web", "https://open.spotify.com/", 8,
     "[/browser (is )?not supported|unsupported browser|upgrade your browser/i.test(document.body.innerText), document.querySelectorAll('a[href*=\"/playlist/\"], a[href*=\"/album/\"]').length]",
     lambda v: not v[0] and v[1] >= 3),
]

GENERIC = ("JSON.stringify({title: document.title.slice(0, 80), host: location.host, text: document.body ? document.body.innerText.length : 0, "
           "links: document.links.length, scrollable: (() => { const y0 = scrollY; scrollTo(0, 600); const ok = scrollY > y0; scrollTo(0, y0); return ok; })()})")


def script_for(sites):
    steps = []
    for name, url, settle, check, _ in sites:
        host = re.match(r"https?://([^/]+)", url).group(1)
        steps += [
            # Start from about:blank so no check can run against the previous site's page.
            "go about:blank",
            "waitfor 10 location.href === 'about:blank'",
            f"eval 'SITE-BEGIN\\t{name}'",
            f"go {url}",
            "waitfor 30 location.protocol.startsWith('http') && document.readyState === 'complete'",
            "wait 3",
            # Decline cookie consent the way a user would (privacy-preserving choice), if shown.
            "js (() => { const b = [...document.querySelectorAll('button, [role=button], input[type=submit]')].find(e => /^\\s*reject all\\s*$/i.test(e.innerText || e.value || '') && e.offsetWidth > 0); if (b) b.setAttribute('data-tern-consent', '1'); })()",
            "click [data-tern-consent]",
            "waitfor 20 document.readyState === 'complete'",
            f"wait {settle}",
            f"eval 'SITE-CHECK\\t{name}\\t' + (() => {{ try {{ return JSON.stringify({check}); }} catch (e) {{ return JSON.stringify('EXC ' + e.message); }} }})()",
            f"eval 'SITE-META\\t{name}\\t' + {GENERIC}",
        ]
    return steps + ["wait 1.5", "quit"]  # let in-flight evaluations report before quitting


def run(binary, sites, shield, sandbox, no_sandbox=False):
    steps = script_for(sites)
    if shield == "off":
        steps.insert(0, "protection off")
    path = Path(tempfile.mkstemp(suffix=".txt")[1])
    path.write_text("\n".join(steps))
    env = dict(os.environ, TERN_TEST_SCRIPT=str(path), TERN_CONSOLE="1")
    args = [binary, "--profile", tempfile.mkdtemp(prefix="tern-sites-")] + (["--sandbox"] if sandbox else []) + (["--no-sandbox"] if no_sandbox else [])
    try:
        p = subprocess.run(args, env=env, capture_output=True, text=True, timeout=60 * len(sites) + 60)
        out = p.stderr + p.stdout
    except subprocess.TimeoutExpired as e:
        out = (e.stderr or b"").decode(errors="ignore") if isinstance(e.stderr, bytes) else (e.stderr or "")
    res, current = {}, None
    for line in out.splitlines():
        if line.startswith("tern-eval: SITE-BEGIN\t"):
            current = line.split("\t")[1]
            res.setdefault(current, {"console_errors": [], "crashed": False})
        elif line.startswith("tern-eval: SITE-CHECK\t"):
            _, name, payload = line.split("\t", 2)
            res.setdefault(name, {"console_errors": [], "crashed": False})["check"] = json.loads(payload) if payload else None
        elif line.startswith("tern-eval: SITE-META\t"):
            _, name, payload = line.split("\t", 2)
            res.setdefault(name, {"console_errors": [], "crashed": False})["meta"] = json.loads(payload)
        elif current and line.startswith("tern-console [Error]"):
            res[current]["console_errors"].append(line[len("tern-console [Error]: "):][:200])
        elif current and ("panicked" in line or "content process died" in line or "crashed" in line.lower()):
            res[current]["crashed"] = True
    return res


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--binary", default=str(ROOT / "target/release/tern"))
    ap.add_argument("--shield", default="both", choices=["on", "off", "both"])
    ap.add_argument("--sandbox", action="store_true", help="force the sandbox (it is the default)")
    ap.add_argument("--no-sandbox", dest="no_sandbox", action="store_true", help="run content processes unsandboxed")
    ap.add_argument("--out")
    ap.add_argument("-k", default="")
    ap.add_argument("--set", default="core", choices=["core", "extended", "all"])
    a = ap.parse_args()
    pool = {"core": SITES, "extended": EXTENDED, "all": SITES + EXTENDED}[a.set]
    sites = [s for s in pool if a.k in s[0]]
    modes = ["on", "off"] if a.shield == "both" else [a.shield]
    report = {}
    for mode in modes:
        res = run(a.binary, sites, mode, a.sandbox, a.no_sandbox)
        for name, url, _, _, pred in sites:
            r = res.get(name, {"console_errors": [], "crashed": False})
            chk = r.get("check")
            try:
                ok = chk is not None and not (isinstance(chk, str) and chk.startswith("EXC")) and bool(pred(chk))
            except Exception:
                ok = False
            report.setdefault(name, {"url": url})[f"shield_{mode}"] = {
                "status": "PASS" if ok else ("NO-RESULT" if "check" not in r else "FAIL"),
                "check": chk, "meta": r.get("meta"), "console_errors": len(r["console_errors"]),
                "first_errors": r["console_errors"][:3], "crashed": r["crashed"],
            }
    for name, r in report.items():
        cols = "  ".join(f"shield {m}: {r[f'shield_{m}']['status']:9s} errs={r[f'shield_{m}']['console_errors']:<3d}" for m in modes)
        detail = r[f"shield_{modes[0]}"]
        print(f"{name:20s} {cols} check={json.dumps(detail['check'])[:60]}")
    for m in modes:
        n = sum(1 for r in report.values() if r[f"shield_{m}"]["status"] == "PASS")
        print(f"shield {m}: {n}/{len(report)} sites pass")
    if a.out:
        Path(a.out).write_text(json.dumps(report, indent=1))


if __name__ == "__main__":
    main()

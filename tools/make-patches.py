#!/usr/bin/env python3
"""Write third_party/patches/<crate>.diff: each vendored crate against the crate published on
crates.io (as downloaded by cargo into ~/.cargo/registry). Run it after changing third_party/."""
import re, subprocess, sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
TP = ROOT / "third_party"
REG = next((Path.home() / ".cargo/registry/src").glob("index.crates.io-*"))
SKIP = ["Cargo.lock", "Cargo.toml.orig", ".cargo-ok", ".cargo_vcs_info.json", ".DS_Store", "target", "__pycache__"]
for toml in sorted(TP.glob("*/Cargo.toml")):
    pkg = toml.read_text().split("[package]", 1)[-1]
    field = lambda n: re.search(rf'^{n}\s*=\s*"([^"]+)"', pkg, re.M).group(1)
    name, version = field("name"), field("version")
    old = REG / f"{name}-{version}"
    if not old.exists():
        print(f"{name} {version}: original not in the cargo registry, skipped", file=sys.stderr)
        continue
    cmd = ["diff", "-ruN"] + [f"--exclude={s}" for s in SKIP] + [str(old), str(toml.parent)]
    r = subprocess.run(cmd, capture_output=True)
    if r.returncode > 1:
        sys.exit(r.stderr.decode())
    text = r.stdout.decode("utf-8", "replace")
    text = re.sub(r"^diff -ruN .*\n", "", text, flags=re.M)
    text = text.replace(str(old), f"a/{name}").replace(str(toml.parent), f"b/{name}")
    text = re.sub(r"^((?:---|\+\+\+) \S+)\t.*$", r"\1", text, flags=re.M)
    out = TP / "patches" / f"{name}.diff"
    out.write_text(f"# {name} {version} (crates.io) -> Tern\n{text}")
    add = len(re.findall(r"^\+(?!\+\+ )", text, re.M)); rem = len(re.findall(r"^-(?!-- )", text, re.M))
    print(f"{name} {version}: +{add} -{rem}")

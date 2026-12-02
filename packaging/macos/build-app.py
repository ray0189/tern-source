#!/usr/bin/env python3 -I
"""Build a self-contained Tern.app from a release build.

    python3 -I packaging/macos/build-app.py [--out dist]

Bundles tern + tern-player, the GStreamer plugins Servo allowlists (plus dav1d for AV1 and
pango for the player overlay), the GStreamer plugin scanner, and the full transitive closure
of non-system dylibs. Every install name is rewritten to @rpath so the app does not depend on
Homebrew. Signs ad hoc (no Apple Developer ID available).
"""
import os
import plistlib, re, shutil, subprocess, sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / (sys.argv[sys.argv.index("--out") + 1] if "--out" in sys.argv else "dist")
APP = OUT / "Tern.app"
C = APP / "Contents"
MACOS, FW, HELPERS, RES = C / "MacOS", C / "Frameworks", C / "Helpers", C / "Resources"
PLUGINS = MACOS / "lib"  # Servo loads its allowlisted plugins from <exe dir>/lib on macOS
BREW = Path(subprocess.run(["brew", "--prefix"], capture_output=True, text=True).stdout.strip() or "/opt/homebrew")
GST_PLUGIN_DIR = BREW / "lib/gstreamer-1.0"
SCANNER = BREW / "opt/gstreamer/libexec/gstreamer-1.0/gst-plugin-scanner"


def version() -> str:
    m = re.search(r'^version\s*=\s*"([^"]+)"', (ROOT / "Cargo.toml").read_text(), re.M)
    return m.group(1) if m else "0.0.0"


def plugin_names() -> list[str]:
    names = []
    for f in ("common.rs.in", "macos.rs.in"):
        text = (ROOT / "third_party/servo/gstreamer_plugin_lists" / f).read_text()
        names += re.findall(r'"(gst[a-z0-9_]+)"', text)
    # tern-player: glimagesink (opengl, already listed), textoverlay (pango).
    names += ["gstpango"]
    # Media Source Extensions: msesrc (loads the patched libgstmse-1.0.0.dylib).
    names += ["gstmse"]
    return sorted(set(names))


def deps(path: Path) -> list[str]:
    out = subprocess.run(["otool", "-L", str(path)], capture_output=True, text=True, check=True).stdout
    return [line.strip().split(" (")[0] for line in out.splitlines()[1:] if line.strip()]


def rpaths(path: Path) -> list[str]:
    out = subprocess.run(["otool", "-l", str(path)], capture_output=True, text=True).stdout
    return re.findall(r"cmd LC_RPATH\n\s+cmdsize \d+\n\s+path (.+?) \(offset", out)


def resolve(ref: str, origin: Path) -> Path | None:
    """Resolve a dylib reference (absolute, @rpath, @loader_path) to a real file, or None for system libs."""
    if ref.startswith(("/usr/lib/", "/System/")):
        return None
    if ref.startswith("@loader_path/") or ref.startswith("@executable_path/"):
        p = (origin.parent / ref.split("/", 1)[1]).resolve()
        return p if p.exists() else None
    if ref.startswith("@rpath/"):
        name = ref[len("@rpath/"):]
        for rp in rpaths(origin):
            base = origin.parent if rp.startswith("@loader_path") else Path(rp)
            if rp.startswith("@loader_path"):
                base = (origin.parent / rp[len("@loader_path/"):]) if "/" in rp else origin.parent
            cand = (base / name).resolve()
            if cand.exists():
                return cand
        for cand in BREW.glob(f"lib/{name}"):
            return cand.resolve()
        return None
    p = Path(ref)
    return p.resolve() if p.exists() else None


def run(*args):
    subprocess.run([str(a) for a in args], check=True, capture_output=True)


def main():
    subprocess.run(["cargo", "build", "--release", "-p", "tern", "-p", "tern-media"], cwd=ROOT, check=True)
    if APP.exists():
        shutil.rmtree(APP)
    for d in (MACOS, FW, HELPERS, RES, PLUGINS):
        d.mkdir(parents=True)

    # 1. Executables and plugins.
    roots: list[Path] = []
    for exe in ("tern", "tern-player"):
        dst = MACOS / exe
        shutil.copy2(ROOT / "target/release" / exe, dst)
        roots.append(dst)
    shutil.copy2(SCANNER, HELPERS / "gst-plugin-scanner")
    roots.append(HELPERS / "gst-plugin-scanner")
    missing = []
    for name in plugin_names():
        src = GST_PLUGIN_DIR / f"lib{name}.dylib"
        if name == "gstlibav":
            # Built against the LGPL FFmpeg (third_party/ffmpeg-lgpl/build-gst-libav.sh).
            src = ROOT / "third_party/ffmpeg-lgpl/build/plugins/libgstlibav.dylib"
            if not src.exists():
                sys.exit("build third_party/ffmpeg-lgpl first: build.sh, then build-gst-libav.sh")
        if not src.exists():
            missing.append(name)
            continue
        dst = PLUGINS / src.name
        shutil.copy2(src.resolve(), dst)
        roots.append(dst)
    if missing:
        print("note: plugins not installed (skipped):", ", ".join(missing))

    # 2. Transitive dylib closure into Frameworks/.
    origin_of: dict[Path, Path] = {}   # bundled copy -> original location (for @rpath/@loader_path resolution)
    for r in roots:
        origin_of[r] = r
    copied: dict[str, Path] = {}       # basename -> bundled path
    queue = list(roots)
    refs: dict[Path, list[tuple[str, str]]] = {}  # file -> [(old ref, basename)]
    while queue:
        f = queue.pop()
        src_for_resolve = origin_of.get(f, f)
        if f in roots and f.parent == PLUGINS:
            src_for_resolve = GST_PLUGIN_DIR / f.name
        elif f.name == "gst-plugin-scanner":
            src_for_resolve = SCANNER
        elif f.parent == MACOS:
            src_for_resolve = ROOT / "target/release" / f.name
        for ref in deps(f):
            if f.parent in (FW, PLUGINS) and Path(ref).name == f.name:
                continue  # LC_ID_DYLIB line
            real = resolve(ref, src_for_resolve)
            if real is None:
                continue
            base = real.name
            refs.setdefault(f, []).append((ref, base))
            if base not in copied:
                dst = FW / base
                # Bundle our patched GStreamer MSE library (third_party/gstmse) instead of
                # Homebrew's: upstream 1.28.9 deadlocks with more than one SourceBuffer.
                patched = ROOT / "third_party/gstmse/build" / base
                if base == "libgstmse-1.0.0.dylib":
                    if not patched.exists():
                        sys.exit("build third_party/gstmse first: third_party/gstmse/build.sh")
                    real = patched
                # LGPL, decoder-only FFmpeg (third_party/ffmpeg-lgpl) instead of Homebrew's GPL
                # build with libx264/libx265: same version, so gst-libav links it unchanged.
                if base.startswith(("libavcodec.", "libavformat.", "libavfilter.", "libavutil.", "libswresample.", "libswscale.", "libavdevice.")):
                    lgpl = ROOT / "third_party/ffmpeg-lgpl/build/lib" / base
                    if not lgpl.exists():
                        sys.exit("build third_party/ffmpeg-lgpl first: third_party/ffmpeg-lgpl/build.sh")
                    real = lgpl
                shutil.copy2(real, dst)
                os.chmod(dst, 0o755)
                copied[base] = dst
                origin_of[dst] = real
                queue.append(dst)

    # 3. Rewrite install names to @rpath and add rpaths.
    for lib in FW.iterdir():
        run("install_name_tool", "-id", f"@rpath/{lib.name}", lib)
    for plugin in PLUGINS.iterdir():
        run("install_name_tool", "-id", f"@loader_path/{plugin.name}", plugin)
    for f, lst in refs.items():
        for old, base in lst:
            subprocess.run(["install_name_tool", "-change", old, f"@rpath/{base}", str(f)], capture_output=True)
        for rp in rpaths(f):
            subprocess.run(["install_name_tool", "-delete_rpath", rp, str(f)], capture_output=True)
        rel = os.path.relpath(FW, f.parent)
        subprocess.run(["install_name_tool", "-add_rpath", f"@loader_path/{rel}", str(f)], capture_output=True)

    # 4. Strip debug info from the big executables (keeps symbols for crash reports).
    for exe in ("tern", "tern-player"):
        subprocess.run(["strip", "-S", str(MACOS / exe)], capture_output=True)

    # 5. Resources: icon + Info.plist, third-party notices and the LGPL source offer.
    shutil.copy2(ROOT / "packaging/macos/THIRD-PARTY-NOTICES.txt", RES / "THIRD-PARTY-NOTICES.txt")
    icon_png = ROOT / "packaging/macos/icon-1024.png"
    iconset = OUT / "Tern.iconset"
    shutil.rmtree(iconset, ignore_errors=True)
    iconset.mkdir()
    for s in (16, 32, 128, 256, 512):
        run("sips", "-z", s, s, icon_png, "--out", iconset / f"icon_{s}x{s}.png")
        run("sips", "-z", s * 2, s * 2, icon_png, "--out", iconset / f"icon_{s}x{s}@2x.png")
    run("iconutil", "-c", "icns", iconset, "-o", RES / "Tern.icns")
    shutil.rmtree(iconset)
    ver = version()
    info = {
        "CFBundleName": "Tern",
        "CFBundleDisplayName": "Tern",
        "CFBundleIdentifier": "app.tern.browser",
        "CFBundleExecutable": "tern",
        "CFBundleIconFile": "Tern",
        "CFBundlePackageType": "APPL",
        # Bundle versions must be numeric; a pre-release suffix (-rc.1) stays in the DMG name.
        "CFBundleShortVersionString": ver.split("-")[0],
        "CFBundleVersion": ver.split("-")[0],
        "LSMinimumSystemVersion": "13.0",
        "LSApplicationCategoryType": "public.app-category.productivity",
        "NSHighResolutionCapable": True,
        "NSSupportsAutomaticGraphicsSwitching": True,
        # See configure_malloc_for_children in crates/tern-app/src/main.rs.
        "LSEnvironment": {"MallocLargeCache": "0"},
        "CFBundleURLTypes": [{"CFBundleURLName": "Web URL", "CFBundleURLSchemes": ["http", "https"]}],
        "CFBundleDocumentTypes": [
            {"CFBundleTypeName": "HTML document", "CFBundleTypeRole": "Viewer", "LSItemContentTypes": ["public.html"]},
            {"CFBundleTypeName": "Media", "CFBundleTypeRole": "Viewer", "LSItemContentTypes": ["public.movie", "public.audio"]},
        ],
    }
    with open(C / "Info.plist", "wb") as fh:
        plistlib.dump(info, fh)

    # 6. Ad-hoc sign inside-out.
    for f in list(FW.iterdir()) + list(PLUGINS.iterdir()) + [HELPERS / "gst-plugin-scanner", MACOS / "tern-player"]:
        run("codesign", "--force", "--sign", "-", "--timestamp=none", f)
    run("codesign", "--force", "--sign", "-", "--timestamp=none", APP)
    run("codesign", "--verify", "--deep", "--strict", APP)

    # 7. Sanity check: nothing in the bundle may still point at Homebrew.
    leaks = []
    for f in [MACOS / "tern", MACOS / "tern-player", HELPERS / "gst-plugin-scanner", *FW.iterdir(), *PLUGINS.iterdir()]:
        leaks += [f"{f.name}: {d}" for d in deps(f) if d.startswith(str(BREW)) or d.startswith("/usr/local")]
    if leaks:
        print("ERROR: references outside the bundle:\n  " + "\n  ".join(leaks[:20]))
        sys.exit(1)
    size = sum(p.stat().st_size for p in APP.rglob("*") if p.is_file()) / 2**20
    print(f"built {APP} — {len(copied)} dylibs, {len(list(PLUGINS.iterdir()))} plugins, {size:.0f} MB")


if __name__ == "__main__":
    main()

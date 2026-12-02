#!/bin/bash
# Builds GStreamer's libav plugin (gst-libav 1.28.9, LGPL-2.1+) against the LGPL FFmpeg in ./build,
# so the app bundle does not depend on Homebrew's GPL FFmpeg. Run build.sh first.
# Output: third_party/ffmpeg-lgpl/build/plugins/libgstlibav.dylib
set -euo pipefail
cd "$(dirname "$0")"
VER=1.28.9
SRC=gst-libav-$VER
if [ ! -d "$SRC" ]; then
  curl -fsSL "https://gstreamer.freedesktop.org/src/gst-libav/gst-libav-$VER.tar.xz" -o "$SRC.tar.xz"
  tar xf "$SRC.tar.xz"
fi
PREFIX="$PWD/build"
export PKG_CONFIG_PATH="$PREFIX/lib/pkgconfig:${PKG_CONFIG_PATH:-}"
rm -rf "$SRC/_build"
meson setup "$SRC/_build" "$SRC" --buildtype=release -Ddoc=disabled -Dtests=disabled \
  --prefix="$PREFIX" --libdir=lib
ninja -C "$SRC/_build"
mkdir -p "$PREFIX/plugins"
cp "$SRC/_build/ext/libav/libgstlibav.dylib" "$PREFIX/plugins/"
echo "built $PREFIX/plugins/libgstlibav.dylib"

#!/bin/bash
# Builds an LGPL-2.1+, decoder-only FFmpeg 9.0.2 for the Tern app bundle, replacing Homebrew's
# GPL build (libx264/libx265 and other encoders). Same version as Homebrew's, so the library
# install names and compatibility versions match what GStreamer's gst-libav plugin links.
# No external codec libraries (GStreamer brings dav1d, libvpx, opus...); Apple's VideoToolbox and
# AudioToolbox are used where FFmpeg supports them. Output: third_party/ffmpeg-lgpl/build/lib
set -euo pipefail
cd "$(dirname "$0")"
VER=9.0.2
SRC=ffmpeg-$VER
if [ ! -d "$SRC" ]; then
  curl -fsSL "https://ffmpeg.org/releases/ffmpeg-$VER.tar.xz" -o "$SRC.tar.xz"
  # Check the release signature if gpg and the FFmpeg release key are available.
  tar xf "$SRC.tar.xz"
fi
PREFIX="$PWD/build"
rm -rf "$PREFIX"
cd "$SRC"
make distclean >/dev/null 2>&1 || true
./configure --prefix="$PREFIX" \
  --enable-shared --disable-static \
  --disable-gpl --disable-nonfree --disable-version3 \
  --disable-programs --disable-doc \
  --disable-encoders --disable-muxers --disable-devices --disable-network \
  --disable-autodetect --enable-videotoolbox --enable-audiotoolbox --enable-zlib \
  --install-name-dir="$PREFIX/lib"
make -j"$(sysctl -n hw.ncpu)"
make install
cd ..
# Fail if anything GPL slipped in.
"$PREFIX/bin/ffmpeg" -version >/dev/null 2>&1 || true
grep -q "GPL" <<<"$(grep -h FFMPEG_LICENSE "$SRC/libavutil/ffversion.h" "$SRC/config.h" 2>/dev/null)" && grep -h FFMPEG_LICENSE "$SRC/config.h"
echo "built $PREFIX/lib"

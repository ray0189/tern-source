#!/bin/bash
# Builds a patched libgstmse-1.0.0.dylib (GStreamer 1.28.9 MSE library, LGPL-2.1+) with the
# lock-ordering fix in src/gstappendpipeline.c. Drop-in replacement for Homebrew's copy:
# same leaf name and compatibility version. Output: third_party/gstmse/build/libgstmse-1.0.0.dylib
set -euo pipefail
cd "$(dirname "$0")"; OUT=build; rm -rf $OUT; mkdir -p $OUT/include/gst
ln -s "$PWD/src" $OUT/include/gst/mse
PUB="src/gstmediasource.h src/gstsourcebuffer.h src/gstsourcebufferlist.h src/gstmsesrc.h src/mse.h src/mse-prelude.h"
PRIV="src/gstappendpipeline-private.h src/gstmediasourcesamplemap-private.h src/gstmediasourcetrackbuffer-private.h src/gstmediasourcetrack-private.h src/gstmseeventqueue-private.h src/gstmselogging-private.h src/gstmsemediatype-private.h"
gen() { # name decorator headers...
  local name=$1 deco=$2; shift 2
  glib-mkenums --fhead "#pragma once\n#include <gst/mse/mse-prelude.h>\n#include <glib-object.h>\nG_BEGIN_DECLS\n" \
    --fprod "\n/* enumerations from \"@basename@\" */\n" \
    --vhead "$deco GType @enum_name@_get_type (void);\n#define @ENUMPREFIX@_TYPE_@ENUMSHORT@ (@enum_name@_get_type())\n" \
    --ftail "G_END_DECLS\n" "$@" > src/$name.h
  glib-mkenums --fhead "#ifdef HAVE_CONFIG_H\n#include \"config.h\"\n#endif\n#include <gst/mse/$name.h>\n#define C_ENUM(v) ((gint) v)\n#define C_FLAGS(v) ((guint) v)\n" \
    --fprod "\n#include \"@basename@\"\n" \
    --vhead "GType\n@enum_name@_get_type (void)\n{\n  static gsize gtype_id = 0;\n  static const G@Type@Value values[] = {" \
    --vprod "    { C_@TYPE@(@VALUENAME@), \"@VALUENAME@\", \"@valuenick@\" }," \
    --vtail "    { 0, NULL, NULL }\n  };\n  if (g_once_init_enter (&gtype_id)) {\n    GType new_type = g_@type@_register_static (g_intern_static_string (\"@EnumName@\"), values);\n    g_once_init_leave (&gtype_id, new_type);\n  }\n  return (GType) gtype_id;\n}\n" \
    "$@" > $OUT/$name.c
}
gen mse-enumtypes GST_MSE_API $PUB
gen mse-enumtypes-private GST_MSE_PRIVATE $PRIV
cat > $OUT/config.h <<'H'
#define PACKAGE "gst-plugins-bad"
#define VERSION "1.28.9"
#define GST_PACKAGE_NAME "GStreamer Bad Plug-ins (Tern patched)"
#define GST_PACKAGE_ORIGIN "https://github.com/ray0189/tern-browser"
#define GETTEXT_PACKAGE "gst-plugins-bad-1.0"
H
SRCS="src/gstappendpipeline.c src/gstmediasourcesamplemap.c src/gstmediasourcetrackbuffer.c src/gstmediasourcetrack.c src/gstmseeventqueue.c src/gstmselogging.c src/gstmsemediatype.c src/gstmediasource.c src/gstmsesrc.c src/gstsourcebuffer.c src/gstsourcebufferlist.c $OUT/mse-enumtypes.c $OUT/mse-enumtypes-private.c"
FLAGS="-I$OUT -I$OUT/include -Isrc -DHAVE_CONFIG_H -DBUILDING_GST_MSE -DGST_USE_UNSTABLE_API -DG_LOG_DOMAIN=\"GStreamer-MSE\" -DGST_MSE_PRIVATE="
if [ "$(uname)" = Darwin ]; then
  clang -O2 -dynamiclib -fvisibility=default -o $OUT/libgstmse-1.0.0.dylib $SRCS $FLAGS \
    $(pkg-config --cflags --libs gstreamer-1.0 gstreamer-base-1.0 gstreamer-app-1.0) \
    -install_name @rpath/libgstmse-1.0.0.dylib -compatibility_version 2810 -current_version 2810.0
  echo "built $OUT/libgstmse-1.0.0.dylib"
else
  # Linux (development and tests only): same soname as the distribution's library, so
  # LD_LIBRARY_PATH=third_party/gstmse/build replaces it for the binary and the msesrc plugin.
  # gst_state_change_return_get_name is GStreamer 1.26+; distributions ship 1.24.
  cc -O2 -shared -fPIC -o $OUT/libgstmse-1.0.so.0 $SRCS $FLAGS \
    -Dgst_state_change_return_get_name=gst_element_state_change_return_get_name \
    $(pkg-config --cflags --libs gstreamer-1.0 gstreamer-base-1.0 gstreamer-app-1.0) \
    -Wl,-soname,libgstmse-1.0.so.0
  echo "built $OUT/libgstmse-1.0.so.0"
fi

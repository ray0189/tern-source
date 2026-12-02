#!/bin/bash
# Generates Tern's media test corpus (synthetic, licence-free test patterns) with FFmpeg.
set -euo pipefail
out="${1:-$(dirname "$0")/media}"; mkdir -p "$out"; cd "$out"
v() { echo "-f lavfi -i testsrc2=size=$1:rate=$2"; }
a="-f lavfi -i sine=frequency=440:sample_rate=48000"
enc() { local name=$1; shift; [ -f "$name" ] || { echo "encoding $name"; ffmpeg -v error -y "$@" "$name"; }; }
enc h264_1080p60.mp4  $(v 1920x1080 60) $a -t 10 -c:v libx264 -preset veryfast -profile:v high -pix_fmt yuv420p -c:a aac -b:a 128k
enc hevc_1080p60.mp4  $(v 1920x1080 60) $a -t 10 -c:v libx265 -preset ultrafast -tag:v hvc1 -pix_fmt yuv420p -c:a aac
enc vp9_1080p60.webm  $(v 1920x1080 60) $a -t 10 -c:v libvpx-vp9 -deadline realtime -cpu-used 8 -row-mt 1 -b:v 6M -c:a libopus
enc av1_1080p60.webm  $(v 1920x1080 60) $a -t 10 -c:v libsvtav1 -preset 11 -crf 35 -c:a libopus
enc h264_2160p60.mp4  $(v 3840x2160 60) $a -t 8 -c:v libx264 -preset ultrafast -profile:v high -level 5.2 -pix_fmt yuv420p -c:a aac
enc hevc_2160p60.mp4  $(v 3840x2160 60) $a -t 8 -c:v libx265 -preset ultrafast -tag:v hvc1 -pix_fmt yuv420p -c:a aac
enc hevc10_hdr_2160p60.mp4 $(v 3840x2160 60) $a -t 8 -c:v libx265 -preset ultrafast -tag:v hvc1 -pix_fmt yuv420p10le \
    -x265-params "colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:hdr10=1" -c:a aac
enc vp9_2160p60.webm  $(v 3840x2160 60) $a -t 8 -c:v libvpx-vp9 -deadline realtime -cpu-used 8 -row-mt 1 -b:v 20M -c:a libopus
enc av1_2160p60.webm  $(v 3840x2160 60) $a -t 8 -c:v libsvtav1 -preset 12 -crf 40 -c:a libopus
enc aac.m4a  $a -t 10 -c:a aac -b:a 160k
enc opus.ogg $a -t 10 -c:a libopus -b:a 96k
enc flac.flac $a -t 10 -c:a flac
enc mp3.mp3 $a -t 10 -c:a libmp3lame -b:a 160k
enc vorbis.ogg $a -t 10 -c:a vorbis -strict -2 -ac 2
ls -la

# Real PQ (HDR10) test chart: patches with known luminance, BT.2020 primaries.
# Top row grey at 10/100/203/400/1000 nits; bottom row BT.2020 red/green/blue/white at 203 nits, white at 1000.
pq='pow((0.8359375+18.8515625*pow(L/10000,0.1593017578125))/(1+18.6875*pow(L/10000,0.1593017578125)),78.84375)'
lum_top='if(lt(X,W/5),10,if(lt(X,2*W/5),100,if(lt(X,3*W/5),203,if(lt(X,4*W/5),400,1000))))'
mk() { echo "1023*${pq//L/($1)}"; }
gray="$(mk "$lum_top")"
r_b="if(lt(X,W/5),$(mk 203),if(lt(X,3*W/5),0,if(lt(X,4*W/5),$(mk 203),$(mk 1000))))"
g_b="if(lt(X,W/5),0,if(lt(X,2*W/5),$(mk 203),if(lt(X,3*W/5),0,if(lt(X,4*W/5),$(mk 203),$(mk 1000)))))"
b_b="if(lt(X,2*W/5),0,if(lt(X,3*W/5),$(mk 203),if(lt(X,4*W/5),$(mk 203),$(mk 1000))))"
if [ ! -f pq_chart_1080p.mp4 ]; then
  echo "encoding pq_chart_1080p.mp4"
  ffmpeg -v error -y -f lavfi -i color=black:size=1920x1080:rate=30 -t 6 \
    -vf "format=gbrp10le,geq=r='if(lt(Y,H/2),$gray,$r_b)':g='if(lt(Y,H/2),$gray,$g_b)':b='if(lt(Y,H/2),$gray,$b_b)',scale=out_color_matrix=bt2020nc:out_range=tv,format=yuv420p10le" \
    -c:v libx265 -preset ultrafast -tag:v hvc1 -x265-params "colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:range=limited:hdr10=1:max-cll=1000,400:master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,1)" \
    -color_primaries bt2020 -color_trc smpte2084 -colorspace bt2020nc pq_chart_1080p.mp4
fi
# The same chart rendered directly as SDR (the expected tone-mapped look) for comparison.

# HLG test chart: neutral patches whose *display* luminance (1000-nit HLG display, system gamma 1.2)
# is 10/100/203/400/1000 nits, so a correct renderer shows the same greys as the PQ chart.
hlg='if(lte(S,1/12),sqrt(3*S),0.17883277*log(12*S-0.28466892)+0.55991073)'
mkh() { local s="pow(($1)/1000,1/1.2)"; echo "1023*${hlg//S/($s)}"; }
hg="$(mkh "$lum_top")"
if [ ! -f hlg_chart_1080p.mp4 ]; then
  echo "encoding hlg_chart_1080p.mp4"
  ffmpeg -v error -y -f lavfi -i color=black:size=1920x1080:rate=30 -t 6 \
    -vf "format=gbrp10le,geq=r='$hg':g='$hg':b='$hg',scale=out_color_matrix=bt2020nc:out_range=tv,format=yuv420p10le" \
    -c:v libx265 -preset ultrafast -tag:v hvc1 -x265-params "colorprim=bt2020:transfer=arib-std-b67:colormatrix=bt2020nc:range=limited" \
    -color_primaries bt2020 -color_trc arib-std-b67 -colorspace bt2020nc hlg_chart_1080p.mp4
fi

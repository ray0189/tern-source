#!/usr/bin/env python3 -I
"""Sample the 10 chart patches from a Tern `screenshot` PPM of video.html?bare=1."""
import sys, re
data = open(sys.argv[1], 'rb').read()
m = re.match(rb'P6\n# scale=([\d.]+)\n(\d+) (\d+)\n255\n', data)
scale, w, h = float(m.group(1)), int(m.group(2)), int(m.group(3))
px = data[m.end():]
rows = []
for row in (0, 1):
    vals = []
    for col in range(5):
        x = int((640 * (col + 0.5) / 5) * scale); y = int((360 * (0.25 + 0.5 * row)) * scale)
        i = (y * w + x) * 3
        vals.append(tuple(px[i:i + 3]))
    rows.append(vals)
for r in rows: print(' '.join(str(list(v)) for v in r))

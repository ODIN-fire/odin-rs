#
# Copyright 2026 Peter Mehlitz
#
# Licensed under the Apache License, Version 2.0 (the "License");
# you may not use this file except in compliance with the License.
# You may obtain a copy of the License at
#
#    http://www.apache.org/licenses/LICENSE-2.0
#
# Unless required by applicable law or agreed to in writing, software
# distributed under the License is distributed on an "AS IS" BASIS,
# WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
# See the License for the specific language governing permissions and
# limitations under the License.
#

"""generate the grayscale GLM Flash Extent Density (FED) concept diagram used in odin_goesr.md

usage (from the odin_goesr directory):  python3 doc/mksvg.py [<output.svg>]
(default output is ../odin_book/src/img/glm-fed.svg). Only uses the Python standard library.
Panel 3 is rendered by the SVG viewer (feGaussianBlur + discrete alpha transfer on the panel 2 cells)
"""
import os, sys

CELL = 10            # px per FED grid cell (0.02° ~ 2km)
NC = 20              # grid cells per panel side
PIX = 4 * CELL       # GLM pixel (~8km)
PW = NC * CELL       # panel width
TOP = 50
X0 = [20, 280, 540]
W, H = 760, 485

# GLM pixel lattice offset within the panel, and the events of two flashes (pixel col,row)
OFF = (2 * CELL + 5, 3 * CELL + 5)   # lattice is not aligned with the FED grid
A = [(0, 0), (1, 0), (1, 1), (2, 1), (0, 1)]
B = [(1, 1), (2, 1), (2, 2), (3, 2), (2, 3)]

def pix_rect(p):
    return OFF[0] + p[0] * PIX, OFF[1] + p[1] * PIX

def covered(flash):
    # FED cells whose center is inside of any of the flash event footprints
    cells = set()
    for p in flash:
        x, y = pix_rect(p)
        for r in range(NC):
            for c in range(NC):
                cx, cy = (c + 0.5) * CELL, (r + 0.5) * CELL
                if x <= cx < x + PIX and y <= cy < y + PIX: cells.add((r, c))
    return cells

ca, cb = covered(A), covered(B)
counts = {}
for cell in ca: counts[cell] = counts.get(cell, 0) + 1
for cell in cb: counts[cell] = counts.get(cell, 0) + 1

o = []
o.append(f'<?xml version="1.0" encoding="utf-8"?>')
o.append(f'<svg viewBox="0 0 {W} {H}" width="100%" height="100%" version="1.1" xmlns="http://www.w3.org/2000/svg">')
o.append('''<defs>
<marker id="arrow" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse"><path d="M 0 1 L 9 5 L 0 9 Z" fill="#000000"/></marker>
<pattern id="hatch" width="6" height="6" patternUnits="userSpaceOnUse" patternTransform="rotate(45)"><line x1="0" y1="0" x2="0" y2="6" stroke="#000000" stroke-width="1"/></pattern>
<filter id="fedsmooth" x="0" y="0" width="100%%" height="100%%" color-interpolation-filters="sRGB">
  <feGaussianBlur in="SourceAlpha" stdDeviation="12"/>
  <feComponentTransfer><feFuncA type="discrete" tableValues="0 0.2 0.45 0.7 0.9"/></feComponentTransfer>
</filter>
<clipPath id="clip3"><rect x="0" y="0" width="%d" height="%d"/></clipPath>
</defs>''' % (PW, PW))
o.append(f'<rect x="0" y="0" width="{W}" height="{H}" fill="#FFFFFF"/>')
FONT = 'font-family="Arial" fill="#000000"'

def text(x, y, s, size=13, anchor="middle", style="normal"):
    o.append(f'<text x="{x}" y="{y}" font-size="{size}" {FONT} font-style="{style}" text-anchor="{anchor}">{s}</text>')

def grid(x0):
    o.append(f'<g transform="translate({x0},{TOP})">')
    for i in range(NC + 1):
        o.append(f'<line x1="{i*CELL}" y1="0" x2="{i*CELL}" y2="{PW}" stroke="#C8C8C8" stroke-width="0.5"/>')
        o.append(f'<line x1="0" y1="{i*CELL}" x2="{PW}" y2="{i*CELL}" stroke="#C8C8C8" stroke-width="0.5"/>')
    o.append('</g>')

def frame(x0):
    o.append(f'<rect x="{x0}" y="{TOP}" width="{PW}" height="{PW}" fill="none" stroke="#000000" stroke-width="1"/>')

# panel 1: events of two flashes with their GLM pixel footprints
x0 = X0[0]
text(x0 + PW/2, 22, "1. flash event footprints", 14)
text(x0 + PW/2, 38, "GLM pixels (~8-14km) on 2km FED grid", 11, style="italic")
grid(x0)
o.append(f'<g transform="translate({x0},{TOP})">')
for p in A:
    x, y = pix_rect(p)
    o.append(f'<rect x="{x}" y="{y}" width="{PIX}" height="{PIX}" fill="url(#hatch)" fill-opacity="0.5" stroke="#000000" stroke-width="1.5"/>')
for p in B:
    x, y = pix_rect(p)
    o.append(f'<rect x="{x}" y="{y}" width="{PIX}" height="{PIX}" fill="#808080" fill-opacity="0.35" stroke="#000000" stroke-width="1.5" stroke-dasharray="5,3"/>')
for p in A:
    x, y = pix_rect(p)
    o.append(f'<circle cx="{x+PIX/2-4}" cy="{y+PIX/2-4}" r="3" fill="#000000"/>')
for p in B:
    x, y = pix_rect(p)
    o.append(f'<circle cx="{x+PIX/2+4}" cy="{y+PIX/2+4}" r="3" fill="#FFFFFF" stroke="#000000" stroke-width="1"/>')
o.append('</g>')
frame(x0)
ly = TOP + PW + 18
o.append(f'<rect x="{x0}" y="{ly-10}" width="14" height="12" fill="url(#hatch)" stroke="#000000"/>')
o.append(f'<circle cx="{x0+7}" cy="{ly-4}" r="3" fill="#000000"/>')
text(x0 + 20, ly, "events of flash A", 11, "start")
o.append(f'<rect x="{x0+110}" y="{ly-10}" width="14" height="12" fill="#808080" fill-opacity="0.35" stroke="#000000" stroke-dasharray="3,2"/>')
o.append(f'<circle cx="{x0+117}" cy="{ly-4}" r="3" fill="#FFFFFF" stroke="#000000"/>')
text(x0 + 130, ly, "flash B", 11, "start")

# panel 2: FED counts (each flash counts once per cell)
x0 = X0[1]
text(x0 + PW/2, 22, "2. FED grid (server)", 14)
text(x0 + PW/2, 38, "flashes per cell, each flash counts once", 11, style="italic")
grid(x0)
o.append(f'<g transform="translate({x0},{TOP})">')
for (r, c), n in counts.items():
    gray = {1: "#B4B4B4", 2: "#5A5A5A"}[n]
    o.append(f'<rect x="{c*CELL}" y="{r*CELL}" width="{CELL}" height="{CELL}" fill="{gray}"/>')
o.append('</g>')
frame(x0)
o.append(f'<rect x="{x0}" y="{ly-10}" width="14" height="12" fill="#B4B4B4" stroke="#000000" stroke-width="0.5"/>')
text(x0 + 20, ly, "1 flash", 11, "start")
o.append(f'<rect x="{x0+80}" y="{ly-10}" width="14" height="12" fill="#5A5A5A" stroke="#000000" stroke-width="0.5"/>')
text(x0 + 100, ly, "2 flashes (A and B)", 11, "start")

# panel 3: smoothed and interpolated display (rendered with an SVG blur + discrete alpha bands)
x0 = X0[2]
text(x0 + PW/2, 22, "3. smoothed display (server + client)", 14)
text(x0 + PW/2, 38, "Gaussian σ 2.5km, interpolated, color bands", 11, style="italic")
o.append(f'<g transform="translate({x0},{TOP})" clip-path="url(#clip3)">')
o.append('<g filter="url(#fedsmooth)">')
o.append(f'<rect x="0" y="0" width="{PW}" height="{PW}" fill="#FFFFFF" fill-opacity="0"/>')
for (r, c), n in counts.items():
    o.append(f'<rect x="{c*CELL}" y="{r*CELL}" width="{CELL}" height="{CELL}" fill="#000000" fill-opacity="{0.42*n}"/>')
o.append('</g></g>')
frame(x0)
text(x0, ly, "color thresholds on interpolated values", 11, "start")

# pipeline
py = TOP + PW + 55
text(W/2, py, "processing pipeline", 14)
boxes_srv = ["read 20s GLM file", "sparse FED of file", "sum over window (5min)", "Gaussian smoothing", "sqrt16 PNG"]
boxes_cli = ["crop to data", "bilinear upsample", "color LUT", "Cesium image layer"]
bw, bh, gap = 128, 34, 18

def boxes(labels, x, y, title):
    n = len(labels)
    tw = n * bw + (n - 1) * gap
    o.append(f'<rect x="{x-8}" y="{y-22}" width="{tw+16}" height="{bh+30}" fill="none" stroke="#808080" stroke-width="1" stroke-dasharray="4,3" rx="4"/>')
    text(x, y - 8, title, 11, "start", "italic")
    for i, s in enumerate(labels):
        bx = x + i * (bw + gap)
        o.append(f'<rect x="{bx}" y="{y}" width="{bw}" height="{bh}" fill="#EEEEEE" stroke="#000000" stroke-width="1" rx="3"/>')
        text(bx + bw/2, y + bh/2 + 4, s, 11)
        if i > 0:
            o.append(f'<line x1="{bx-gap}" y1="{y+bh/2}" x2="{bx-2}" y2="{y+bh/2}" stroke="#000000" stroke-width="1" marker-end="url(#arrow)"/>')
    return x + tw

sy = py + 34
sx = (W - (5 * bw + 4 * gap)) / 2
se = boxes(boxes_srv, sx, sy, "server: GoesrGlmActor (per satellite)")
cy = sy + 98
cx = (W - (4 * bw + 3 * gap)) / 2
boxes(boxes_cli, cx, cy, "client: browser, only for satellites with enabled FED")
# notice arrow from PNG to crop
o.append(f'<path d="M {se - bw/2} {sy+bh} L {se - bw/2} {sy+bh+20} L {cx + bw/2} {sy+bh+20} L {cx + bw/2} {cy-24}" fill="none" stroke="#000000" stroke-width="1" marker-end="url(#arrow)"/>')
text(cx + bw/2 + 8, sy + bh + 35, "websocket notice + HTTP file request (immutable, cached)", 11, "start", "italic")

o.append('</svg>')
out = sys.argv[1] if len(sys.argv) > 1 else os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "odin_book", "src", "img", "glm-fed.svg")
open(out, "w").write("\n".join(o) + "\n")

# CPU NV12 and P010 conversion

## What would disprove the change

Baseline `457d853f9`. Neither 41 B/px nor a reduction to 12–16 B/px is measured.
Count the same boundary on both versions, from finished canvas storage through
the last Y and CbCr store. Report scratch and destination initialization, repeat
comparisons and copies separately from payload. A dense RGBA8 canvas costs
4 B/px to read. A float RGBA canvas already costs 16 B/px to read. Even with
one pass and no scratch, the latter plus NV12 or P010 costs 17.5 or 19 B/px
for complete cells. The target cannot cover arbitrary float input on that basis.
The baseline already fuses float compositing and conversion for exact geometry.
It also distinguishes RGB8 project rounding from deep P010.

Reject a shortcut if it changes any output byte against the corresponding
reference, including background under translucent edges, chroma across a
one-pixel edit, spatial dither, odd-edge counts, padding and P010 low bits.
Compare byte canvases with ordinary packed RGB8 then planar conversion.
Compare deep P010 with float Main10, including a ramp with more than 256
distinct luma codes. A byte-derived reference would hide a precision loss.

For future measurement, alternate baseline and candidate CPU exports at fixed
thread counts and codec settings on the demo, static titles, separated cards,
moving overlays, dense footage and effect-heavy scenes at HD and 4K. Include
alpha over a coloured background, deep gradients, odd sizes and a dithered
NV12 control. Separate eligible pairs from fallbacks. Record logical traffic,
hardware memory counters, conversion time and end-to-end time separately.
A scratch copy on an unchanged borrowed pair defeats the copy-elimination
claim. No repeatable time saving or a material regression on dense controls
would reject a general speedup claim. No builds or measurements were run.

## Scope of the candidate

The RGB8 row sink borrows unchanged base spans and draws pending layers into
premultiplied row scratch. It composites while feeding the matrix. For a dense
borrowed pair this removes a 4 B/px scratch write and 4 B/px reread, plus the
separate alpha inspection or flattening pass. Source and final output payload
plus one zero initialization of the destination total 7 B/px for NV12 and
10 B/px for P010, **before** comparisons, cache effects and allocation costs.
Those are accounting terms, not measured bandwidth. Overlay drawing, full
canvas rendering, patch cloning and encoder submission have separate costs.

Native conversion shares the top row's luma and unrounded chroma differences
only for bit-identical row blocks without spatial dither. The added comparison
can cost more than it saves on footage. Both chroma contributions still enter
the sum in raster order. Deep P010 stays on the float path. An 8-bpc project
still rounds RGB to bytes and cannot recover detail lost before conversion.

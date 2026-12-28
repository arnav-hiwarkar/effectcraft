# Text / shape / color render ideas — tentacle sweep (2026-12-28)

Ideas only for new render engine. Sources: open storytold/effectcraft PRs (400 sampled + title search) + internet.

## Verdict
Biggest gap: text/shape are rasterized early into full buffers. New engine should keep them **symbolic (glyph runs / paths) until sink**, rasterize only painted rect/tiles at sink scale, cache shaping + glyph coverage separately from paint. Color should be **one fused transform per node chain**, not per-effect conversions.

## Open PR ideas worth stealing (design, not code)
| PR | Idea | Take |
|---|---|---|
| #5341 | Font fallback: read each font file once, cache cmap coverage ranges | Font inventory as cached CAS node; never rescan per block/frame |
| #2425 | Lazy fallback faces, hold each once (271→140MB idle macOS, claimed) | Lazy font loading + shared Arc, memory governor accounting |
| #1972 | Refresh cached text layouts after font registration | Layout cache key must include font-set generation |
| #5626 | Text longer than 16384px raster limit drawn at lower scale, buffer carries scale | Raster scale as explicit node property; tile instead of clamp in new engine |
| #5364 | SVG text imports as outlines | Text→outline conversion as graph node, reusable for masks/shapes |
| #5792 | Create Shapes/Masks from Text as shown | Shaped/animated text state is source of truth, not raw string |
| #5360 | Sub-quarter-pixel outlines no longer vanish/blink | Analytic coverage, not threshold raster; temporal stability gate |
| #4879 | Styled layer composites only painted rectangle (1.80→0.95 CPU-s title, claimed) | Painted-rect ROI for styles/shadows/text — generalise everywhere |
| #4135 | GPU ROI + layer culling + effect ROI cropping | ROI contract for text/shape nodes too |
| #5701 | Verify LUT fidelity before shrinking cube | LUT reduction needs error budget + verification, never silent |
| #3499 | OCIO invert 1D LUT in place, no table copy per pixel | No per-pixel allocations in color ops; in-place/pooled |
| #4080 | Per-project OCIO config + studio default + $OCIO override | Color config as project node in identity hash |
| #5392/#5442 | LUT/OCIO cache invalidation + read-root confinement | File-backed color nodes: content hash + permission-aware cache |
| #5611 | Bound HDR luma stencil coverage 0–1 in 32bpc | Coverage/alpha invariants in HDR; test per blend/matte |
| #4174 | Text gradient fill native | Gradient as paint node, not rasterized texture |
| #5339 | Shape Repeater shared copy budget | Instance/repeater budgets in governor; instancing not copies |
| #4945 | Text background box follows text size | Layout-derived bounds feed ROI/dirty rect |

Most other text/shape PRs are AE-parity correctness, not architecture — useful as test corpus, not design.

## Internet steals
- **Shaping cache separate from raster**: HarfBuzz-style shaping (Unicode→glyphs/positions) cached by (text, font, features, direction); animators then transform glyph instances without reshaping. https://font.io/blog/webgl-webgpu-text
- **MSDF glyph atlas**: multi-channel SDF keeps sharp corners, scales/rotates, outlines/glow cheap in shader; dynamic atlas + CJK/memory budget is the hard part. Sweet spot vs bitmap atlas. https://glonce.com/slug-patent-now-public-domain-gpu-text-rendering/
- **Slug / analytic Bézier coverage**: glyphs/shapes as curves in GPU buffer, per-pixel winding/coverage, resolution-independent, no atlas; patent dedicated public domain 2026-03-17 per source. Best fit for export-quality text at any scale. Same URL above.
- **Vello sparse strips**: GPU compute tile raster (4×4), analytic AA, retained intermediates skip unchanged parts; path data bandwidth ≪ pixels. Model for shape/mask/text unified rasterizer. https://ginokent.github.io/en/posts/2026-03-01-svg-animation-rendering/
- **Retained symbolic scene**: shapes/text/masks/gradients stay vector until sink forces raster at sink resolution; moved shape dirties swept bounds only (Graphite-style, from earlier browser research).
- **OCIO fusion**: compile config conversion to optimised op list / generated GPU shader + LUT textures; compose 1D LUTs, only compose 3D at lower quality presets; dynamic uniforms avoid recompile. Fuse color into adjacent pointwise effects. https://sparkles-docs.pages.dev/research/images/opencolorio ; https://mediacoding.dev/library/load-opencolorio-transforms-into-glsl
- **Precision per node**: half-float scene-linear working space, f32 only where HDR/math needs; avoid colorspace round-trips (each = full-frame pass).

## Proposed node model
```
TextNode: string+style ──shape(cache)──▶ GlyphRun ──layout/animators──▶ GlyphInstances
ShapeNode: path ops ──▶ Path (symbolic) ──repeater/trim/booleans──▶ PathInstances
Paint: fill/gradient/stroke/style as nodes, painted-rect + coverage bounds declared
Rasterize(sink scale, ROI/tiles): Slug/Vello analytic coverage OR MSDF atlas (preview) 
Color: source space ──▶ scene-linear (fused OCIO+pointwise) ──▶ sink transform once
```
Identity: hash(shaped run, font generation, paint, transform class, sink scale bucket, color config). Early cutoff: reshaped run hash unchanged ⇒ downstream clean.

## Risks / gates
- Hinting/small text: analytic/MSDF can differ from AE raster — byte/quality corpus per size, preview vs export fidelity contract.
- Variable fonts, RTL, emoji/color fonts, vertical text: shaping cache key completeness or wrong glyphs.
- MSDF atlas churn under animated text; Slug cost for huge glyph counts — measure both, hybrid by regime.
- LUT/OCIO fusion must respect lossless preset for export; draft presets preview-only.

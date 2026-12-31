# Raster census for text, shapes and masks

**A diagnostic. No speed claim.** It asks how much vector drawing repeats, before anyone builds
something that keeps text, shapes or masks as outlines for longer (#4301).

Run one export per process with `EFFECTCRAFT_RASTER_CENSUS=1` and `RUST_LOG=effectcraft_export=info`.
The log then has one `raster_census` line when the export succeeds or fails, not when it is cancelled.
Unset, or with any other value, nothing is counted. Pixels, cache keys and cache decisions
are the same either way.

Each of `Text`, `Shape` and `Mask` reports:

* `rasters`, `pixels`, `largest`: masks drawn on the CPU, their total area and the largest one.
  Text counts each run of glyphs, shapes each fill or stroke, masks each path and shutter
  sample. A feathered mask counts its padded grid.
* `outlines`: different outlines seen. An outline includes its fill rule, stroke, bold or mask
  expansion, not its colour.
* `exact`, `exact_pixels`: drawn before with the same outline, placement, size and feather. The
  earlier mask would have served.
* `moved`, `moved_pixels`: a known outline at a new scale, sub-pixel position, crop or feather.
  Only the outline could be kept, and the pixels are still needed.
* `untracked`: new masks after 1,048,576 different ones of that kind. They are neither repeats nor
  new, so a report with a nonzero value understates both.

## Limits

* Only drawing is counted. Work a cache already avoids does not appear, so cold and warm
  exports give different answers. A deferred or discarded plan is not counted either.
* Totals cover the whole process, including concurrent previews and Auto trials.
* `exact` is an upper bound on reusable masks. It ignores the memory needed to keep them and the
  time to look them up, and pixel counts are not time.
* Identities are 64-bit hashes, so a collision is possible but unlikely.
* SVG and PDF footage, paint strokes, extruded 3D text and shapes, and mask paths used by effects are
  drawn elsewhere and are not counted.
* Hashing outlines under one lock slows the export. Never time an export with the census on.

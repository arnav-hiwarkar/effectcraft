# Scene tuning for software H.264

**Experimental, off by default, unmeasured.** Set `EFFECTCRAFT_H264_SCENE_TUNE=1`
for a native file export through the host. Unset it for the baseline. The log
target `effectcraft_export` records the selected recipe. Direct callers can use
`effectcraft_export::h264_scene::export(job, even_groups, progress)`, which
returns the report and the recipe. The existing even-groups switch still
controls whether each keyframe interval gets an independent bitrate budget.

These are local recipes for the pinned Rust encoder. They need no external
encoder, new dependency, or optional craft-libs motion patch. They can change
the bitstream and the decoded picture. The numbers below are trial settings.

| Whole-export class | Adaptive quantization strength | Integer motion search |
| --- | --- | --- |
| Standard or unsupported | Encoder default (0.6 at this pin) | Extended |
| Animation, including cuts | Speed 0, Balanced and Quality 0.3 | Extended |
| StillImage | 0.8 | Seed and neighbour for Speed and Balanced, extended for Quality |

The classifier examines up to 16 layers on an 8-bit, full-size, progressive
RGB canvas. It accepts simple solids, fixed shape content and plain bundled
titles with supported transforms. A simple audio-only track can accompany
them. An animated transform or an interior layer boundary in the export span
selects Animation. A later unsupported layer vetoes tuning even when trimmed.
Hardware jobs, staged timelines, padded or cropped output, footage pictures,
effects, and unsupported graphs retain the ordinary path and its validation.

The choice stays fixed over the export, including restarts and independent
groups. Each changed recipe adds a version tag to the retained stream key.
Standard keeps the existing cache namespace. Bump a recipe tag if its settings
change. Classification grants no permission to repeat or omit a picture.

## What would disprove the hypothesis

The encoder raises the quantizer on high-variance blocks. Reducing this
penalty might preserve strokes in motion. Speed disables the variance pass
entirely. Lookahead can run concurrently with that pass, so the time saved on
the critical path may be zero. Stronger weighting on stills might reduce
banding at the cost of edge detail. Dropping extra search starts may save
little on stills already handled by skip prediction.

Pair cold exports with the switch off and on, keeping source, preset, rate,
thread count and group mode fixed. Measure total process wall time including
classification, encoder CPU time, output bytes and decoded quality against
the rendered reference. Sweep bitrate for equal-quality comparisons. Record
warm repeats and an edit separately. Check duration, frame count, presentation
order, audio sync, fine text and gradient banding. Inspect the logged recipe.

| Regime | Cases to compare |
| --- | --- |
| Static graphics | Bundled title, flat card, fine strokes over a gradient, 4K title |
| Changing graphics | Short interior card cut, moving bar, animated vector transforms, 4K motion |
| Mixed or render-bound | Demo, footage behind moving graphics, heavy effects, 4K camera footage |
| Format and safety controls | Alpha request, higher-depth project, 10-bit HEVC, odd dimensions, staged and hardware jobs |

Keep ordinary errors and output behavior in the controls. Require warm reuse
within a recipe and isolation across changed recipes. Reject a recipe on any
quality, timing, cache or rate regression, or if it delivers both less than
1.3× cold speedup and less than 10% size reduction at matched quality.
Even eliminating work entirely would require it to occupy at least 90% of
baseline wall time for a 10× speedup. No such measurement exists here.

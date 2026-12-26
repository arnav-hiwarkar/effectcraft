# Scene tuning for software H.264

## Returning pictures in ordinary software exports

On native builds the continuous H.264 movie caller can reuse a rendered
picture within a batch, for example when a title disappears for one frame
and then returns. The encoder still receives every frame in order with
continuous rate control. This uses the existing exact generated-art proof
for strict, settled CPU jobs with native 8-bit RGB output and no resize,
crop, hardware provider or per-frame log. The automatic path considers
3–64 frames and requires a returning pose that removes at least a third
of the separate runs. Consecutive holds alone stay on the damage path.
A plain, independent audio-only layer may accompany the artwork. Its
audio is mixed at the original times, even for identical pictures. Video,
proxies, solo switches and dependencies that can affect other layers
disqualify the soundtrack exception.

Set `EFFECTCRAFT_TESSERA_HOLDS=0` to disable this proof. An explicit
`EFFECTCRAFT_TESSERA=0` also disables it unless the individual switch
overrides that setting. Turning holds on explicitly retains the broader
experimental policy. Neither picture sharing nor the ordinary damage
comparison enables scene tuning or closed-group replay.

For conservative damage on shared 8-bit AVC planes, wide bands can retain
the queued picture when every converted luma and chroma code agrees.
The comparison uses at most 24 KiB of row scratch. Above 64 KiB of RGBA
it admits at most 512 KiB and 1/64 of the picture. A mismatch on those
bands returns to the normal parallel patcher.

## Reusing closed groups in a single export

This experiment works independently of scene tuning. It requires the existing
`EFFECTCRAFT_TESSERA_EVEN_GROUPS=1` rate policy in the native host. The
comparison baseline **must also enable even groups**. Giving each group a
fresh VBR controller can change quality compared with a continuous export.

| Additional switch | What the planner looks for |
| --- | --- |
| `EFFECTCRAFT_PERIOD_REPLAY=1` | Whole repeating periods of eligible generated solids aligned to group boundaries |
| `EFFECTCRAFT_SPLICE_REPLAY=1` | Repeated complete groups after an intro or between edits, with a fresh partial tail |

Splice planning takes precedence. Enabling exact holds also lets the splice
planner compare supported generated shapes and bundled titles. Keep both
replay switches off for the comparison run, including when using the
umbrella Tessera switch.

The built-in software encoder must use Speed, Balanced or Quality with
silent, 8-bit RGB output, a settled CPU renderer and independent groups of
2–256 frames. Planning covers at most 4096 pictures. It declines active disk
replay, staged output, hardware providers and unproven scenes. The ordinary
movie path still writes a sample at every tick.

Each encoder drains before the next group. A replay requires matching input
at every frame, a complete set of samples starting with an IDR, and a
permutation of the group's display ticks under the original track edit.
The IDR closes prediction references. The separate encoder resets rate
history. Neither condition alone suffices. The in-memory dictionary shares
the bounded reservation used by HEVC. A refused group is encoded fresh.
Disk capture resumes at the next fresh input.

Compare `packet_replay.planned_frames` with `packet_replay.muxed_frames` in
the timing receipt. Disk hits are counted separately in `reused_frames`.
The proposed 60-group hold case could avoid 59 group encodes. That is an
operation count. No end-to-end acceleration has been measured.

## Choosing a recipe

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

For native continuous exports, `EFFECTCRAFT_CONTINUOUS_SPILL=1` can be
combined with scene tuning. The host keeps the same strict file and cache
requirements as ordinary disk-backed export. Both storage modes use the same
recipe-specific key. Independent groups retain their own rate policy.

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

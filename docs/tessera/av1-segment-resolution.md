# AV1 segment resolution trial

The Linux `software-ladder` binary in `helpers/software` takes a full-size
raw master and writes one video-only IVF timeline. It is an offline
experiment. It does not alter the app's MP4 or WebM writers. Never feed
this output into the fixed-header MP4 helper. Changing an AV1 sequence
header can invalidate that writer's sample description.

## Running a pair

Use an operator-installed `aomenc` with the good-quality encoder and fixed
super-resolution support. Supply a trusted SHA-256 pin. The input must be a
regular, immutable, headerless file containing exactly the declared number
of tightly packed 8-bit progressive limited-range BT.709 I420 frames.
The raw format has no color or alpha metadata. Obtain these properties
from the exporter. The helper rejects odd dimensions and wrong byte counts.

The arguments after the output are width, height, frame-rate numerator and
denominator, picture count, decimal kbps, keyframe limit and threads. These
commands assume the binary is available on PATH and a 240-frame input.

```sh
software-ladder uniform "$AOMENC" "$PIN" master.i420 full.ivf 1920 1080 30000 1001 240 5000 120 4 --cuts 37,149
software-ladder adaptive "$AOMENC" "$PIN" master.i420 mixed.ivf 1920 1080 30000 1001 240 5000 120 4 --cuts 37,149
```

Use a new destination on a filesystem supporting hard links. A failed
encoder or drain leaves no finished file. Output rows give requested start
frame, frame count and denominator. They do not confirm encoder behavior.

The verifier makes a fresh pair in a temporary directory. It requires
Python 3, ffprobe and FFmpeg with trace_headers, libdav1d and libvmaf.
It includes source analysis, encoder launches, pipe transfer and file
sync in encoder elapsed time. It excludes rendering and verification.

```sh
python3 helpers/software/tests/ladder_reference.py software-ladder "$AOMENC" "$PIN" master.i420 1920 1080 30000 1001 240 5000 120 4 --cuts 37,149
```

## Editorial boundaries

Pass `--cuts` followed by strictly increasing interior picture positions
separated by commas. Use the same output clock as
[Export](../../crates/export/src/cuts.rs). For each composition cut time,
take the first sampled picture at or after the cut, relative to the
selected span. Supply that picture's zero-based index. The raw helper
has no composition clock and does no second rounding. With cuts 37 and
149 the three shots contain 37, 112 and 91 pictures. Each nonfinal shot
must have at least two pictures. A one-picture tail is valid. Every
declared shot must fit the configured keyframe limit. The maximum is
1024 shots.

Both sides of a comparison restart at every listed cut, even when the
settings on either side agree. With no cut list the helper treats the
input as one continuous job. The encoder can still insert internal keys.
Keyframe multiples and changes in luma never create a delivery boundary.
The verifier rejects omitted, extra or displaced boundaries before
comparing the isolated and continuous decodes.

Within each adaptive shot the sharpest frame controls the setting. The
scan checks every horizontal neighbor in Y, U and V. Strong edges or
dense texture keep full width. Less detailed content requests 8/10 width
and very smooth content 8/12. There is no vertical reduction. The prepass
retains two frame slots. Subtle lettering can escape this heuristic.

Each new process gets full-sized input, the same rate target and matching
key and inter denominators. Its rate controller starts over. Each run must
start with a shown key and an in-band sequence header. The packet reader
checks the local grid before the writer assigns global IVF frame indices.
A new process can change the sequence header. The output therefore needs
an independent decoder and player trial even if all runs drain cleanly.

The verifier checks the observed denominator on every picture, decoded
geometry, picture count, timestamps, and decoded frame hashes across
continuous and isolated runs. Missing trace evidence fails the trial.
It compares mean VMAF and both pictures touching each transition against
the uniform encode, using the same original master. Reject losses above
two points or file growth above 5%. A single run is a control only.
Inspect text edges, chroma and pumping through each cut. Report actual
rate and reject an elapsed regression, even if quality holds. A single
pair is diagnostic. Alternate order and repeat for any speed claim.

## Regimes

- Use a crisp title, a slow soft gradient or glow and returning cards
  with two irregular cuts. Insert one picture into the first shot and
  shift both cuts. Verify that every later shot still decodes independently.
- Demo, moving art, footage and heavy effects can go either way. Measure
  the prepass and process startup cost at each cut. Sharp input remaining
  at full width is a negative control.
- At 4K, include the full extra source read and decoder-side upscaling.
  Input and rendering remain full resolution. Even the softest setting
  removes only a third of horizontal coded samples.
- Alpha, 10-bit and odd geometry are outside this helper's contract.

The revised Rust encoder path is unmeasured. It does not cache encoded
shots or rebuild audio. Independently decodable boundaries alone establish
neither content identity nor a whole-export speedup.

## Full-width screen experiment

Use the same source and arguments with the verifier's `--screen` flag.
Add `--text` for titles, cards and any mixed source containing text,
including ordinary adaptive super-resolution runs. Any frame with
lower VMAF than its control rejects a text trial. A good mean can hide
a single damaged glyph.

The Linux trial has two additional modes. `screen-control` classifies
each declared shot and starts plain good6 at every boundary.
`screen` uses the same boundaries and requests good6 screen tuning,
palette and intra block copy for graphics intervals. Both keep full
resolution. The classifier looks for a sharp edge and a small palette
with sparse transitions on every picture. A complex late frame on any
plane vetoes the whole shot. The decision is a heuristic, never
permission to skip drawing or copy a coded picture. Each `classified` row records
start, length and the graphics flag, including on the control. The
verifier compares the schedules and decodes every independent segment.
Actual use of palette and intra block copy still requires encoder evidence.

A single run measures video-only cost at one target. Require the separate
[screen gate](software-bd.md) across the full ladder and actual exports.
Drop the speed hypothesis below 1.3× at matched VMAF on either graphics
case. These experiments never change the application's default encoder.

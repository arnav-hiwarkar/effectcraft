# Decoder work per exported picture

Run the standalone `seek_census` example once per process. It opens a real
video file through MediaPool, builds a timeline at source cadence, and exports
a software H.264 movie with audio off. It snapshots process-wide GOP counters
after probing the source and again after Export returns. Other decoding in
the same process would contaminate the totals.

For a 0.27.1 comparison, use the identical example source in a clean build
of `2a24a6de40d9b8b9e00ec6bcf0aec9dddbeb4dcd` and in the candidate.
Build each with `cargo build --release --locked -p effectcraft-export --example seek_census`.
Record the commits, driver and input hashes, codec patches, thread count and
binary hashes. Use the same constant-rate video with at least 300 frames
and a single long closed GOP for the distant-position case. Confirm actual
sync samples before interpreting the results. Each output directory must be new.

```sh
target/release/examples/seek_census source.mp4 linear 0:120
target/release/examples/seek_census source.mp4 trimmed 180:120
target/release/examples/seek_census source.mp4 edits 0:37 180:29 50:54
target/release/examples/seek_census source.mp4 simultaneous 0+180:120
```

The first three jobs show one source position per picture. The last shows
two portions of the same file side by side. Repeat with an intra-only
source to separate cheap sync resets from costly preroll. Validate each
export's presentation times and decoded frames against its paired run
before interpreting wall time.

- `pictures_per_output` counts decoder output, including unwanted pictures.
- `packets_per_output` counts compressed samples fed, including lookahead.
  A delayed decoder can emit fewer pictures than samples supplied.
- `seeks` counts restarts. An intra-only source can restart frequently and
  still decode about one picture per output.
- A trimmed job can pay for its first preroll once. Increasing the output
  duration distinguishes this cost from repeated redecoding. Compare
  simultaneous reads to the demand for two positions per output.

Use this probe to diagnose source access. It exercises ordinary continuous
Export. For the separate cut-group experiment, pass interior composition
times to `effectcraft_export::export_cut_groups_async`. That mode flushes
one independent AVC encoder per shot, preserves the continuous audio clock,
and bypasses interval-based packet caches. The configured keyframe interval
must cover the longest shot. The test
`irregular_cuts_are_independent_in_display_order_even_after_a_one_frame_ripple`
checks random access after a one-frame trim at fractional cadence.

## Paired decoder receipts

Run the two builds from separate paths on the same moving constant-rate source.

```sh
python3 bench/export-pair/seek.py source.mp4 base/seek_census head/seek_census seek.jsonl
```

The runner alternates arm order across five pairs per case. It records source
sync positions, input and executable hashes, thread count, raw decoder counts
and output hashes. It checks presentation cadence, geometry, colour tags and
every native decoded frame against the first output in that case. A missing
final `complete` record means the comparison is incomplete. Keep the build
revisions and patch receipts alongside the JSON lines.

Read `pictures_per_output` beside `pictures_per_position`. The simultaneous
case needs two distinct source positions per output. A ratio near two per
output there is consistent with one decode per requested position. Compare
the trimmed and linear cases before diagnosing a repeated seek. In the
single-position case below 1.5 pictures per output, deprioritize redundant
decode work for that source. These ratios do not measure whole-export speed.

For each trimmed and simultaneous case, the runner also exports the first
30 pictures separately. It subtracts those decoder counts from the 120-picture
job for the same build and repeat. The suffix requests 90 more positions for
the trim and 180 for the split. A one-time preroll of 180 pictures can raise
the full trim ratio to 2.5 while the added pictures still cost one decode each.
The final `marginal_medians` summarize these estimates. Any negative difference
makes that metric unknown across the repeats. A different export plan or
decoder lookahead can change the difference between two cold jobs.

Use moving material with visibly different content at both offsets. Identical
linear and simultaneous decodes invalidate that witness. Compare single-sync
and all-intra inputs separately. Consistent incremental ratios below 1.5
deprioritize repeated decoding for that regime. An expensive first seek may
still affect short trims.

## Two distant decoder positions

Use `--long-gop` with the same pair of binaries on a moving CFR movie
whose first 1,200 pictures contain only two sync samples, at 0 and 600.
Use closed GOPs and verify the source encoding separately. Run once with
`--threads 1` and once with `--threads 2`, keeping the receipts separate.
These six jobs replace the default cases in this mode.

For 24 pictures starting at 0 and 600, export each position alone, then
both together. Repeat at 570 and 1170. The latter two positions can each
require decoding 570 pictures before the first requested one. Even perfect
sequential cursors might therefore emit 1,188 pictures for 24 split outputs.
That 49.5 pictures/output alone says little about avoidable work.

Read `pictures_vs_separate` and `packets_vs_separate` on the split cases.
Each divides the simultaneous count by the sum of the two isolated counts
from the same binary and repeat. Compare the deep starts against the sync
starts. Ratios consistently near one argue against repeated reconstruction.
Large ratios warrant a decoder trace. The sum of two process times is not
a fair speed reference because it includes two renders, encodes and muxes.
This screen measures software decoder work, not delivery-cache savings.

### Software H.264 cursor retention

The shared MP4 reader recognizes a return from one deep GOP to the next
sequential picture of a previously visited GOP. It retains one extra decoder
under the source mutex. The first return still reconstructs its prefix.
Further alternating requests can resume the two live reference chains.
The parked decoder releases its emitted pictures. The extra internal
reference memory is estimated from the last frame, not reserved by the pool.

Eligibility requires full-quality, budgeted H.264 reads, at least 64 packets
of prefix on each side, a single sample description and forward progress.
The extra decoder is single-threaded. The normal path handles an unavailable
decoder, short prefixes, reverse reads or a different access pattern. A draft
request or withdrawal of the read-ahead budget releases the parked state.
The current MediaPool budget reaches full-size 8-bit reads. Scaled requests,
float paths and hardware work need separate evidence.

Compare both decoder work and full export time against the pre-change
reader. Reject any changed decoded frame, timestamp or colour metadata.
Require substantial reduction relative to the isolated prefixes before
crediting cursor retention. No speed estimate follows from the prefix model.

### Decoder lifetime and hardware trial receipts

A parked cursor expires after one read-ahead window without a successful
handoff. Every read rechecks the frame-based budget estimate, including cache
hits. An active auxiliary cursor can continue sequentially after its peer
expires. At the next necessary decoder reset, it requests the original worker
count again. Setup failure leaves the reset single-thread decoder available.

The host `hardware_export --probe` receipt and its `--pair` rows also report
`pictures`, `packets`, `pictures_per_output` and `packets_per_output`.
Read `pictures_per_output` for emitted pictures. Legacy `decoded` and
`decoded_per_output` remain aliases for packet feeds. The counters cover
instrumented source decoders in that process. Zero on generated artwork
does not establish hardware decoding. A counter reset or draft output
invalidates a trial. These counts do not establish encoder quality parity.

### Falsify a tenfold seek improvement

Use `--abba` with either timeline set. For example, on a 1,200-frame
constant-rate source with closed GOPs starting at frames 0 and 600, run

```sh
python3 bench/export-pair/seek.py source.mp4 base/seek_census head/seek_census long.jsonl --abba --long-gop
```

This runs five blocks of base, head, head, base per case. The process clock
includes launch, source probing, composition setup, Export and exit. Export's
own wall timer is a separate clock. Input hashing and independent verification
stay outside both clocks. All runs must decode to the same pictures and
metadata for that case. The default five-pair diagnostic remains available.

Read `matched_abba` only on the final complete record. Each block ratio is
the sum of both baseline observations divided by the sum of both candidate
observations. For each clock, compare the median block ratio with the two
medians grouped by which arm ran first. The tenfold flag requires all six
values to reach 10. It applies to this case alone. Compare the linear,
sync and separate-position controls before extrapolating to other footage.

The picture and packet ratios describe work. The optional decoder model
divides process wall by process wall minus the accumulated decoder intervals
and takes the median. It assumes that all timed calls disappear and other
work stays fixed. Calls can overlap and the timer excludes sample reads,
cache work and lock waits. A missing, zero or process-sized aggregate
makes the model unavailable. It never contributes to the tenfold flag.

## Scene census and seek-storm decisions

Use the same driver on each revision. Alongside the example, copy
`bench/export-pair/src/scenes.rs` to the same relative path in each archive.
It shares the existing benchmark artwork, including the tree's attributed
intro. Record any difference in the demo source. The runner rejects output
mismatches between arms. Run on a host with room for a full uncompressed
movie in the results directory. A 48-frame RGB intro alone needs about
285 MiB before container overhead.

```sh
# One build can screen for avoidable work.
python3 -B bench/export-pair/seek.py source.mp4 head/seek_census head.jsonl --scenes
# Two builds are required to credit closure.
python3 -B bench/export-pair/seek.py source.mp4 base/seek_census head/seek_census pair.jsonl --scenes
# Inspect one job's CSV and the exported movie separately.
head/seek_census source.mp4 new-directory --scene moving 180:48
```

Use zero-based moving CFR material at 24000/1001 fps or higher. Keep the
300-frame minimum and the sync, motion and cadence requirements above.
The ordinary timeline cases still run, including the two simultaneous
positions. Each additional scene runs in three fresh processes per arm
and repeat. First export 48 frames of generated artwork alone. Then
export 12 and 48 frames with a real MediaPool video layer at 35% opacity
starting at source frame 180. The source supplies the output clock for
all three jobs. The overlay is centred at its native size. The timings
include writing uncompressed MOV, so compare decoder work within a scene.
These overlays are deliberately different workloads from a stock intro
or a synthetic frame callback.

| Class | Artwork | Output |
| --- | --- | --- |
| demo | Repository intro | 1920×1080 RGB |
| title | Moving text | 640×360 RGB |
| moving | 40 moving cards | 640×360 RGB |
| heavy | 40 motion-blurred cards with track mattes | 640×360 RGB |
| alpha | Moving cards without the background | 640×360 RGBA |
| odd | Moving cards on an odd grid | 641×359 RGB |

Each trial records emitted pictures per output, packet feeds, seeks,
cache counters, source demand and wall time. A generated control requires
zero pictures, feeds and seeks. Its per-position ratios are null.
A file overlay requires positive pictures and feeds, must change the
generated output and must match the short raw prefix. The alpha plane must
vary. The existing timeline, native frame hash and metadata comparisons
apply across all repetitions. Only use receipts ending in `complete: true`.

The final `decisions` use the long minus short counter deltas per added
source position. The following thresholds are screening heuristics.
At least two repeats must agree in each arm used for a conclusion.
Negative deltas, mixed trials and borderline work are inconclusive.

- `kill_repeated_picture_work` means 0.9–1.1 emitted pictures per added
  position. There is no sustained repeated-picture win here. If the
  regime is `near_unit_pictures_only`, inspect packet lookahead and restart
  overhead separately. Otherwise profile rendering, packing and encoding.
- `seek_storm_candidate` requires at least 1.5 pictures and 1.5 feeds per
  added position plus at least 0.1 restarts per added position. Trace cursor
  resets and compare the separate long-GOP controls before attributing cause.
  High decoder work alone gives `excess_without_frequent_seeks`.
- `seek_storm_closed` requires a candidate baseline and near-unit head
  for both pictures and feeds, below 0.1 restarts per added position.
  Every paired long job must also reduce total pictures, feeds and seeks.
  A candidate on both arms gives `seek_storm_persists`.

These labels cover sustained decoder work on the measured span. They
cannot settle initial preroll, hardware decoder coverage, audio seeks,
10-bit delivery, or whole-export speed. The optional `--long-gop` run
retains its independent-prefix comparison and has no marginal verdict.

With two builds, `--scenes --abba` uses the same five timing blocks.
Generated controls retain their raw clocks and hashes. They have no
decoder demand, so their zero counts do not enter `matched_abba` ratios.
The seek verdict is independent of the clock comparison.

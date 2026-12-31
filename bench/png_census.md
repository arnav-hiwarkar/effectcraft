# PNG8 and PNG16 repeat and redraw census

Use a successful, single-job export to an empty output directory. Preserve the
project's renderer and disk cache settings. Capture stderr with
`EFFECTCRAFT_PNG_CENSUS=1 RUST_LOG=effectcraft_cover=trace` on the export
process. Disable per-frame profiling, which suppresses held keys. Save the
exact binary revision and job settings with the trace. Only pair a trace
with files produced by that invocation. The analyzer checks numbering and
frame counts but cannot authenticate a matching directory.

```sh
python3 bench/png_census.py title cold title.log 'out/title-%05d.png' > title.json
python3 bench/png_corpus.py title.json grid.json moving.json
python3 -B -m unittest discover -s bench -p test_png_census.py
```

Use FFmpeg with framehash and fps_mode support. Re-run the same project
with populated caches into a second empty directory for iterative results.
Keep cold and iterative results separate. Include title, grid, cards,
moving, movinglong, zoom, titlemb, alpha, matte, hidden blur, empty precomp,
adjustment and dense noise, plus 4K variants. Record a dense and an already
held control. Check that GPU attachment and disk configuration actually
appear in the trace. Attachment does not imply selection. The renderer
field gives the choice after each batch, which can include Auto probes.
Cuts-only movie export and hardware video encoding are outside this PNG
measurement. They have no implied zero or speedup.

## Interpretation

* The completion record's `static_child=constant` predicts a single
  picture for a strict progressive CPU job with repeated, flat, full-span
  solid subcomps. Other values give a decline reason. The shadow walk
  runs once after writing, within the traced time. `unique_visits` counts
  layer definitions checked and `expanded_visits` counts a full unbounded
  held walk per sample, including every placement. The live walk retains
  its limit. Compare against unknown keys and actual representatives.
  The analyzer rejects any decoded difference, including across batches.
  A match only describes these output channels and precision. Compare
  against independent cache-off renders before considering reuse.
* Independent hashes identify adjacent equal outputs after rendering.
  Current traces record output depth and channels. FFmpeg must decode the
  requested layout without conversion so even low bits and hidden RGB count.
  The corpus groups layouts separately. Older PNG8 captures use RGBA hashes
  and form a separate group with unknown channels.
  Equality is an oracle for opportunities, never authorization to skip work.
  The unlimited-history column also includes nonadjacent returns. It
  assumes free retention and lookup and overlaps the adjacent column.
* For adjacent repeats, `repeat_representatives` splits into
  `repeat_keyed_representatives`, `repeat_unkeyed_representatives` and
  `repeat_unclassified_representatives`. The census records zero-based
  `unkeyed` indices after file hits and carry. Compare each representative
  to the previous output frame, even across batches. Older logs give only
  the `unknown` count, so mixed batches can leave attribution unclassified.
  Check `repeat_no_key=…` in `modes` for the batch reason, including
  bypasses such as renderer probing. These counters describe outer run
  grouping. They cannot establish actual draw counts or a speedup.
* A representative enters the encode path, which can still hit a matte or
  RGBA cache. Shared draws report returned whole or patch footprints.
  Other draws count full-frame requests, including potential preview hits.
  File hits, carry, held followers and representatives partition ordinary
  batches. Cycle replay accounts for the tail. A carry can still need pixels.
  Avoided request pixels are relative to one full output request per frame.
* Candidate share charges every batch containing a repeated representative
  or draw once, including unrelated work in that batch. The denominator
  runs from export start through sequence completion. Callbacks, setup,
  replay and diagnostics can contribute to it. This screens only residual
  draw/encode work on repeats. It cannot bound savings from replacing
  planning or publication. A share below 25% kills this principal route
  for that trace. Below 69/169 even free candidate batches cannot yield
  1.69×. Above it, compare matched uninstrumented ablations before claiming
  any win. Trace I/O can perturb scheduling and the Auto choice.
* Layer visits include nested work and trials. Missing layer logs are
  unknown. Matte exterior area and trimmed source pixels describe different
  operations and are never added to frame savings. Several eligibility checks
  can share a decline reason. Inspect scene lists, including declines, before
  promoting a path. A firing in fewer than two distinct scenes warrants
  only a cheap check absent template evidence. Repeated trials count once.

## H03 / H10 work before cache lookup

Under `layers`, `cpu_content_key` counts one decision per processed layer
request. Divide `.refused` by the sum of `.direct`, `.nested` and `.refused`
to measure refusals with a cache attached. Direct and nested keys can
each hit or miss. A refusal skips lookup. Keep `.no_cache` separate.

`cpu_dependency_walk` counts layer dependency proofs (including input
prefixes and probes, excluding footprints). `cpu_held_walk` counts started
job-local held-picture proofs, including nested probes. Each reports
`.complete` and `.refused` walks and the corresponding `.complete_visits`
and `.refused_visits` charged to their budgets. Repeated references count
each time. Reaching the limit alone does not establish why a walk stopped.
A completed walk can still yield no usable key. Keep both populations
separate from content requests, frame counts and cache hits. An absent
route provides no denominator. Use untraced runs for timings.

## H10 and H19 hidden layers

Use `layers` from one complete trace. Compare counts only within the same
walker. These are layer visits at the cover check, including nested draws,
probes and possible fallback. A cached backdrop can bypass the check.

* For CPU, divide `cpu_cover.hidden_layers` **plus** `cpu_footage.hidden_layers`
  by `cpu_cover.candidate_layers`. The initial cut already includes
  `cpu_cover.overwritten_layers`. Even after `cpu_cover.no_cover`, a successful
  footage probe can hide layers. Count `cpu_footage.visits` as successes and
  `cpu_footage_decline.not_opaque` as failed probes. The raw export-pair
  report calls these `footage_covers` and `footage_decline_not_opaque`, with
  `footage` counting layers hidden by successful probes.
* For GPU, divide `GPU.hidden_layers` by `GPU.candidate_layers`. This check
  runs after writer filtering. Its hidden total already includes
  `GPU.footage_layers`.

An absent footage event contributes zero in a complete trace. A missing or
zero denominator leaves the share unknown. Interleaved records permit only
an aggregate check of CPU footage totals. Neither share measures saved wall
time, required media reads or the potential for additional skips.

For a strict CPU export, set `EFFECTCRAFT_ANIMATED_PANEL_COVER=1` before
launch to try skipping one independent shape behind two keyed or static
solid panels. By default only static panels qualify. Coverage is checked
at each sample. A fractional edge, a gap, non-unit opacity, motion blur
or an expression on either panel declines the cut. Compare
`cpu_cover.hidden_layers` and `cpu_cover.no_cover` with the flag unset
on the same sequence, including a one-column reveal. Check RGBA against
a fresh full draw and measure untraced export time through close.

`EFFECTCRAFT_PRECOMP_COVER=1` makes a CPU export draw a plain 2D precomp
that spans the frame before the layers below it, and leave those out if
each pixel is opaque. If not, the same picture is placed in its usual
turn. The trace has one `cpu_precomp_cover` record per picture drawn
ahead, with `outcome=opaque` or `not_opaque` and the number of layers
hidden, which `cpu_cover.hidden_layers` does not include. Read them from
the raw trace: the census reports do not add them up. Damage windows,
32 bpc, linear blending, collapsed or resampled precomps and those with an
expression or plug-in inside are not tried and leave no record. A backdrop
prepared for a batch of frames bypasses the check. No speedup has been
measured.

## H92 wall split and H97 encode screen

With a current capture, `stages.wall_ns` partitions elapsed time through
sequence completion. Each interval counts once even if multiple workers
encode at the same time. `wall_share` uses that same export denominator.

* `render` covers ordinary frame requests including waits and cache hits.
  `render_convert` covers packed frame and region calls that fuse the two.
* `convert` covers separate pixel packing, resizing to fit, channel
  extraction, deep sample packing and matte sample generation.
* `encode` covers calls to the PNG encoder. `write` covers publication
  via the frame writer, including disk hits and cycle replay. Use local
  file exports. A streaming sink may write inside the encoder.
* `overlap` counts concurrent distinct stages. `other` includes setup,
  nested preparation, planning, untraced cache work, progress and logging.
  These are elapsed intervals, not CPU usage or guaranteed savings.

`stages.union_ns` includes overlaps for each stage. Never add these values.
Use the largest disjoint slice to choose an ablation. With fixed scheduling,
even removing 100% of a stage occupying less than 3/23 of wall cannot
produce 1.15×. `stages.below_1_15x_ceiling` lists those stages per trial
using the inclusive union. A stage outside the list still needs a measured
ablation. Encode can clear this mathematical bound and fail the stricter
15% screen below. Older captures without spans provide neither a stage
ranking nor a list of eliminated stages.
For the historical 5.92× case, reaching 10× requires removing 40.8% of
remaining wall. Confirm with paired untraced whole exports on the same
revision and settings, checking decoded samples, output size and peak RSS.

`png_encode.upper_share` uses the encode union. Each representative except
an RGBA or matte file hit must have one encoder interval. A missing or
extra encoder interval invalidates a current capture. For older captures
`stages` is null and the upper bound still charges the entire duration of
each batch containing an encode. Either way, the lower bound on removable
time is zero. Only a ceiling strictly below 15% screens out H97 for the
observed trial. This is independent of the adjacent-repeat verdict.

# Parallel HEVC with the installed Linux encoder

Select one recipe for an opaque, progressive, limited-range Rec. 709, 8-bit
HEVC bitrate export. Use an absolute path to a trusted Kvazaar installation.
The existing optional SHA-256 pin also works with either recipe.

    --video-helper kvazaar-wpp=/usr/bin/kvazaar
    --video-helper kvazaar-tiles=/usr/bin/kvazaar

Both options can change output bytes. Neither enables B-pictures or
overlaps frames. A worker budget below two declines both. The ordinary
`kvazaar` route leaves the layout to the encoder, which enables wavefront
parallel processing (WPP) by default. Its worker count also respects the
picture limit below and can fall to one. A smaller pool may change bytes.

A partial 64-pixel coding tree unit counts as a column. For example, a
258-pixel width gives five columns and at most three concurrent rows.
Odd pixel sizes remain ineligible for these I420 recipes. Queued pictures
and delayed B-frame output do not increase the pool. Only the overlapping
all-intra recipe can budget for two independent pictures at once.

* WPP starts each row two coding tree units behind the previous row. Cap
  requested workers at the smaller of the row count and half the column
  count rounded up, within the host budget. A narrow picture or a single
  row can leave no concurrent work.
* Tiles disable WPP. Use the largest of 4×2, 2×2 and 2×1 that fits the
  worker budget and averages at least 512×256 pixels per tile. These
  thresholds limit partition overhead. They are experimental. A tile
  boundary can reduce prediction efficiency, especially on moving edges.

Before selecting the helper, the host checks the trial's HEVC parameter
sets for 64-sample coding tree units, zero reorder depth and exactly the
requested mode. A disabled mode, both modes together, or a different grid
declines the trial. The first and subsequent live parameter sets must
match the trial. A later change stops the export. The log distinguishes
the signalled layout from the requested worker count. A bitstream cannot
prove worker utilization.

## Reproduce the live check

On Linux with a trusted Kvazaar, FFmpeg with trace_headers, Bash and GNU
coreutils, run from the repository root with a new temporary directory.

```sh
out=$(mktemp -d)
cargo test --manifest-path helpers/software/Cargo.toml --lib
cargo run --manifest-path helpers/software/Cargo.toml --example hevc_parallel -- /usr/bin/kvazaar "$out"
bash helpers/software/examples/check-hevc-parallel.sh "$out"
```

The example draws a moving cross in memory, encodes six pictures per
layout, and saves a second stream starting at the next IDR. The checker
reads the layout, checks decoded motion and size, then compares the
independently decoded tail with the same frames decoded continuously.
The files stay in the temporary directory for inspection.

This checks elementary streams. Measure cold export separately against
the ordinary recipe on the same build at matched decoded quality, including
trial, conversion, pipes, audio and MP4 publication. Report short titles,
cards, demo, motion, footage, heavy composites and 4K separately. Count
alpha, 10-bit and odd-dimension refusals or fallbacks separately from
successful helper exports.

## Compare size and independently decoded PSNR

Use a fresh directory for each run. The final argument selects a report
(`measure`) or a gate (`require-wpp` or `require-tiles`). The gate exits
with failure if the named layout loses on any scene. All three modes fail
on transport, decode, layout, key cadence, sample count or IDR seek errors.
The ordinary encoder keeps its automatic layout.

```sh
out=$(mktemp -d)
cargo run --release --manifest-path helpers/software/Cargo.toml --example hevc_parallel -- \
  /usr/bin/kvazaar "$out" "$PWD/helpers/software/examples/check-hevc-parallel.sh" measure
```

The example generates six identical input pictures per comparison across
three recipes. The synthetic cases model a demo, title strokes, cards,
moving edges, textured footage and layered patterns at 1026×514 and
2 Mb/s, plus moving edges at 3840×2160 and 8 Mb/s. Each explicit layout
requests four workers. These proxies measure encoding and pipe overhead
in one fixed order. They cannot establish real footage quality, heavy
compositing performance or an end-to-end export speedup.

Reject a candidate above 105% of the ordinary stream's Annex B bytes,
above 0.10 dB pooled PSNR loss in any plane or above 0.50 dB loss on
any frame in any plane. Positive loss means worse. Compute the difference
from paired squared errors over identical samples. Two exact matches tie.
Any error against a lossless anchor loses that comparison. These are
experimental screening limits. Passing does not change the default.

## Built-in constant-QP replay

On native builds a complete repeated group can reuse packets if every
sample matches. When dense copies would exceed the 96 MiB cache, the
encoder can store changed 64-sample blocks relative to the group's first
input. Each patch is limited to 1/16 of a full picture. The budget includes
one scratch picture to restore the matching prefix on divergence. Dense
inputs can still use full pictures while space lasts. A miss may cost a
prefix re-encode. This path keeps the existing rate-control and interval
restrictions and never applies to the installed encoder.

# Parallel HEVC with the installed Linux encoder

Select one recipe for an opaque, progressive, limited-range Rec. 709, 8-bit
HEVC bitrate export. Use an absolute path to a trusted Kvazaar installation.
The existing optional SHA-256 pin also works with either recipe.

    --video-helper kvazaar-wpp=/usr/bin/kvazaar
    --video-helper kvazaar-tiles=/usr/bin/kvazaar

Both options can change output bytes. The ordinary `kvazaar` route still
leaves parallelism to the encoder. Kvazaar already enables wavefront
parallel processing (WPP) by default. Neither option enables B-pictures or
overlaps frames. A worker budget below two declines both.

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

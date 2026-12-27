# Building the installed hardware table from raw measurements

**No device has been measured.** This tool ships no device rows and has not run
on any hardware evidence.

The host reads `effectcraft-hardware-v1.json` beside the installed helper and
[uses hardware by default](hardware.md) when a request matches. Its numbers were
previously typed by hand. A quality change against a lossy proxy, a comparison
with an unpatched software encoder or a single good scene could all be written
as if they qualified. `software-bd --hw-table` reads the decoded pictures, does
the arithmetic and prints the file only when every rule below passes.

```text
software-bd --hw-table API GENERATION HEAD MANIFEST_SHA256 [RENDER_NODE] < rows.tsv > effectcraft-hardware-v1.json
```

On any refusal it prints the reason to standard error, writes no table and
exits with failure. Check the exit status before installing the file.

## Rows

One headerless row per export, with 21 tab-separated fields in this order.

```text
head  manifest_sha256  codec  scene  case_sha256  route  verified  kbps  video_bytes  width  height  frames  original  reference.yuv  decoded.yuv  range_key  us1  us2  us3  us4  us5
```

- `codec` is `h264-high` or `hevc-main`. Main10 needs a native-depth reference
  and is refused.
- `route` is `patched-software` or `hardware`.
- `range_key` is printed by `hardware_export --probe` for the hardware export.
  Give the software row the key of the hardware request it is compared with.
- `verified` and `original` are literal. Any other word refuses the row. Write
  `verified` only after independent decode, colour, timestamp, seek and drain
  checks. Write `original` only when the reference holds the exact I420 pictures
  given to both encoders. A separately rendered ProRes file is a proxy.
- The five times are whole exports in microseconds, alternated between routes.

The tool cannot prove what those words claim or that a file came from the named
device. It trusts the operator for provenance and nothing for arithmetic.

## What it requires

1. All of `demo`, `title`, `cards`, `moving`, `footage` and `heavy` at the same
   frame size, or all of `cards4k`, `moving4k` and `footage4k`, at every tested
   length. The key does not identify content, so one scene cannot stand for the
   rest. `short` is refused because it is a single fixed length.
2. The same range key in every scene, at every bitrate and length. A changed
   driver, device, depth, cadence or key interval starts another, incomplete
   key and refuses the table.
3. At least four points from each encoder inside the shared quality range, for
   each of Y, U and V, covering at least half of each encoder's range.
4. At most 2% more bytes at equal quality at the **worst** place on the fitted
   curve. The host checks the average. The range admits every bitrate between
   its ends, so an average gain must not hide a loss at one of them.
5. At least 1.5 times software speed at the slowest matched quality.

## The range it prints

The host accepts any bitrate and frame count between the printed ends, so both
come only from tests that passed. Nothing is extrapolated.

- `kbps` runs from the lowest to the highest bitrate whose hardware picture lies
  inside the shared quality range of every scene, plane and length. Tested
  bitrates may be at most 2x apart and must be the same at every length.
- `frames` is a single length if only one was tested. A wider range needs at
  least three lengths, at most 4x apart. The ones in between must pass every
  rule too. They are the check that the ends speak for the middle.

The 2x and 4x steps are our own starting limits, not measured ones. Narrow them
if any untested export inside a range breaks a rule above.

The printed speed is the slowest fitted ratio of the five-run medians, which is
stricter than the median the host field asks for.

Two different frame rates or key intervals produce two keys and can share one
input. Their ranges are printed together.

Pooled PSNR can hide a short dip. Check worst frames, text edges and gradients
separately. A plane that decodes without any error has infinite PSNR and is
refused, so a fully grey test clip cannot be used.

## One file for several devices

The output is an array with one entry. For another API, run the tool again and
join the arrays in preference order, with each API listed once.

## Reject this tool if

- any subset of the archived virtual Mac run (51942919985) produces a table. It
  has one bitrate per scene, unpatched software and a proxy reference.
- a table it prints is refused by the host for its format.
- a weak scene, plane, bitrate or length reaches the output.
- an export outside the tested ends uses hardware by default.

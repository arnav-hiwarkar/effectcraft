# Building the installed hardware table from raw measurements

**No VideoToolbox profile approved.** This tool ships no device rows.
Automatic selection still requires a separately installed matching table.

## VideoToolbox evidence

| Profile or control | Evidence | Decision |
| --- | --- | --- |
| H.264 High, historical average bitrate | [Virtual M1 trial](../vt-rate.md), proxy PSNR −4.591 dB on title and −2.023 dB on moving | Reject this evidence. One rate, lossy reference, unpatched control. |
| HEVC Main, historical average bitrate | Same trial, −3.969 dB on title and −1.173 dB on moving. No 4K title reference. | Reject this evidence. The 13.097× geometric mean against historical software includes 4K title and does not establish parity. |
| Current H.264 High and HEVC Main sweeps | No verified paired Mac ladders here | Hold both. No equal-quality whole-export measurement against 0.27.1. |
| Main10 | The builder accepts only 8-bit I420 | Unsupported. A native-depth comparison is required. |
| Synthetic cards, 400 kbps, mean VMAF down 0.01 points | Five knots, other targets spend 5% less than software. Y, U and V unchanged. | At 5% savings exclude the key. At equal bytes reject the ladder. Neither control qualifies a device. |

For a new decision, collect paired Mac exports against patched software
with the same original frames. Apply the checks below, inspect worst frames
and measure whole-export time and process-tree memory against 0.27.1.
Regenerate any locally installed VT table before relying on these checks.
The runtime cannot infer which offline checks produced an older table.

## Building a table

The host reads `effectcraft-hardware-v1.json` beside the installed helper and
[uses hardware by default](hardware.md) when a request matches. Its numbers were
previously typed by hand. A quality change against a lossy proxy, a comparison
with an unpatched software encoder or a single good scene could all be written
as if they qualified. `software-bd --hw-table` reads the decoded pictures, does
the arithmetic and prints the file only when every rule below passes.
Set `EFFECTCRAFT_VMAF_FFMPEG` to the absolute path of a trusted FFmpeg
build with libvmaf. Record its build and model in the experiment manifest.
The offline tool runs that executable on every paired input outside the
export timers. The app does not run this scorer during export.

```text
software-bd --hw-table API GENERATION HEAD MANIFEST_SHA256 [RENDER_NODE] < rows.tsv > effectcraft-hardware-v1.json
```

On any refusal it prints the reason to standard error, writes no table and
exits with failure. Check the exit status before installing the file.

## Rows

One headerless row per export, with 21 tab-separated fields in this order.

```text
head  manifest_sha256  codec  scene  case_sha256  route  verified  kbps  video_bytes  width  height  frames  original  reference.yuv  decoded.yuv  calibration_key  us1  us2  us3  us4  us5
```

- `codec` is `h264-high` or `hevc-main`. Main10 needs a native-depth reference
  and is refused.
- `route` is `patched-software` with `-` for the key, or `hardware` with the
  `calibration_key` printed by `hardware_export --probe` for that export.
  For VideoToolbox the paired handoff emits `vt-screened` in place of
  `hardware` on a passing same-target point. Both routes participate in the
  curves. A plain `hardware` row in any required scene excludes that VT
  bitrate from installation, including older rows with no screen evidence.
  Regenerate VT rows from the paired receipts. Other APIs reject `vt-screened`.
- `verified` and `original` are literal. Any other word refuses the row. Write
  `verified` only after independent decode, colour, timestamp, seek and drain
  checks. Write `original` only when the reference holds the exact I420 pictures
  given to both encoders. A separately rendered ProRes file is a proxy.
- The five times are whole exports in microseconds, alternated between routes.

The tool cannot prove what those words claim or that a file came from the named
device. It trusts the operator for provenance and nothing for arithmetic.

## What it requires

1. All of `demo`, `title`, `cards`, `moving`, `footage` and `heavy` at the same
   frame size and frame count, or all of `cards4k`, `moving4k` and `footage4k`.
   The runtime key does not identify content, so one scene cannot stand for
   the rest. `short` is refused because its length gives it a separate key.
2. The same key in every scene at one bitrate. This catches a changed driver,
   device, depth, cadence or key interval partway through a sweep.
3. At least four points from each encoder inside the shared quality range, for
   each of Y, U, V and VMAF, covering at least half of each encoder's range.
   The VMAF v0.6.1 model sees full-resolution decoded and reference I420
   frames in that order. The mean includes every frame, including holds.
   Missing, repeated, out-of-order or invalid scores refuse the table.
4. At most 2% more bytes at equal quality at the **worst** place on the fitted
   curve. The host checks the average. A key admits one bitrate, so an average
   gain must not hide a loss at that bitrate.
   VideoToolbox also requires nonpositive BD-rate for every metric in
   every scene. The builder fits Y, U and V PSNR and mean VMAF against log video
   bytes and checks the worst software-minus-hardware difference across
   the shared payload range, including extrema between samples. A loss
   above 1e-9 dB or 1e-9 VMAF points (roundoff) refuses the table. Each encoder
   needs four distinct samples inside that range. Extend the sweep if
   the hardware underspends. Equal requested kbps alone proves nothing.
   For each screened VT bitrate, the builder also compares the actual
   decoded scores for all four metrics with patched software at that kbps.
   A device can spend fewer bytes and win on the fitted curves while
   losing quality at the selected setting. A loss above the same tolerance
   in any scene excludes that key and reports the first failing scene,
   metric and loss on stderr. Both samples stay in the fitted curves.
   These checks do not establish a whole-export speedup against 0.27.1.
5. At least 1.5 times software speed at the slowest matched quality.
6. A bitrate whose hardware picture lies outside any scene's shared quality
   range gets no key. Nothing is extrapolated.

The printed speed is the slowest fitted ratio of the five-run medians, which is
stricter than the median the host field asks for.

Each generated row includes a `workload` with codec, bit depth, output
dimensions, frame count and target kbps. When all installed rows rule out the
movie, Auto leaves the software planner free to reuse frames and cuts without
launching a provider. Otherwise it tries matching providers in descending
order of their slowest matching speed score. Ties retain installation order.
Rows without workload metadata remain eligible for a lower-priority probe.
This preflight never admits a session. The live device, full settings key,
quality gates and startup deadline still apply. Explicit adapter lists keep
their original order. Install the updated host before the new table because
older readers reject unknown fields.

The generated `worst_scene_bd_pct_vmaf` is a BD-rate percentage at matched
VMAF, not a change in VMAF points. Regenerate older tables and pair profiles.
Without this field, both automatic and paired admission decline.

Pooled PSNR and mean VMAF can hide a short dip. Check worst frames, text edges and gradients
separately. A plane that decodes without any error has infinite PSNR and is
refused, so a fully grey test clip cannot be used.

## One file for several devices

The output is an array with one entry. For another API, run the tool again and
join the arrays in preference order, with each API listed once.

## Reject this tool if

- any subset of the archived virtual Mac run (51942919985) produces a table. It
  has one bitrate per scene, unpatched software and a proxy reference.
- a table it prints is refused by the host for its format.
- a weak scene, plane or bitrate reaches the output.

# Per-shot AV1 width and QP trial

This offline experiment searches for a smaller video-only IVF file at bounded additional decoded error. It takes a full-size raw master, starts a new AV1 coded sequence at each supplied shot, and verifies the joined result before publication. The production MP4 and WebM writers and their continuous rate histories remain unchanged. This change has had source review only. Execution, interoperability, quality and performance are unmeasured.

## Inputs and output

The native `shot_ladder` example in `effectcraft-export` expects a trusted installation of FFmpeg with libsvtav1, libdav1d, the IVF muxer and `trace_headers`, plus ffprobe on PATH. Supply a stable local file of tightly packed progressive, limited-range BT.709 I420. Use 8-bit samples or little-endian, low-aligned 10-bit words. The caller attests to color, frame rate, plane order and scene labels. There is no audio, alpha, HDR, variable frame rate or automatic cut detector.

For a 240-frame master, a shot list could contain the following rows.

```text
48 protected
144 blur
192 background
240 protected
```

Each first field is an exclusive end on the zero-based output frame grid. The next shot starts there. The last end must equal the file's frame count. Label the entire shot `protected` for text, logos, faces, fine detail, unassessed content or mixed contributions. Only shots labeled `blur` or `background` enter the search. Use genuine hard cuts. A scene label alone cannot establish that a resolution transition is invisible.

The executable takes the raw path, width, height, frame-rate numerator and denominator, depth, shot list, base QP and a fresh destination, in order.

```sh
shot_ladder source.i420 1920 1080 30000 1001 8 shots.txt 30 selected.ivf
```

Use even dimensions from 64×64 through 8192×4320, QP 1–59, up to 4096 shots and 262144 frames. Keep ample space beside the destination for all compressed candidates, a complete decoded movie and temporary shot files. Publication uses a no-clobber hard link in that directory. A missing tool, unsupported option, unrecognized trace or failed verification aborts the trial. Resource usage of external programs depends on the installation. The example has no timeout or worker scheduler.

## Search and seam policy

The first trial at each cut uses full width and the same base QP. The other trials use both the base QP and base plus four across denominators 8, 10, 12, 14 and 16. The full-width control is counted once. Protected shots have only that control. The [FFmpeg SVT-AV1 wrapper](https://ffmpeg.org/ffmpeg-codecs.html#libsvtav1) receives constant QP and the [fixed key and inter denominator settings](https://gitlab.com/AOMediaCodec/SVT-AV1/-/merge_requests/963/reports). QP is a requested encoder control. It is distinct from a measured frame quantizer index.

[AV1 super-resolution syntax](https://aomediacodec.github.io/av1-spec/#superres-params-syntax) rounds coded width to the nearest integer using the ratio 8 divided by the denominator. Height stays fixed. The encoder receives the full display raster. Reducing it first would request a different display width. The trial checks the in-band sequence, opening shown key and scale fields, including those for hidden coded references. Existing-picture displays reuse a previous reconstruction. A requested reduction without matching syntax evidence invalidates the run.

For each decoded picture, measure mean absolute error separately on Y, U and V against the source. Normalize four studio-range 10-bit codes to one 8-bit code. Subtract the corresponding full-width control's error on the same frame and plane. This signed difference isolates a change in coding loss from a change in scene complexity.

- Reject a trial if any plane on any picture loses more than 0.50 code values versus the control, or if the signed difference changes by more than 0.25 between successive pictures.
- At each cut compare every pair drawn from the last four and first four pictures, clipped to the shot lengths. Enforce the same 0.25 bound on each plane. Adjacent QPs and denominators may each differ by at most four.
- Keep the cheapest legal path ending at each setting. A slightly larger intermediate choice can make a later protected shot reachable. Add 256 bytes to the objective for each settings change. The file size excludes that penalty. A uniform segmented control always remains available when the measurements are valid.

These thresholds are experimental. Plane averages can miss a thin stroke or a small face. The selector in `effectcraft_export::shot::ladder` accepts a caller-supplied guard and requires complete, ordered observations. Its byte objective compares like-for-like segment containers. It never grants splice permission to a live encoder.

The join copies selected packets without re-encoding and replaces local timestamps with a consecutive global clock. The verifier requires consistent IVF dimensions, time base and packet coverage. It probes the displayed frame grid, depth and opening keys and compares every joined decoded picture byte-for-byte with its separately decoded segment. The reported uniform size deducts duplicate IVF headers. This control includes the same shot restarts as the selected movie.

## Rejecting the hypothesis

Compare against both a single continuous full-width pass and the uniform segmented control. Report actual bytes, selected QPs and denominators, encoder time per candidate and elapsed time including all trials, verification, output sync and cleanup. The example excludes composition rendering. Use matched input, preset and decoder versions and alternate trial order. Compare per-shot and worst seam VMAF against the full-width control and inspect motion through each cut. Reject a loss above two VMAF points, visible pumping, a missed key, a changed display grid, or a failed independent seek. A byte win alone gives no throughput result.

| Regime | Challenge |
| --- | --- |
| Demo, title and cards | Protect lettering and logos. Include low-contrast strokes over a soft field and returning cards. |
| Moving footage and fast cuts | Alternate easy and detailed shots. Include a one-frame flash, a gradual transition and chroma-only damage. |
| Glow, blur and heavy effects | Seek smaller files at equal visual quality. Report full render time separately. |
| 4K and 10-bit | Measure peak memory, staging space, banding, time spent decoding and worst frame loss. |
| Alpha, HDR and odd dimensions | Unsupported inputs. Do not flatten, reinterpret or crop them for a passing result. |

Even denominator 16 only halves horizontal coding samples. This search still renders full-size inputs and encodes up to ten candidates per eligible shot. It is unlikely to accelerate a one-off encode. A 10× wall-time claim would require the complete measured path to finish within one tenth of the matched baseline. No such result is claimed.

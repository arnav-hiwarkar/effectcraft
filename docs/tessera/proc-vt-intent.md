# Lane 9 — operator-calibrated VideoToolbox rate control

**Unmeasured.** An operator-selected quality point or an exact average with a
measured sample-size guard may prevent unexpected underspending. No speed,
size or decoded-quality gain has been established.

The standalone VT helper already probes one exact plan and reports prepared
properties and final totals. The host's v1 reader currently discards those
extensions. Its hardware request carries progressive limited 8-bit planes
and a fallback bitrate. It cannot express Main 10 or software CRF. Keep the
existing software path for those settings. Never infer a VT point from kbps.

A grey probe or the first GOP cannot predict a noisy tail or scrolling text.
Even matching byte counts can hide damaged detail. Bind the operator's
choice to the complete request, compare the prepared receipt and count
actual video samples, including delayed output. A refusal can use software
before submission. Later failure must abort staging without retry. A bad
calibration can still waste a whole export or degrade quality.

For later Mac trials, alternate five or more whole exports per codec at
1080p and 4K, including fractional fps, long holds, cuts, noise, small text
and a large delayed final sample. Use identical input planes. Compare video
payloads alone against measured software bytes. Reject guarded misses over
5%, mean PSNR loss over 0.5 dB on any matched scene, visible detail loss,
incorrect timestamps, seek or decode errors, or no median wall-time win.
Include startup, drain, publication and process-tree peak memory. Inject
wrong depth, ambiguous calibration, changed rate properties, missing final
totals, late byte drift and cancellation. Reject any fallback after input,
partial publication or damage to an existing destination.

## Operator selection

Use one inline table as a single argument to native CLI render. This
hypothetical example is **not a measured calibration**. Replace the path
and the numbers with the trusted helper and independently chosen points.

```text
--video-helper 'vt-rate-v1={"program":"/absolute/path/to/helper","points":[{"codec":"hevc","profile":"main","bit_depth":8,"width":3840,"height":2160,"rate":[30000,1001],"keyint":60,"fallback_kbps":15000,"bitrate_kbps":0,"vt_quality_permille":825,"max_kbps":20000,"frames":120,"match_video_bytes":6000000},{"codec":"h264","profile":"high","bit_depth":8,"width":1920,"height":1080,"rate":[24,1],"keyint":48,"fallback_kbps":12000,"bitrate_kbps":12000,"frames":240,"match_video_bytes":15000000}]}'
```

Use the original export bitrate for `fallback_kbps`. Exactly one row must
match codec, dimensions, rational fps, effective key interval and fallback
bitrate. Profile and depth must agree with H.264 High or HEVC Main at 8 bits.
Use zero `bitrate_kbps` and an explicit `vt_quality_permille` from 1 to 1000
for quality, or the original positive bitrate without quality for average.
The helper receives the selected row without the fallback key. An omitted
`max_kbps` requests no helper-imposed burst limit. Supply `frames` and
`match_video_bytes` together for a ±5% size guard, or omit both for an
unguarded trial. Even unguarded trials must confirm the exact properties
and both final totals. The prepared receipt in the export description
records the requested guard. The client logs validated sample totals on
flush. Size matching does not establish visual parity.

The table is limited to 128 points and 64 KiB. A malformed table or a
mixed list of exact and legacy adapters is a configuration error. Missing,
ambiguous, unsupported or conflicting points decline hardware before input.
Legacy `vt=/path`, `--vt-quality-permille` and ordered provider lists keep
their existing behavior when used separately. No builds, checks, tests,
benchmarks or CI were run for this lane.

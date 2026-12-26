# Arena 5 — rate and quality on VideoToolbox

## What failed

The virtual M1 trial 51942919985 produced files only 14.8–21.0% as large
as software. Title and moving lost 1.173–4.591 dB against a separately
rendered lossy proxy. There was no 4K title reference. See [the earlier
study](../vt-rate.md) and [the evidence register](../../EXPORT-EVIDENCE.md).
At 0b0298e95 the helper set an unrequested one-second limit even for HEVC,
ignored failure to set that limit and expected fps, and never confirmed the
prepared average. An accepted quality point says nothing about output bytes.

## Hypothesis and falsifier

Give the operator independent choices for each codec, size and rational
cadence. Let quality spend bits without an estimated average, and let the
operator specify a maximum independently. An average-only trial can isolate
the effect of removing the old burst limit. Reject a requested size match
that misses after drain. This may recover detail at comparable size. The
old trial cannot identify why the hardware spent fewer bits.

Two movies can share a flat first GOP and then diverge into holds and fine
scrolling type. Grey header probes and first-GOP statistics predict neither
the tail nor its distortion. Even perfect size matching can damage text.

## Kill test for later

Use identical, hash-confirmed input planes, including cuts, held frames,
noise, text, fractional fps and a large delayed final sample. Compare the
old helper, software and independent VT rate and quality sweeps per codec
at 1080p and 4K. Select by video sample bytes alone before looking at
quality. Include every sample exactly once through drain, excluding audio
and mux overhead. Reject points outside ±5% of measured software video bytes.
Kill promotion on any visible damage, mean PSNR loss over 0.5 dB on any
matched scene, wrong hardware, profile, depth, colour, ordering, timestamps,
seek or decode failure. Inspect worst frames and chroma too. Require a lower
median wall time per codec across at least five alternating whole-export
pairs. Include startup, probes, retries, flush, publication and process-tree
peak memory. Inject property drift, cancellation and final size failure.
Any partial publication or retry after input kills the path.

## Scope and proof gaps

- **BROKEN** — ignored setters can leave the caller unaware of a changed plan.
- **INCORRECT** — treating a quality scalar or byte count as visual parity.
- **INSUFFICIENT** — previous proxy results and a grey configuration picture.
- **NOT DONE** — Mac measurements, calibrated quality mapping, Main 10
  transport, distribution and host integration for new controls.

Only the standalone helper changes. Keep the existing 8-bit limited Rec. 709
progressive path, bounded queues, one continuous job and explicit quality
protocol. Refusal may increase software fallback before input. After input
the host must discard staging on failure. No speed or quality gain measured.

## Operator choices and host contract

This is a standalone helper extension. The current CLI can still request
ordinary bitrate or the old explicit quality point. It does not construct the
new argument or verify the new receipt. No other provider inherits this scale.

| Intent | Launch | Prepared rate properties required |
|---|---|---|
| Legacy bitrate | No rate argument | Average in bits/s and the old one-second limit of `floor(bps / 16) × 3` bytes |
| Legacy quality | `--vt-quality-permille=825` | Quality 0.825 alone |
| Exact average | `--vt-rate-v1=<JSON>` with positive `bitrate_kbps` | Average in bits/s |
| Exact quality | Same argument with zero `bitrate_kbps` and `vt_quality_permille` from 1 to 1000 | Quality divided by 1000 |
| Optional maximum on either exact mode | Include positive `max_kbps` | Also require DataRateLimits equal to `[max_kbps × 125, 1]` |

Choose independent points for H.264 High and HEVC Main, each at the actual
resolution and rational fps. Treat a different size, cadence or codec as a
new trial. Preserve delivery ceilings explicitly with `max_kbps`. Omitting it
in exact mode authorizes a trial with no helper-imposed burst ceiling. An
average is a target, not a byte floor. A capped quality request can lose
detail to its cap. Neither mode guarantees exact spending, CBR, a CRF
equivalent, a decoded quality floor or an independently verified peak.
Do not convert software fallback kbps to a quality point. No adjustment,
probe retry, inferred multiplier or extra encode happens inside a job.

### Host handoff

Pass exactly one rate argument directly to the trusted VT executable alongside
`--effectcraft-helper`. The JSON is part of that same argument. Example for
a hypothetical calibrated point on a 120-frame clip with 6,000,000 measured
software video bytes, using a 20,000 kbps one-second ceiling,

```text
--vt-rate-v1={"codec":"hevc","profile":"main","bit_depth":8,"width":3840,"height":2160,"rate":[30000,1001],"keyint":60,"bitrate_kbps":0,"vt_quality_permille":825,"max_kbps":20000,"frames":120,"match_video_bytes":6000000}
```

For an average-only trial, an example argument is

```text
--vt-rate-v1={"codec":"h264","profile":"high","bit_depth":8,"width":1920,"height":1080,"rate":[24,1],"keyint":48,"bitrate_kbps":15000}
```

1. Replace the legacy quality launch argument when using exact mode. Keep
   the usual v1 hello and encode.open messages. Require one matching
   VideoToolbox capability, including mode and depth. Exact hello probes
   only the requested codec and size, with the requested rate settings.
   Use the same codec, profile, geometry, rational rate, key interval,
   bitrate and optional quality on open. V1 already implies 8-bit input.
   The maximum and size guard are launch-only. Refuse Main 10, P010,
   non-progressive or non-709 jobs before launch. Keep existing input,
   device, deadline, colour, codec configuration and packet validation.
2. Require `hardware: true`, the existing top-level quality echo only for
   quality jobs, and an exact `encode.opened.vt_rate_v1` object. That object
   contains codec, profile, bit_depth, width, height, rate, keyint, either
   average_bps or vt_quality_permille, optional data_rate_limits and the
   optional pair frames and match_video_bytes. Reject absent, changed or
   unsolicited settings. The receipt describes the accepted configuration.
   Preparation must confirm hardware, fps and every requested rate property
   on each session. Floating properties may round once to binary32.
   A missing readback, unsupported setting or changed request disqualifies VT.
3. Supply both `frames` and `match_video_bytes` for a guarded trial, or omit
   both for data collection. The helper counts delivered video sample payloads
   through the last flush packet. It rejects a different frame count or a
   payload outside ±5% before acknowledging flush. Compare the host's own
   validated sample totals with `encode.flushed.vt_frames` and
   `encode.flushed.vt_video_bytes` before publishing. Neither value includes
   audio, container metadata, headers outside samples or the grey trial.
   To report achieved bits/s use `8 × video_bytes × num / (frames × den)`.
4. Keep the original software settings available for disclosed refusal
   before input. Abort on cancellation. On any failure after submission,
   including a size miss, discard staging and preserve the old destination.
   A new trial needs a fresh job and reproducible input. A successful size
   match still requires the independent decoded-image kill test above.

Source tests cover negotiation drift, legacy quality, caps, invalid plans,
floating readback and size boundaries. No builds, checks, tests, benchmarks
or CI were run for this lane.

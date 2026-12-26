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

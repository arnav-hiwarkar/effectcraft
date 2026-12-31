# H16 · Hardware encoder selection and qualification

**Decision at [4775587132](https://github.com/arnav-hiwarkar/effectcraft/commit/4775587132489d8f6d12763f705e78a6dc982414) — hold wider Auto.** A creator exporting a long bitrate movie needs to know which encoder actually delivered it. First verify a single high-demand exact key. Keep [#183](https://github.com/arnav-hiwarkar/effectcraft/pull/183) held and `EFFECTCRAFT_AUTO_REQUIRE_WORKLOAD` off by default. No runtime changes, new tables or device claims. Whole-export gain, quality, bytes, memory and uptake remain unmeasured.

## Decision order for one movie

Use the [existing selector and JSON](../../hardware-media-engine.md) and [host admission](../../../crates/host/src/hardware.rs). Keep intent immutable across UI, CLI, automation and worker handoff. The following is the acceptance contract for future entry points. Today strict CLI Hardware is single-render only. Reject unsupported queue, staged, proxy or format combinations before touching output.

| Request | Before dispatch | If unavailable |
|---|---|---|
| Software | Skip helper discovery, probe and launch. Preserve software settings and eligible software history. GPU compositing is independent. | Report software failure. Never promote to hardware. |
| Hardware | Require named trusted live probes in supplied order and a reported hardware session for the exact AVC or HEVC bitrate job. Bypass software history and built-in writers even on a complete hit. Explicit selection can lack quality calibration. Disclose this. | Try another authorized device only during admission. Fail on exhaustion or first submission error, preserve old file. API-only `--require-hardware` cannot weaken strict intent. |
| Auto | Allow complete compatible history first. Otherwise prefilter installed candidates by workload, rank by slowest matching score with stable ties, then require exact calibration and live admission. Legacy rows remain lower priority under current policy. | Record each rejection. Use unchanged software on exhaustion or confirmed safe pre-dispatch refusal. Never count history or fallback as a hardware hit. |

Once input could have reached an encoder, stop on failure. Never splice a replacement stream. Cancel, close or reap, release reservations, discard staged output and preserve the previous destination. Publish only after complete drain, timestamp, packet, mux and close checks. [#243](https://github.com/arnav-hiwarkar/effectcraft/pull/243) is pending sink proof on this base.

**Receipt handoff.** Join `requestedVideoEncoder`, `requireHardwareApi`, `requireHardwareSession`, `timing.movie.choice` and `timing.encoder` by job and attempt. Optional `EFFECTCRAFT_ENCODER_TRACE=1` describes first open only. Never add nested open/discard times to wall. A terminal error has no success receipt. Proposed diagnostic extension records ordered provider, stage, reason code, evidence class, generation, pair key, applied settings, frame and packet counts through drain, final route and publication status. Redact paths and serials. Preserve renderer identity and decode route separately. A worker must propagate strictness, cancellation and the same resource reservation. GPU or decode success grants no encode credit.

## Device matrix for qualification

Start with 8-bit AVC High and HEVC Main, compatible MP4 bitrate requests. Test each cell independently. Main10 needs native-depth scoring and stays outside bundled Auto. Do not convert alpha, HDR, chroma, quality mode or geometry to win admission. These are proposed device tests. Vendor capability and API-only bridge packets cannot establish physical use by the delivered movie.

| Target | Admission and evidence to collect | Negative control |
|---|---|---|
| macOS VideoToolbox | [Require hardware](https://developer.apple.com/documentation/videotoolbox/kvtvideoencoderspecification_requirehardwareacceleratedvideoencoder), read back session hardware use, VT rate and timing properties, retain callback and drain counts. | Missing readback, stale generation, delayed last callback. |
| Windows NVIDIA NVENC | Bind adapter and driver, query codec, input formats and [encode capabilities](https://docs.nvidia.com/video-technologies/video-codec-sdk/pdf/NVENC_VideoEncoder_API_ProgGuide.pdf). Record effective preset, lookahead, reordering and engine activity for the child. | Busy session, wrong adapter, rejected preset or lost device. |
| Intel QSV on Windows or Linux | Pin hardware implementation and LUID or DRM identity. Compare [oneVPL Query, Init and GetVideoParam](https://intel.github.io/libvpl/latest/API_ref/VPL_func_vid_encode.html) with requested profile, depth, GOP and rate. | Software implementation, partial acceleration or adjusted controls. |
| AMD AMF on Windows | Pin adapter and [AMF component](https://gpuopen.com/advanced-media-framework/), check initialized properties, actual bit depth and rate mode, correlate with video engine activity. | Software component, silent depth reduction or approximate CQP substituted for bitrate. |
| Linux VAAPI | Resolve DRM node to physical adapter and driver. Query [profile, encode entry point and configuration](https://intel.github.io/libva/group__api__core.html), confirm surface format and coded output. | Reassigned node, permission loss, unsupported low-power entry point. |

For each claimed device correlate retained child, adapter, codec and dimensions during movie frames through drain. An unrelated engine load or startup probe is a negative control. Strict CLI must refuse API-only bridges even with external traces. Keep the [shared bridge reservation](../../tessera/hardware.md) until independent capacity is proven. QSV and VAAPI may be the same GPU.

## Probe and denylist lifecycle

1. Discovery launches nothing. Use the existing [isolation keys](../../../crates/helper-host/src/video/client/isolation.rs) and [blocklist](../../../crates/helper-host/src/blocklist.rs). Match installation, helper version, adapter, driver, capabilities, complete wire settings and controls. The pair key adds generation and frame count. Treat generic driver labels as insufficient for qualification. Rotate generation on driver, OS, helper or policy changes. Unresolved Linux QSV/VAAPI identity cannot earn Auto or a device-specific negative probe.
2. Proposed offline qualification encodes at least 30 distinct frames including a cut and delayed tail, independently decodes every frame and checks profile, planes, range, cadence, seeks and drain. Limit the discovery trial to 2 s off the export path. On timeout return unknown. Never reuse that sample as a different length's calibration or skip live open.
3. Keep clean unsupported-plan refusals separate from crashes. Cache only after clean teardown, respecting the existing 128-entry bound and five-second retry window. Cache an open timeout only after ≥1 s and allow a larger budget bucket to retry. Busy, cancellation, stale calibration and missing evidence must not poison a device. Preserve the three-crash threshold and one-hour named video block. Retry invalidates old tickets. Test stale completion after reset and isolation across sibling adapters.
4. Proposed quality quarantine removes only the affected Auto row on one verified output mismatch or two comparable observations with >20% size or >30% time drift. Requalify before reinstatement. A safety block applies to forced selection too. A missing quality row alone does not prohibit explicit trials. Roll back Auto with `EFFECTCRAFT_AUTO_HARDWARE=0` and retain the failing evidence.

## Calibration and release gates

Rank exact requests by summed software wall including misses. For baseline seconds B, eligible share f, measured hit speed s and added overhead h as a fraction of B, predicted wall is B × (1 − f + f/s + h). Even free hits need f ≥ 0.80 + h for 5×. This is a bound only. Start with moving HEVC and title, include 10,000 kbps AVC if demanded. Change length or rate by one unit as a negative control.

Use [the existing table builder](../../tessera/hw-table.md) and [paired corpus](../../../bench/export-pair/hardware_corpus.md). Freeze helper and host digests, generation, adapter, driver, power, originals and resolved request. Compare patched software against identical encoder inputs on all six standard or three UHD scenes per key. Sweep enough rates for ≥4 points per encoder in each common Y/U/V and VMAF interval covering ≥50% of each range. Use measured video bytes. Reject extrapolation, crossings, any missing scene, wrong frame, timing, audio, seek, metadata or publication error. Review low-tail frames, text, gradients and cuts. Require worst equal-quality overhead ≤2%, fitted speed ≥1.5× and every stricter builder check. Main10 research ceiling +1% BD-rate cannot admit it here.

Apply the [VT screen](../../../bench/export-pair/hardware_rd.py) separately at the target. Require ≥8.9× whole process, mean luma delta ≥−0.1 dB, worst 1% mean ≥−0.5 dB, payload ≤1.35×, nonpositive BD-rate on every curve and no plane loss above 1e−9 dB at equal payload or selected target. A screen pass alone earns no promotion.

For [factory qualification](../FACTORY-NEXT.md), cross CPU/GPU rendering with Software/verified Hardware then measure shipped Auto separately. Use ≥18 independent timelines per claim, ≥5 balanced ABBA/BAAB blocks per scene and separate installed Software/Auto/Auto/Software replay plus stale control. Compare stock v0.27.1 separately. Include startup through publication and exit, misses, retries, parent plus child simultaneous peak RSS and device memory. Report summed waits, p50/p95, worst scene and project/session-clustered 95% intervals. Require ≥1.5× encode and ≥1.30× whole against patched software, upper time ratio ≤0.90 target and ≤1.02 dense controls. Kill wider Auto if worse than software on >10% of corpus exports. Hold any confirmed quality, size or memory regression. No speed claim without checker and physical proof.

## Reproducible verifier evidence

At the pinned base, 21 Python tests passed. A separate synthetic stale-generation check found two gaps in [confirm](../../../bench/export-pair/hardware_auto.py). The [VT wrapper](../../../crates/host/src/hardware/vt.rs) nests the [common refusal](../../../crates/host/src/hardware.rs) inside the [export label](../../../crates/export/src/pipeline.rs). Splitting at the first closing parenthesis rejects this valid form. It also ignores arbitrary text after a simple refusal. The malformed suffix below is synthetic. There is no claim that the exporter emits it.

Run from the fork root. The expected result after repair is True then False for each API. At this head VideoToolbox returned False twice and each other API returned True twice.

```sh
cd bench/export-pair
python3 -B -m unittest test_hardware_auto test_hardware_corpus test_hardware_rd
python3 -B - <<'PY'
from hardware_auto import confirm

for api in ("VideoToolbox", "nvenc", "qsv", "amf", "vaapi"):
    reason = "no matching hardware quality calibration"
    name = api.upper()
    if api == "VideoToolbox":
        name = api
        reason = f"VT rate v1 probe or prepared settings unconfirmed ({reason})"
    for suffix in ("", ", QSV busy)"):
        label = f"HEVC, built-in software encoder (hardware encoding was not used: {name} {reason})"
        row = dict(frames=30, renderer_identity="cpu", choice="OpenDeclined",
                   probe=None, calibration_key=None, encoder=label + suffix)
        try:
            confirm("stale", row, dict(row, movie_sha256="sw"), "10", "sw", api)
        except ValueError:
            print(api, repr(suffix), False)
        else:
            print(api, repr(suffix), True)
PY
```

## Task cards in dependency order

| Card and owner | Scope for one review | Exit or stop |
|---|---|---|
| 1 · R3 / HW encode coder | Repair only `hardware_auto.py` and `test_hardware_auto.py`. Match the complete provider-specific reason and allow only real counter suffixes. | Require 10/10 outcomes above plus simple valid forms, wrong provider, truncated nesting, mixed reasons, duplicate markers, busy and different movie bytes. Stop on one false credit or false refusal. |
| 2 · C2 / export | Finish existing #243 in its own branch. Queue serialized `cargo test --locked --offline -j1 -p effectcraft-export --lib --test it -- kept::automatic:: export_timing:: --test-threads=1`. | Warm complete AVC/HEVC history must still open strict provider once. Strict WebM fails, optional reports fallback. Kill on one substitution, stale publication or changed prior file. |
| 3 · L3 / helper host | Exercise existing blocklist and isolation tests with fake time, remapped DRM node, budget change, contention, retry and crash injection. Keep one blocklist. | Zero cross-device suppressions, no launches while blocked, fresh attempt at expiry, no leaked permit after reaping. |
| 4 · E3 / proof | From ordinary queue receipts count exact workload demand, history, declines and eligible wall. Replay current and workload-only policies on missing, stale, mixed and legacy rows. | Account for 100% of jobs. Stop if the upper bound misses the declared goal or the chosen row differs from the admitted key. |
| 5 · X3 / device operators | After 1–4, run the matrix on Mac and NVIDIA first, then each Intel, AMD and VAAPI target independently. Return raw paired tables and installed replay to proof. | Apply all gates above. Hold unsupported cells. Packaging owner must clear Apple SDK, NVIDIA Video Codec SDK, oneVPL, AMF, libva and any FFmpeg build terms before distribution. No helper added here. |

**Disposition:** design only. No Rust build, serialized Cargo slot, physical device, installed replay or release verdict for this change. The HW encode requirement remains open. Reverting this document changes no behavior.

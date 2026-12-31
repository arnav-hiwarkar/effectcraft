# One device and one operating-point sweep

Run from this directory. Use one trusted, installed helper and a single
machine for all timed exports. Use the same patched build for both arms
when measuring hardware eligibility. A comparison against 0.27.1 belongs
in a separate diagnostic run. Each plan covers one API and one codec at
30 fps in limited-range BT.709 I420. Forced capture and replay reject
duplicate JSON fields anywhere in an export report or capture manifest,
including nested probe data. A failed capture has no completion footer.

A plan has these JSON fields.

| Field | Value |
| --- | --- |
| head | Full lowercase commit of the measured build |
| api | VideoToolbox, nvenc, amf, qsv or vaapi |
| generation | Identifier for this installation, workload and driver stack |
| render_node | Integer such as 128 for Linux QSV or VAAPI only |
| codec | h264 or hevc |
| size | Two even integers, width then height |
| frames | Same positive frame count for every composition |
| kbps | Increasing integer targets from 50 to 100000, e.g. [1000,2000,3000,4500,6000,9000,12000,18000] |
| scenes | Object mapping each required scene to project, comp and reference |

Use demo, title, cards, moving, footage and heavy. At 3840×2160 use
cards4k, moving4k and footage4k instead. For example, the demo entry
can be `{"project":"demo.ec","comp":"Demo","reference":"demo.i420"}`.
Input paths are relative to the plan. Capture copies the originals, so
transfer the entire result directory and retain its printed cohort digest
separately. Leave external media and fonts fixed throughout capture.

```sh
python3 hardware_corpus.py capture plan.json /installed/hardware_export \
  /installed/hardware_export /installed/video-helper trial
python3 hardware_corpus.py score trial "$COHORT_SHA256" /tools/main10-bd
# Complete each scene's verification.json using the checks in README.md.
EFFECTCRAFT_VMAF_FFMPEG=/tools/ffmpeg python3 hardware_corpus.py table \
  trial "$COHORT_SHA256" /tools/software-bd
```

Capture pins the generation for child processes and uses the packaged
FFmpeg beside a non-Apple helper, matching automatic selection. A missing
key, a repeated key at two rates, or a device or renderer switch stops
the sweep. The session identifier links captures made in one invocation.
The operator still verifies build provenance and physical device identity.
The score stage continues collecting diagnostics on other scenes after a
quality refusal, then exits unsuccessfully if any scene failed.

The table stage runs the existing builder with all measured rates. A
refusal cannot write a candidate. VideoToolbox additionally keeps only
admitted rates meeting the same-target screen on **every** scene.
`candidate.json` is an offline result. The driver never installs it,
enables a device, or relaxes automatic selection.

### CPU demand alongside hardware timings

Each run on a host with child resource accounting records user plus system
CPU microseconds for the synchronous export and reaped descendants. The
scoring pass reports median CPU milliseconds per frame, average occupied
cores, packets fed and pictures emitted per output. Missing child CPU time
on any repeat leaves the CPU fields unknown. Driver work outside the child
tree and physical engine occupancy require independent device telemetry.

The hardware example also reports stage busy seconds. For process wall P,
job wall J, encoder time E and the largest rendering, writing or audio time
R, the free-encoder model estimates P / (P − min(E, J − R)). This assumes
unchanged work outside the encoder and allows the retained stages to overlap.
It excludes missing, fused or inconsistent timers. The median of these
conditional estimates is diagnostic only. Neither it nor the CPU counters
can qualify a calibration row.

### Check installed Auto selection

After independent installation on the capture machine, replay one admitted
point with the exact measured executable. This check expects the single
candidate table to be installed byte for byte, beside the measured helper.
The program never installs, replaces or removes files there. Keep a copy of
the completed scoring directory, original project and external inputs.

```sh
python3 hardware_auto.py trial "$COHORT_SHA256" /installed/hardware_export \
  demo.ec demo 8000 auto-receipt.jsonl
```

Add `--calibration-receipt` to save the verified point and separate counts
of ordinary and deliberately stale Auto declines. Each run records cumulative
counts before validation, including an unexpected decline that ends the audit.
Before marking the route verified, replay checks the fresh software and Auto
encoder reports against the same provider and probe rules as forced capture.
Both reports for hardware must match the job dimensions and 30/1 frame
rate. VideoToolbox requires the bitrate probe’s exact prepared fields,
including a positive integer key interval matching the scored capture.
Peak, quality and size controls invalidate this probe. Auto must report
installed calibration and repeat the scored bridge mode (VBR or CBR). A bridge
report must name one packet count and one device, numbered from one. Queue and
wait counters can vary between runs. Matching movie bytes and keys
alone cannot establish which route ran.
Version 2 records the request, actual route, evidence source and fallback
reason per arm. The hardware arm comes from the pinned forced probe capture.
Only software and the two Auto arms run during installed replay. An external
encoder receipt alone cannot establish physical hardware execution.
Duplicate JSON fields at any depth in a fresh process report stop the audit
before that run is counted or a verified footer is written.
Replay requires zero ordinary declines and one stale calibration decline.
Version 1 receipts remain readable, including early ones without counters.

To repeat the check, pass a new output path and both `--calibration-receipt`
and `--replay-calibration auto-receipt.jsonl`. Only the prior final summary
is used. Duplicate fields at any depth invalidate that summary. Workload
counts and rates must be JSON integers. Its identity, workload, route
counts, choices and movie hashes must
match the pinned evidence and replay protocol before launching. A previous
speed verdict never qualifies a new run. Use `--measure` for fresh timings.

The three fresh processes run forced software, ordinary headless Auto and
Auto with a deliberately conflicting driver generation. The two Auto
processes use the application's installed helper discovery. The negative
control requires a calibration refusal at open from the single provider
in the pinned candidate. A busy helper, another provider’s refusal, missing
installation or unknown reason cannot establish that refusal. Child-only
environment changes leave the caller's preference intact.

Require a final `route_verified` record. Auto must reproduce the live key,
probe and movie from the scored hardware trial. The other two runs must
match the software movie. Cache reuse, a renderer change or byte differences
make the check inconclusive, including harmless mux variation. The helper
and installed table are hashed after the render call. Keep the installation
fixed during the check. These three jobs verify routing on this point only.
They provide no speed estimate and never qualify another rate or device.

The final record includes `calibration_coverage` for the pinned sweep at
one exact `frames` count. `candidate_kbps_range` gives the lowest and highest
candidate rates. Use `candidate_kbps` for the exact list and `excluded_kbps`
for measured rates missing from the candidate, including gaps inside those
bounds. Unmeasured rates appear in neither list. The audit checks every
candidate key against the capture and rejects conflicting workload metadata.
Only the requested point is replayed. The bounds never authorize hardware.

Append `--measure` to replace the first two jobs with five Software / Auto /
Auto / Software blocks, followed by one stale-generation check. Each run
must still reproduce its scored route and bytes. The final record compares
explicit Hardware against its original capture control and installed Auto
against its own fresh Software control. Both use whole `renderQueue.render`
calls in seconds, including encoder startup and drain, excluding process
startup, project open and post-render installation hashing. Keep the two
sessions separate. The stale row is a single fallback observation.

For this cold/HW point, require both `route_verified` and an empty `hold`.
A timing hold exits nonzero even when routing passed. Report the median of
the five ratios of summed Software to Auto times per block. Both comparisons
retain those ratios in run order as `block_speedups`. A failed stale check
leaves the raw rows without a verified completion record. Hold below
1.5× or when Auto loses more than 10% of adjacent pairs (first Software
against first Auto, second against second). This is a local regression
screen. It cannot certify corpus quality, change installation policy or
establish a speedup over a released version.

### Windows native control against D3D12VA

For an 8-bit cold/HW trial use the same hardware_export.exe for both
runner arguments. Put ffmpeg.exe beside the provider. Verify both APIs
use the same physical adapter and driver with external engine telemetry.
A probe's device number alone cannot establish that on hybrid machines.

```text
python hardware_rd.py capture C:\bin\hardware_export.exe C:\bin\hardware_export.exe scene.ec scene.i420 trial --native qsv --probe d3d12va-probe=C:\bin\hwencode-provider.exe --comp Main --codec hevc --size 1920 1080 --frames 300 --kbps 2000 4000 8000 16000
```

Repeat with the matching native API (nvenc, amf or qsv) for each scene
and size above, on H.264 and HEVC. Score with the ordinary hardware_rd.py
score command using the capture digest. Five ABBA blocks per target use
fresh processes with zero B pictures. Run both the default VBR sweep
and a separate `--native-rate cbr` sweep. The comparison holds on
any slowdown in pooled medians or the median of five within-block speed
ratios, worst matched-quality slowdown or
positive BD-rate on any measured curve. Unstable bytes or invalid curves
leave no qualifying result. The comparison never builds a calibration
table. Separately verify engine fps, HEVC fixed QP, Main10 depth
and driver readback. Missing required modes disqualify replacement.

## Linux AV1 diagnostic

Use the same scene names, size, frames and reference fields as above with
`"codec":"av1"`. Supply distinct rendered I420 inputs. Run the six HD
scenes and three UHD scenes as separate plans on each AMD and Intel host.
Use increasing kbps for CBR and VBR. For constant quantizer trials add
`"qindex":[220,190,160,130,100,70,40,20]` in descending order.

```sh
python3 av1_linux.py hd.json /tools/main10-bd 128 cbr > hd-cbr.jsonl
python3 av1_linux.py hd.json /tools/main10-bd 128 vbr > hd-vbr.jsonl
python3 av1_linux.py hd.json /tools/main10-bd 128 cqp > hd-cqp.jsonl
```

Use trusted PATH tools including vulkaninfo, ffprobe and FFmpeg with both
AV1 encoders and libvmaf. Record driver and firmware versions alongside
the results. Keep the Vulkan loader and enumeration order fixed. The node
number selects /dev/dri/renderD128 in these examples. The runner matches
its major and minor to Vulkan DRM properties and probes each requested
mode with a one-frame encode. Acceptance does not prove driver rate
control. Compare actual payload and decoded quality. A flat or reversed
ladder cannot pass. Never pool modes, devices or resolutions.

Each target uses five ABBA blocks. The median includes process startup,
I420 to NV12 conversion, upload, encode, drain and MP4 output. Rendering,
scoring and hashing are outside the timer. This measures fresh processes
with potentially warm caches. It cannot establish cold export, iterative,
cuts-only, PNG or GPU-resident performance. VAAPI is the hardware control.
There is no comparison to software AV1 or change to export selection.

Only a final overall candidate exits zero. Any positive BD-rate or speed
below parity anywhere on the shared quality interval kills the candidate
for that cohort. Mean speed must exceed parity on every metric. Incomplete
evidence, tied means or unsupported configurations cannot qualify. Retain
partial JSON lines for diagnosis only. See the shared hardware scorer for
packet, color, full decode and worst-five-percent VMAF checks.

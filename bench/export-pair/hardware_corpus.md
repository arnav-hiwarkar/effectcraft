# One device and one operating-point sweep

Run from this directory. Use one trusted, installed helper and a single
machine for all timed exports. Use the same patched build for both arms
when measuring hardware eligibility. A comparison against 0.27.1 belongs
in a separate diagnostic run. Each plan covers one API and one codec at
30 fps in limited-range BT.709 I420. A plan has these JSON fields.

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

The three fresh processes run forced software, ordinary headless Auto and
Auto with a deliberately conflicting driver generation. The two Auto
processes use the application's installed helper discovery. The negative
control requires a calibration refusal at open. A busy helper, missing
installation or unknown reason cannot establish that refusal. Child-only
environment changes leave the caller's preference intact.

Require a final `route_verified` record. Auto must reproduce the live key,
probe and movie from the scored hardware trial. The other two runs must
match the software movie. Cache reuse, a renderer change or byte differences
make the check inconclusive, including harmless mux variation. The helper
and installed table are hashed after the render call. Keep the installation
fixed during the check. These three jobs verify routing on this point only.
They provide no speed estimate and never qualify another rate or device.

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

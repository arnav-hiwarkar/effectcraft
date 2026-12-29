# Video helper protocol (proposed)

**Source prototype, uncompiled on this revision.** See the [integration boundaries](hardware-media-engine.md). This page specifies how EffectCraft talks to a hardware
video helper, as decided in [RFC-0031][rfc-0031] (hardware video in a helper process). The host
side is in `crates/helper-host` (`video`), and export has the hook for it
(`crates/export/src/hardware.rs`, `JobOptions::hardware`, `crates/host/src/hardware.rs`), with test source
for a stand-in helper. The native CLI accepts explicit [provider commands](tessera/hardware.md)
through `--video-helper API=ABSOLUTE_PATH`. A project cannot select a binary. The Mac
prototype supports [rate control and quality readback](tessera/arena-5.md). Phase 1
covers **encoding**; decoding is reserved for phase 2
([decoding](#decoding-phase-2)). Where this page is more specific than the RFC or differs from it,
[Differences from RFC-0031](#differences-from-rfc-0031) lists it.

A **video helper** is an [external helper](external-helpers.md) that offers hardware video
encoding instead of effects. It reuses that page's process model: the helper is a child process,
requests and replies are JSON lines, pixels and packets go through the frame exchange file, a
helper that crashes, hangs or breaks the protocol is stopped, and one that does so 3 times is
turned off. This page covers only what is different for video.

## Proposed installation and consent

These rules describe the intended product. The CLI, example and test host require explicit operator configuration.

- **The user decides.** Starting a video helper needs the same consent as an effect helper (see
  [Using helpers](external-helpers.md#using-helpers)). Opening a project whose output module says
  Hardware Encoding: Auto does not start it. Confined agents and scripts without write and network
  permission cannot start it either.
- **Only the app's own install folder.** The program is `effectcraft-helper-video`, found in
  `helpers/` next to the EffectCraft executable (`Contents/Helpers` in a macOS bundle). It is not
  looked for in the settings folder, in `EFFECTCRAFT_HELPER_PATH`, in `PATH` or in the current
  folder. Effect-helper scans skip it.
- **Checked before any work.** EffectCraft reads the `hello` reply (below) first and sends nothing
  else until the versions fit.

## `hello`

EffectCraft adds `"video": 1` to its `hello`: the highest video protocol version it speaks. The
helper answers with the usual fields plus a `video` object:

```json
{"op":"hello","version":1,"name":"Hardware video","helper_version":"0.1.0","loads":[],
 "video":{"version":1,"app_min":"0.25.0","devices":[
   {"id":"nvenc:0","name":"NVIDIA GeForce RTX 3090","api":"nvenc","driver":"NVIDIA 570.86",
    "encode":[{"codec":"h264","profiles":["high"],"bit_depths":[8],"min_size":[64,64],
               "max_size":[4096,4096],"rate_control":["bitrate"]}],
    "decode":[]}]}}
```

- `video.version` is the video protocol version the helper will use. If EffectCraft does not speak
  it, or is older than `app_min`, it does not use the helper, and the message names the installed
  helper version and the version to install.
- `devices` lists every GPU the helper can use, each with a stable `id`, the `api` it reaches it
  through (`vaapi`, `nvenc`, `videotoolbox`, or later `mediafoundation`), the `driver`, and what
  it can `encode` and `decode`. Two GPUs that both offer H.264 are both listed; EffectCraft picks
  one and its render log says which. The rule for choosing is still open in RFC-0031.
- A single `encode` entry on the chosen device must cover the codec, size, profile, requested
  depth and selected rate control. An omitted list advertises no support. Both frame rate
  components and the keyframe interval must be positive. Choose exactly one control.
  Ordinary `bitrate` jobs send a positive bitrate. The [experimental VT extension](vt-rate.md)
  sends zero bitrate with `vt_quality_permille` and requires the same point and hardware confirmation.
- The [fixed HEVC luma QP trial](tessera/astra20-cqp-roi.md) requires `hevc_cqp` in the entry,
  zero `bitrate_kbps`, integer `hevc_cqp` from 1 to 51 and a key interval of at least two.
  The matching `encode.opened` must report hardware, zero reorder, provider, profile, bit depth,
  probe frame count and `requested_rate` with mode `cqp`, matching `hevc_cqp`, zero
  `average_kbps`, `peak_kbps`, `buffer_kbits` and false `driver_readback`.
  Only this extension includes `cqp_probe`, three base64 strings holding complete disposable
  length-prefixed IDR/P/IDR samples, each at most 192 KiB decoded. Movie packets stay in the
  exchange file. The host parses both probe and movie headers against the returned hvcC.
- The optional NVENC final still trial uses ordinary VBR with key interval at least two.
  The host starts the trusted provider with `--nvenc-tail=300:282` for a 300-frame movie
  ending in 282 identical pictures. Only that launch may return
  `"nvenc_tail":{"frames":300,"held":282,"movie_inputs":19}` in `encode.opened`.
  Require the exact named counts, with `2 <= held <= min(frames, 600)`,
  `frames <= 4294967295` and `movie_inputs = frames - held + 1`. The receipt must
  match the hardware session, profile, depth, bitrate and forced-IDR probe, with
  one raw probe input, eleven coded probe frames, three checked packets, delay eight
  and zero reorder. Omit AQ, comparison and quality controls. The first held picture
  is a real input. The host submits all logical frames. The helper verifies every
  subsequent picture against that input before releasing its output. A count or
  picture mismatch fails the job, even if the encoder has already produced clones.
- The experimental `nvenc_cq` control requires its own HEVC entry, Main or Main10, key interval
  at least two, zero `bitrate_kbps` and an `nvenc_cq` object with integer `quality` from 1 to 51
  and `peak_kbps` from 1 to 1,250,000. Omit `hevc_cqp` and `vt_quality_permille`. The bridge
  echoes the object in `requested_rate`, with mode `vbr_cq`, zero `average_kbps`, matching
  `peak_kbps`, one second of `buffer_kbits` and false `driver_readback`. Require hardware,
  matching session and forced-IDR parameters, zero reorder, delay eight, `probe_inputs` one,
  `probe_frames` eleven and three checked packets at open. The `nvenc_cq_probe` object holds
  `comparison_quality` (49 for targets below 26, otherwise 4), plus `comparison` and `requested`
  arrays of three IDR/P/IDR slice byte lengths each. The bridge repeats each trial, retaining
  the last requested session. The host requires a higher total for the lower target number.
  This evidence describes a size response. It cannot establish visual quality or read back
  the device's rate controls.
- The helper answers `describe` with no effects.
- **Start-up order.** The helper starts its hardware APIs (CUDA, VA-API and others) on one thread,
  in a fixed order, before it answers `hello`. Starting NVENC and VA-API on two threads at once
  can deadlock with NVIDIA's VA-API driver.

## Pictures

Video does not use the effect protocol's float RGBA image refs (16 bytes a pixel, about 133 MB at
4K). A picture is **8-bit or 10-bit 4:2:0, three planes**, Y then U then V. The luma plane is `width ×
height`; each chroma plane is `width/2 × height/2`. Width and height are even and within the
device's `min_size` and `max_size`; other sizes are declined before the encoder opens. Every
`encode.frame` describes the three planes itself (see [Encoding](#encoding)). EffectCraft version 1
always sends them tightly packed (`stride` in bytes equals sample width times bytes per sample), Y then U then V, one after the other in
the slot's `in` region; a later version can add padding without changing the message. Colour is
given once per job, in `encode.open`, as [H.273](https://www.itu.int/rec/T-REC-H.273) code points.
The hardware route uses limited range. Omitted `bit_depth` means 8.
HEVC Main10 requires `"profile":"main10"` and `"bit_depth":10` on open.
Each sample occupies a little-endian u16 with the top six bits clear.
The helper interleaves chroma and left-shifts into P010 where needed.
The host requires the profile and both component depths in hvcC and SPS
to agree. See [rate negotiation](tessera/full-intent.md) for the optional
guarded translation, per-provider receipt fields and failure behavior.

## Encoding

```
encode.open → encode.opened → ((encode.frame | encode.surface | encode.repeat_surface | encode.surface_patch) → encode.packets)… → encode.flush → encode.flushed
              → encode.close
```

| Request | Reply | |
|---|---|---|
| `{"op":"encode.open","job":1,"device":"nvenc:0","codec":"h264","width":1920,"height":1080,"rate":[30,1],"bitrate_kbps":15000,"profile":"high","keyint":60,"colour":{"primaries":1,"transfer":1,"matrix":1,"range":"limited"},"slots":[{"in":{"offset":0,"len":3110400},"out":{"offset":3110400,"len":1048576}},…]}` | `{"op":"encode.opened","job":1,"codec_config":"<base64 avcC>","delay":2}` | `job` is chosen by EffectCraft and is never reused. `slots` is the memory the helper may use, decided by EffectCraft. `codec_config` is the `avcC` (H.264) or `hvcC` (HEVC) record for the MP4 sample entry. `delay` is the maximum number of frames the encoder can hold back, at most 64; a larger `delay` is a protocol break. The optional `reorder` (default: `delay`, and never more) is how many frames early every `dts` is; an encoder that only buffers and never reorders says 0. `hardware` (default false) is true only when the encoder's own API reports, for this job, that it runs on hardware; the render log says "hardware encoder" only then. |
| `{"op":"encode.frame","job":1,"frame":0,"slot":0,"planes":[{"offset":0,"stride":1920,"size":[1920,1080],"len":2073600},{"offset":2073600,"stride":960,"size":[960,540],"len":518400},{"offset":2592000,"stride":960,"size":[960,540],"len":518400}]}` | `{"op":"encode.packets","job":1,"frame":0,"packets":[{"offset":0,"len":41230,"pts":0,"dts":-2,"key":true}]}` | The picture is in `slots[0].in`. `planes` lists Y, U and V: `offset` is from the start of the file, `size` is in samples, `len` is `stride × height` bytes. EffectCraft sets them, and the helper reads only them. The reply means the slot may be reused and says where the packets are, inside `slots[0].out`. It may hold no packets (the encoder is still holding frames) or several. |
| `{"op":"encode.flush","job":1,"out":{"offset":…,"len":…}}` | `{"op":"encode.packets","job":1,"frame":null,"packets":[…]}` then `{"op":"encode.flushed","job":1}` | EffectCraft sends it only after every `encode.frame` has been answered, and after it sends only `cancel` or `encode.close`. The helper answers with exactly one `encode.packets` with `"frame":null` (its `packets` may be empty), then exactly one `encode.flushed`. The packets are the rest of the stream, inside `out`, and their offsets are counted from it. EffectCraft sizes `out` for the frames the encoder still holds: at least `(delay + 1)` times the length of a slot's `out` region. If the encoder's output still does not fit, the helper answers `error` with code `packet_too_large`. |

An optional [semiplanar input](tessera/m5-transport.md) uses the same v1
slots, deadlines, frame numbers, output bounds and acknowledgements. Every
rule below for a pending frame applies equally to either request. The
matching encode entry must advertise the exact layout in `surface_formats`.
A session can switch layouts per picture. Existing clients can keep sending
three planes. For example, `{"op":"encode.surface","job":1,"frame":0,"slot":0,"layout":"nv12"}`
has no plane descriptors. Starting at the slot input offset, send tight Y
then interleaved UV at the same byte pitch. Use width bytes for NV12 and
twice width for P010LE (`p010le`, high ten bits, low six zero). This
extension transfers bytes through the exchange file. It carries no GPU handle.

An entry that also advertises `"repeat_surface":true` accepts
`{"op":"encode.repeat_surface","job":1,"frame":1,"slot":1,"previous":0}`.
Reuse the immediately preceding input of this job, normally a surface,
repeat or surface patch. Reject frame zero, a stale predecessor, an
unnegotiated planar predecessor or an invalid slot. Read no bytes from
the slot. Encode a fresh
picture with the next timestamp and normal packet, delay and output credit
rules. A helper may retain one immutable input independently of the exchange
slot. Release that reference before filling another picture or ending the job.
Without this capability the host sends each picture in full.

An AMF or QSV session may return `"planar_repeat_v1":true` in
`encode.opened` alongside negotiated surface repeat support. This permits
`encode.repeat_surface` immediately after a validated `encode.frame`.
Retain the packed NV12 or P010LE bytes that reached the pipe writer.
Each repeat advances the ordinal and preserves the planar origin.
Neither that input nor its repeats can serve as a surface patch base.
Without this extension every planar upload invalidates repeat eligibility.

An AMF or QSV session may independently return `"surface_patch_v1":true` in
`encode.opened`. This requires the negotiated surface format and repeat
support. For example, `{"op":"encode.surface_patch","job":1,"frame":2,"slot":0,"previous":1,"spans":[[0,4096],[8192,12288]]}`
requests a fresh encode from the preceding retained surface with two byte
ranges replaced. Each pair is a half-open interval relative to the current
slot's input start and the same offset in the retained surface. Read only
these bytes. Every other byte of the exchange slot may be stale. Require
1 through 128 nonempty, sorted, disjoint, even-aligned ranges within the
opened picture length. Enforce P010 padding on changed words. Use the
same predecessor, slot, deadline and output rules as for a repeat. A
successful patch becomes the next retained surface. A planar request
breaks the patch chain. Bad input or a short read ends the job, including when
an earlier span was already applied.

A tuned AMF/QSV provider can return a slot while its writer still owns
the complete validated picture. It must stop referencing the exchange
input before the slot reply. No later write or successful flush may
precede that write's success. A failure discovered after the slot reply
fails the job. The optional `encode.flushed` field `amf_qsv_overlap_v1`
reports integer counts `ready`, `ahead`, `dependent`, `fallback` and
`wait_ns`. Each input after the first found a ready write, prepared a
fresh read ahead, waited for a repeat or patch predecessor, or waited
because spare storage was unavailable. These first four counts must
sum to `max(frames - 1, 0)`. The host checks `frames` against the
number of answered movie requests and bounds each kind of wait by the
submitted input types. The last field sums time spent collecting writer
results after a pending poll and during drain. Omission conveys no timing
information.

| `{"op":"encode.close","job":1}` | none | Free everything for the job. EffectCraft sends it after `encode.flushed` or `cancelled`, and frees or reuses the job's regions only then. If the helper was stopped first, there is no reply to wait for: the exchange file is dropped and its regions are never reused (see [stopping](#timeouts-and-errors)). |
| `{"op":"cancel","job":1}` | `{"op":"cancelled","job":1}` | Stop now. After it sends `cancel`, EffectCraft ignores every reply for the job except `cancelled`, so replies for frames still in flight are not protocol breaks. The helper stops using the job's regions before it replies `cancelled`, and `cancelled` ends every frame of the job that is still outstanding. |

- **Packets are MP4 samples.** Each is a sequence of length-prefixed NAL units, every length a
  4-byte big-endian number, which is what `codec_config` declares (`lengthSizeMinusOne` 3). A
  helper whose API produces Annex B converts it. EffectCraft writes the bytes into the MP4 as
  they are.
- **Packet offsets** are counted from the start of the region the reply uses (`slots[slot].out`,
  or the `out` region of `encode.flush`). In the example the packet starts at file offset
  3110400 + 0. EffectCraft adds the region's offset and checks that `offset + len` is within the
  region's length. Within each reply, every packet must occupy a nonempty, disjoint range.
  Ranges may be adjacent or in any order. EffectCraft reads packets in reply order.
- **Timestamps** are in units of 1 / `rate[0]` seconds, so frame `i` has `pts = i × rate[1]`.
  Packets come in decoding order, and packet `n` has
  `dts = (n - reorder) × rate[1]`. Preserve negative initial decoding times.
  A sync sample at n must show frame n and all earlier display frames must
  already have arrived. Reordered pictures cannot cross a sync boundary.
  See [closed B pictures](tessera/bframes.md) for the opt-in provider modes.
- **Who owns what.** EffectCraft decides every offset. The helper reads only the slot it is told
  to and writes only that slot's `out` region (or the `out` region of `encode.flush`). EffectCraft
  checks every offset and length it gets back with checked arithmetic against the regions it gave
  out.
- **A reply frees the slot, not the picture's packets.** The helper answers `encode.frame` as soon as
  it has copied the picture, also while the encoder still works on it; the packets come in a later
  reply. It must never hold back more than `delay` frames.
- **Backpressure.** At most 8 frames, and at most 256 MiB, are queued plus in flight together. When
  the budget is used up EffectCraft waits for a reply before sending the next frame, so a slow GPU
  slows the export and does not use more memory. For helpers that acknowledge inputs promptly
  even while buffering output, the host can opt into at most two slots. This mode also bounds
  the aligned input, output and flush regions per job. If the reported delay makes the flush
  exceed that budget, the host cancels and closes the job before sending any pictures.
- **Reusing frame slots at flush.** The process bridge can offer `flush_reuse_bytes` in
  `encode.opened` for two contiguous slots starting at zero. The host requires a matching live
  hardware probe and exactly `(delay + 1) × slot output length` bytes. It reserves the larger of
  the slot span and flush length before frame zero. Only after every frame reply is copied out
  can `encode.flush` use offset zero with that exact length. The helper verifies the layout and
  file size again. Otherwise the host reserves a separate flush region after the slots.
- **Replies are in frame order,** `error` replies included.
- **Control lines** are at most 1 MiB including any stdout prefix and the final newline.
  The host rejects an overlong stdout line before reading its suffix as a new record.
  The reply after the marker must be UTF-8. A driver can print other bytes before the
  marker. EOF cannot complete an unterminated reply. Pictures and packets never go through the pipe.

### A normal job

An encoder that holds back one frame (`delay` 1), two frames. `E` is EffectCraft, `H` the helper:

```
E  encode.open     job 1                     H  encode.opened       delay 1
E  encode.frame    job 1, frame 0, slot 0    H  encode.packets      frame 0, packets []
E  encode.frame    job 1, frame 1, slot 1    H  encode.packets      frame 1, 1 packet (pts 0)
E  encode.flush    job 1, out {…}            (sent once both frame replies are in)
                                             H  encode.packets      frame null, 1 packet (pts 1)
                                             H  encode.flushed
E  encode.close    job 1
```

Out of order: after frames 0 and 1 are sent, a reply for frame 1 before the reply for frame 0 is a
protocol break, and so is `encode.flushed` before the `encode.packets` with `"frame":null`.
Anything the helper sends for job 1 after `encode.flushed` arrives for an ended job (EffectCraft
sends `encode.close` as soon as it reads `encode.flushed`) and is dropped.

### Job and frame ids

`job` is a positive whole number that EffectCraft takes from a counter that only goes up, so an id
is never reused within one helper process. A helper that is restarted, or a second helper process,
is a separate connection and may see the same number again. `frame` counts from 0 inside a job and is
never reused in it. Every id EffectCraft has sent is **issued**. A job is **open** from
`encode.open` until EffectCraft sends `cancel` or `encode.close`; after that it is **ended**, and
it stays ended. An id EffectCraft has not sent is **never issued**.

### What EffectCraft does with each reply

A **protocol break** stops the helper and counts towards the 3 stops. A **job error** ends one job
without counting as a crash. A reusable helper carries on. After input dispatch a helper
dedicated to that export can instead be stopped immediately, dropping the whole exchange.

| Reply | EffectCraft |
|---|---|
| `encode.opened` for an open job with an `encode.open` outstanding | Accepts it; the job can take frames. |
| `encode.packets` or `error` for an open job, for the oldest outstanding frame, with every packet (if any) nonempty, inside its region and not overlapping another packet of the same reply | Accepts it. |
| After `encode.flush`: the first `encode.packets` with `"frame":null`, every packet (if any) nonempty, inside the `out` region of that `encode.flush` and not overlapping another packet of the same reply | Accepts it. |
| After that batch: `encode.flushed` | Accepts it; the job is complete and EffectCraft sends `encode.close`. |
| `encode.packets` with `"frame":null` or `encode.flushed` when no `encode.flush` is outstanding; a second `encode.packets` with `"frame":null`; `encode.flushed` before the batch; `encode.opened` when no `encode.open` is outstanding | Protocol break. |
| No reply to `encode.open`, `encode.frame`, or `encode.flush` (the batch and `encode.flushed` both count) in time | Protocol break: EffectCraft stops the helper ([timeouts](#timeouts-and-errors)). |
| `encode.packets` or `error` for an open job with a `frame` that was never sent, already answered, or not the oldest outstanding; or `error` without `frame` when no `encode.open` or `encode.flush` is outstanding | Protocol break. |
| `encode.packets` with an empty packet, overlapping packets or a packet outside its region | Protocol break. |
| `encode.opened` with a `delay` over 64 | Protocol break. |
| `error` without `frame` while an `encode.open` or `encode.flush` is outstanding (for a flush, instead of the batch or of `encode.flushed`) | Job error. A surviving helper receives `cancel`, then `encode.close`. |
| `error` with `packet_too_large`: the helper says the encoder's output does not fit the `out` region it was given, and it did not write past it | Job error. |
| `cancelled` for a job EffectCraft sent `cancel` for | Accepts it; the job's frames are over. |
| `cancelled` for an open job | Protocol break. |
| Any other reply for an **ended** job (late replies for frames that were in flight, a second `cancelled`), and any reply except `cancelled` for a job that has just answered with an `error` and has not been cancelled yet | Dropped and logged. The regions it names are not read. Not a break. |
| Any reply for a job that was **never issued** | Protocol break. |
| A line that does not parse, or is over 1 MiB | Protocol break. |

## Timeouts and errors

- **Per frame, not per export.** A frame is outstanding from `encode.frame` until its reply, until
  `cancelled`, or until the helper has exited. If the oldest outstanding frame waits longer than the
  timeout (30 s by default, set with `EFFECTCRAFT_HELPER_VIDEO_TIMEOUT`, as
  `EFFECTCRAFT_HELPER_TIMEOUT` is for effects), EffectCraft stops (kills) the helper and waits for
  it to exit. A GPU that hangs without exiting ends the helper instead of making the export look
  busy. The timeout detects a hung helper; it is not a strict arrival deadline: a reply that is
  already queued when EffectCraft next reads is accepted even if it came after the timeout.
  `encode.open` and `encode.flush` use the load timeout (600 s); for a flush it covers the
  `encode.packets` and the `encode.flushed` together. After `cancel` the frames of that job have no
  timeout; `cancelled` is due within the same 30 s, or EffectCraft stops the helper.
- **`{"op":"error","job":1,"frame":3,"code":"…","message":"…"}`** answers one request. `frame` is
  there when it answers an `encode.frame` (it ends that frame's timeout) and absent for
  `encode.open` and `encode.flush`. The job is over. For a dedicated export after input dispatch,
  EffectCraft stops the process without waiting for a cancellation acknowledgement. Otherwise it
  sends `cancel`, then `encode.close` once `cancelled` arrives. Frames sent before the error are not
  answered; a late reply for one is dropped. Codes: `unsupported` (the settings are declined),
  `device_lost`, `out_of_memory`, `packet_too_large` (the encoder's output for a frame does not fit
  the `out` region), `encoder`. All of them are job errors.
- **EffectCraft stops the helper** when it exits, closes stdout, sends a line that does not parse
  or does not fit, breaks the rules above, or misses a timeout. After 3 stops it is turned off and
  listed in `helper_blocklist.txt`. Settings Retry clears all blocks immediately. Effect helpers
  and the unnamed example stay blocked until Retry. A named video block expires after one
  hour and clears its strike count. The next export must still open a fresh session.
  An adjacent comment records the expiry for restarts. Older plain video ids acquire a
  deadline on the first matching named lookup. The running app uses elapsed time, and the
  remaining time restored after a clock change is capped at one hour.
  For a named adapter, failures before device selection count against the installation and
  selected provider. From `encode.open` through close, they count against that installation,
  helper version, API, device id and driver. A blocked device is skipped after hello, leaving
  siblings available. The file holds opaque video identifiers and expiry times. Installation changes include
  the helper and configured encoder executable paths, sizes and modification times, render
  node and optional `EFFECTCRAFT_HW_DRIVER_REVISION`. Change that revision after a driver
  upgrade when the bridge advertises only “operator installation”, or retry in Settings.
  A bridge that contradicts the launched VBR, CBR or B-frame request, or reports a
  live probe inconsistent with the requested session, counts toward that
  device's limit. An absent legacy probe declines the live trial without a
  strike. The process bridge defaults to zero reordering. An explicit B1
  trial implies one reordered picture. A conflicting `EFFECTCRAFT_HW_BFRAMES`
  setting, changed reorder depth or reordered session without VBR and a
  key interval of at least three disqualifies the open before movie input.
  Bitrate intent requires the same forced-IDR evidence as a live
  probe. These receipts describe the helper's observations and requests.
  They cannot certify hardware execution or effective driver controls.
- **Repeated unsupported probes.** Named adapters still run a fresh child and hello.
  After a clean `unsupported` open refusal and successful cancellation and close, the host
  skips another identical open for five seconds. This saves the exchange reservation and
  vendor probe. The in-memory cache holds up to 128 entries and includes the device identity,
  capabilities, complete open settings apart from job id, helper arguments and bridge rate,
  reorder, trial and upload queue options. Retry clears it and discards older in-flight
  refusals. Resource errors, cancellation and broken replies are never cached
  as unsupported. A bridge that maps transient errors to
  `unsupported` can delay recovery until expiry. Each accepted session still needs a live open.
- **Repeated open timeouts.** If the host spent at least one second awaiting
  an `encode.open` response and ran out of startup time, the same cache records
  a distinct timeout for five seconds. The next attempt compares its remaining
  time before reserving the exchange with the previous response wait, rounding
  both up to 100 ms. A larger budget bucket retries live. A hit skips only that
  device and plan. The original timeout counts toward the crash limit. Hits
  neither add strikes nor extend expiry. Retry in Settings clears both kinds
  of entries. Launch, hello, send, pipe and frame failures cannot create this entry.
- **A stopped helper's exchange file is never reused.** A child of the helper can map the exchange
  file too, and on Unix it can leave the process group (`setsid`), so EffectCraft does not try to
  prove that every such process has exited. After a stop it drops the exchange file and gives the
  next helper a new one, so a stray process can only write into a file nobody reads. Within
  one live helper, reuse across jobs requires `encode.flushed` or `cancelled`. The negotiated
  slot reuse above applies only to the same job's final flush.
- **Stopping the helper is bounded.** EffectCraft kills the helper process and waits for it to
  exit for at most 5 s and only within the remaining startup budget during a probe. If the child
  is still running, a background thread waits to reap it so the next adapter can start. Processes the
  helper started are not tracked or killed: the rule above is what keeps their writes harmless.

What EffectCraft does with a failure:

| When | What happens |
|---|---|
| Before the first frame (`unsupported`, no helper, version mismatch, blocked) | With Hardware Encoding: Auto, the built-in encoder runs and the render log says why. |
| After frames have been sent (a crash, a hang, `device_lost`) | The export ends with an error that says what failed. The format is never changed silently, and hardware and software output are never mixed in one file. |

A hardware export writes to a temporary file and replaces the destination only when it finishes,
so a failed or cancelled export leaves any existing file as it was.

## Differences from RFC-0031

[D3](https://github.com/storytold/craft-contrib/blob/main/rfcs/0031-hardware-video-helper.md)
describes the frame format. This page follows it, with these differences and additions:

- **Plane descriptors** are in every `encode.frame`, as D3 says. Colour information is not: it is
  sent once per job, in `encode.open`, because it cannot change inside a job.
- **Replies for a cancelled or old job** are ignored, as D3 says, but only for ids EffectCraft has
  issued. A reply for a job id it never issued is a protocol break.
- **Limits** D3 leaves open ("a few frames", "a cap on the bytes") are 8 frames and 256 MiB.

## The negotiated plan (what export checks today)

The hook is whole-request-or-nothing, and the choice of encoder is made once, before frame 1:

- **Declined in `export`, before any process starts:** codecs other than H.264/HEVC; a chosen HEVC level, non-default H.264 presets, non-RGB channels, fields,
  unsupported colour, odd or zero coded sizes, sizes over 65535, private timeline renders and
  exports to a sink (web). Output sizing may have already cropped an odd source size. RGBA
  is an error for these formats. One `encode` capability entry must cover codec,
  profile, size, requested depth and the requested rate control, or `encode.open` must answer `error`.
  There is no "opened, but with Main instead of High" reply: `codec_config` is parsed and its
  SPS must show the asked profile, size, 4:2:0 and requested depth, or the job is refused.
  The host also checks the coded padding, crop, parameter-set references and any explicit
  colour or range claims. Missing colour codes can be supplied by the container.
- **Fallback only before frame 1.** Everything up to and including `encode.opened`, the check of
  its configuration and the reservation of all exchange memory happens before the
  first frame is submitted. Any failure there (no helper, wrong version, crash, hang, refusal,
  no memory) runs the built-in encoder, with the reason in the render log and in the result's
  `encoder` text. The same applies if the client detects a dead helper or a local exchange
  failure after open and can prove that it never attempted to send a frame request for this job.
  It drops the session and starts the built-in movie at frame zero before opening any output.
  Cancellation always stops the export. Once a frame request may have reached the helper,
  even a failed write or missing first reply ends the export. Delayed packets never permit retry.
- **Packets are checked, not believed.** Each sample: whole length-prefixed NAL units, none
  empty, only NAL types allowed in a sample, no parameter sets differing from the configuration,
  no parameter sets in samples at all, `key` exactly when the sample holds an IDR slice (a CRA picture is
  refused: its leading pictures would not decode after a cut),
  the first sample a key, one whole picture per sample, frame 0 first, `dts` up by exactly one
  frame, each `pts` belonging to a submitted frame and arriving exactly once, the key interval
  honoured, and at the end samples = frames. The slice header parser uses a bounded prefix.
  Dependent HEVC segments require an earlier independent segment. Unsupported slice layouts
  fail closed. Header checks cannot establish reconstruction quality or achieved bitrate.
- **Bounded memory.** At most two input pictures in the exchange file, with a 256 MiB per-job
  limit. At 3840×2160 Main10 with delay eight, negotiated reuse needs 62,208,000 bytes
  instead of 118,195,200 bytes. On Linux the host reserves new space with default-mode
  `fallocate` in chunks of at most 1 MiB. Unsupported filesystems and other platforms use
  zero writes. Both paths reserve space before input, so a full `/dev/shm` causes refusal
  before frame zero. Cancellation and startup time are checked between chunks.
  The `effectcraft_helper_host` debug log reports successful growth operations separately
  from frame uploads. Compare allocated bytes, bytes written as zeros and elapsed
  nanoseconds across both the initial slot reservation and any extra flush space.
  Include the first frame in timing comparisons because page initialization can move there.
- **No hang.** Waits (hello, open, frame, flush) watch the stop flag every 50 ms; a stop kills
  the helper. Frame timeout 30 s; the whole of start-up shares one 30 s deadline for an export
  (not the 600 s load timeout: nobody waits 10 minutes before the first frame).
- **One helper process per export**, killed at the end. Publishing goes through the existing
  strict replacement (folder lock, identity check, journal, one commit after all checks), also
  when the built-in encoder had to step in, so a failed export leaves any existing destination
  file as it was.
- **Optional export session pool.** Set `EFFECTCRAFT_ENCODER_SESSION_POOL=1` in the host to
  limit export helpers to two per process, leaving room for a calibrated pair. A third
  launch reports a busy bridge before allocating an exchange or starting a child. The
  slot stays occupied until the host confirms child exit, even after cancellation.
  Each export still starts a fresh helper and passes the usual device, concurrency and
  quality checks. This limit is off by default and does not count driver-internal sessions.
- **Open, for VideoToolbox:** it only gives a configuration with the first frame, so the helper
  encodes one throw-away picture in a second session with the same settings to answer
  `encode.opened`, and checks the real first frame gives the same configuration (else `error`
  for frame 0, which is after frame 1 was submitted, so the export fails rather than falling
  back; that is the price of the check and it is stated here, not hidden).

### VideoToolbox queue receipt

For fixed or automatic bounded depth, the VideoToolbox helper adds an
optional `vt_queue_v1` object beside `vt_frames` in `encode.flushed`.
The unset control and older helpers may omit it. Only the zero-reorder
hardware session on a VideoToolbox device reports this data to the export.
The host verifies the frame count, open delay and observed packet backlog.
A packet may wait for room in an exchange slot after its callback. Thus
the callback backlog and tail may be smaller than the host's counts.

| Fields | Meaning |
|---|---|
| `auto`, `cap`, `target`, `trial` | Automatic mode, hard delay, final soft target and whether its comparison is outstanding |
| `peak`, `tail` | Maximum callbacks owed after submission processing and callbacks owed at entry to flush |
| `submit_ns` | Time inside live frame submission calls after the initial IDR |
| `forced`, `forced_ns` | Count and elapsed time of reply-window completion calls after the initial IDR |
| `pool_prefix`, `pool_full`, `pool_ns` | Counts of selective and full completion calls for allocation pressure and their combined duration |
| `drain_ns` | Final encoder drain duration before writing the tail to the exchange |
| `windows`, `sampled_depth`, `sampled_mfps`, `baseline_mfps` | Completed sizing windows, latest sampled depth and throughput in thousandths of a frame per second, plus its comparison rate when available. Zero windows means no sample. |

The host times waits for full exchange slots separately. The exporter
attaches the summary after validating the last sample batch. Helper
measurements are self-reported and may overlap host waits. The receipt
grants no new capability and cannot waive rate or bitstream checks.

### VideoToolbox import receipt

The optional `vt_import_v1` object in `encode.flushed` is independent of
`vt_queue_v1`. All four fields are unsigned 64-bit integers. The host
compares `vt_frames` with delivered frames and the byte counts with the
actual requests sent by the job. A missing object leaves import cost
unknown. A malformed object or inconsistent count fails the job.

| Field | What the helper counts |
|---|---|
| `slot_bytes` | Active bytes read from the exchange into CoreVideo, even when the host updated only part of the slot |
| `scratch_bytes` | Planar chroma copied to row scratch |
| `repacked_bytes` | Interleaved planar chroma written back plus planar Main10 luma shifted in place |
| `fill_ns` | Time filling fresh buffers, including the first frame, format checks, lock, reads, validation, conversion and unlock |

Each fresh planar or surface input reads one tight picture. Each planar
input copies one third of a picture to scratch and repacks one third at
eight bits or the whole picture at ten bits. Surface inputs need neither
pass. Retained repeats, the disposable probe and row padding contribute
zero bytes. Pool waits, encoder submission and drain are outside the fill
timer. These are payload counts. Double each for logical reads plus
writes, with no inference about driver copies or physical bandwidth.

### VideoToolbox input slot reuse trial

Set `EFFECTCRAFT_VT_SPARSE_INPUT=1` on the host to try fewer writes for
hardware VideoToolbox jobs with negotiated NV12 or P010LE input of at
least 1 MiB. The default keeps the full write. This changes no wire field.
The helper still receives a complete picture at every `encode.surface`.

The first upload fills the entire slot. For each 16 KiB block, the host
records a four-byte pattern only if it repeats through the last byte.
A subsequent upload to that same free slot can skip a block only after
proving it has the same pattern throughout. This covers interleaved
ten-bit UV pairs as well as luma. Unknown blocks always get written.
Adjacent writes coalesce. More than eight runs or less than a quarter
of the picture saved sends a single full write. A planar overwrite or
write failure clears that slot's record. A retained repeat leaves it
alone. Records last one job and rely on v1's output-only helper writes.

When the same hardware session negotiated repeats and acknowledged its
previous picture, a new allocation matching every recorded byte of that
picture can use `encode.repeat_surface`. The host never waits for an
acknowledgement just to take this path. An unknown block, unacknowledged
picture, planar overwrite or failed input write prevents this shortcut.
The helper keeps its own CoreVideo buffer. No GPU handle crosses processes.
A failed repeat after dispatch remains terminal.

With a queue receipt, the trial adds proven repeat count, host bytes written, bytes reused in
slots and input time including pattern comparisons. The two byte counts
sum to the size of submitted uploads including planar frames. Retained
repeats contribute to neither. The host debug log also carries the counts.
The file reservation remains. Uploads still require full helper reads and CoreVideo buffers.

For an A/B comparison, hold the encoder, input, depth and retained-repeat
setting fixed. Compare reconstructed input bytes and timestamps first.
Measure cold and sustained export time separately for flat moving titles,
footage and textured effects. Pattern scans and additional seeks can cost
more than the writes saved. No throughput improvement has been measured.

## Protocol v2

### Probe messages

The standalone [craft-hwencode workspace](../helpers/craft-hwencode) defines the v2
probe types under `craft_hwencode::v2`. The independent `hwencode-probe` command retains the fleet policy interface. The app still speaks v1. Probe transport, hardware verification and
the host's v2 encode loop remain future work.

- The video section of `hello` carries `version`, `app_min` and `devices` (an array
  of `DeviceCaps`). A single codec entry must satisfy the complete plan. Rates
  are positive rational pairs. Quality intent uses a normalized level from 0 to 1.
- On the dedicated probe channel, send one `ProbeRequest` with `version: 2`, a
  positive `id`, the full `plan` and a `key` containing `adapter`, `backend`,
  `driver` and `helper_version`. IDs are unique within a connection.
- A `ProbeResponse` echoes the version and id. Its `result` has either
  `status: "accepted"` with the key and `opened`, or `status: "refused"` with a
  snake_case `reason`. For example, a busy encoder replies
  `{"version":2,"id":1,"result":{"status":"refused","reason":"session_limit"}}`.
  A crash has no reply. The host records `probe_crashed`.
- `opened` carries `actual` (applied plan, vendor preset, vendor rate and
  approximation flag), `codec_config` (a byte array in this probe message),
  `delay` and `reorder`. A changed plan or approximate mapping is refused.
  Structural checks alone cannot certify a bitstream.

### Mock harness

The app workspace excludes helpers. Fork CI needs to select this manifest explicitly.

```sh
cargo test --manifest-path helpers/craft-hwencode/Cargo.toml
cargo run --manifest-path helpers/craft-hwencode/Cargo.toml --bin hwencode-probe-v2 -- --backend mock
```

The harness writes JSON to stdout or a new file selected by `--json PATH`, and a
summary to stderr. Each case submits one synthetic picture to a throwaway mock
session. The report marks `hardware_verified` false and leaves unmeasured
metrics null. It cannot establish hardware availability, picture quality or speed.

### Encoder design

The original version 1 uses 8-bit 4:2:0 and bitrate. Negotiated extensions add HEVC Main10 and guarded rate plans. Production experiments here use the file-backed v1 route. The v2 design targets vendor encoders — VideoToolbox (macOS), NVENC
(Windows/Linux, NVIDIA), AMF/VCN (AMD), oneVPL/QSV (Intel), VAAPI (Linux) — under these rules,
which v1 already follows in miniature:

- **Probe, don't trust lists.** Capability means: a probe process started the vendor API, opened
  a real session with the exact settings, and encoded one probe frame whose packets parsed.
  Drivers list codecs they cannot encode and crash on session creation, so `hello` capabilities
  are a claim the probe then verifies, cached by (device, driver, helper version), with a
  blacklist for device/driver pairs that crashed. A probe crash is a refusal with a reason,
  never a host crash.
- **Negotiate the whole plan or refuse with a stated reason, before frame 1.** The plan carries
  intent (codec, profile, bit depth, chroma, alpha, size, rate, rate-control intent, key
  interval, colour, HDR metadata); the helper answers accepted-with-actual-settings or refused
  with one reason (`no_device`, `driver_too_old`, `codec_unsupported`, `profile_unsupported`,
  `bit_depth_unsupported`, `chroma_unsupported`, `alpha_unsupported`, `rate_mode_unsupported`,
  `resolution_unsupported`, `session_limit`, `probe_crashed`, `blacklisted`, `helper_missing`,
  `version_mismatch`, `surface_import_failed`, `quality_policy`). Auto then falls back to the
  built-in encoder and says why, in the log and the result; Required refuses the job up front.
  Nothing is silently downgraded: not depth, chroma, alpha, rate mode or profile, and the
  actual vendor settings are echoed in `encode.opened` and the render log.
- **Rate control is intent, mapped per vendor, never by number.** Bitrate+peak, CBR, constant
  quality and quality-with-cap map differently on each API (VideoToolbox quality is Apple
  Silicon only; AMF constant quality is a CQP approximation and must be labelled approximate;
  VAAPI must say whether it used ICQ or CQP). A mapping that cannot honour the intent is a
  refusal, not an approximation. Preset names are vendor-local; the plan carries
  Draft/Balanced/Quality/Archive intent plus explicit overrides.
- **Unsafe code lives only in the helper.** The app workspace keeps `unsafe_code = "forbid"`.
  The helper is a separate program whose only unsafe modules are the named vendor FFI/session
  modules, each block with a `// SAFETY:` invariant, RAII ownership of sessions and surfaces,
  callbacks under `catch_unwind`, vendor libraries loaded at run time from explicit system paths
  (never the current folder or `PATH`), hand-written ABI declarations so no vendor SDK headers
  are redistributed, and every byte from the host validated as untrusted. A driver crash then
  kills the helper, not the project.
- **Pictures: shared memory first, surfaces only if measured.** V1's exchange file (packed
  NV12/P010 with explicit strides in v2, credit-bounded slots) comes first; what
  the copies cost per frame has to be measured. Zero-copy surface pools (IOSurface,
  D3D11 shared handles, DMA-BUF) are per-platform v2 work, adopted only if they beat the
  exchange file by more than 5% end-to-end at 4K on named hardware. A slot or surface is
  retained until the encoder acknowledges it; recycling early corrupts frames.
- **Small and big machines are different plans, both stated.** On a small machine (laptop iGPU)
  hardware encoding is the biggest relative win but shares memory bandwidth and thermals with
  compositing: bounded pool bytes, shallow async depth, a low-power entrypoint when offered,
  one helper reused across queue jobs, and sustained (not burst) frame rate as the gate. On a
  big machine, multi-session or segmented parallel encoding and deeper lookahead are negotiated
  modes with a stated quality cost at segment boundaries, off until measured; encoding on a
  different GPU than the one compositing is a measured choice, never an accidental cross-GPU
  copy. Which GPU Auto picks is still open (below); the render log always says which ran.
- **Quality is labelled from measurements, not assumed.** Hardware presets are compared against
  the built-in encoders on the demo scenes at matched size (PSNR reported) before any preset is
  offered as equivalent; a preset that needs the built-in encoder for quality says so
  (`quality_policy`) instead of quietly running slower or worse.

## Decoding (phase 2)

`decode.open`, `decode.sample` and the picture replies are reserved for phase 2 and will be
specified with it. They must cover rebuilding the decoder's state after a failure (reference
frames, presentation order, timestamps, seeks, flushes and colour information), as RFC-0031 D6
requires.

## Not decided here

- How Auto chooses between two GPUs that both offer a codec.
- Who builds, signs and releases the helper, and where its code lives.
- Zero-copy transfer from GPU textures and codecs other than H.264 and HEVC.

[rfc-0031]: https://github.com/storytold/craft-contrib/blob/main/rfcs/0031-hardware-video-helper.md

### VideoToolbox property observations

The Mac helper supplies `vt_settings_v1` at open and flush. The two observations
come from the live session at those respective boundaries. Setting any required
property unsuccessfully refuses open with the property names and setter status
codes. Consequently a row containing `requested` on an opened session implies
that its setter returned zero. The row's `status` is the separate property read
status. The existing `vt_rate_v1` still describes the requested configuration.

Each entry in `properties` has a state. A requested value is `confirmed`,
`differs` or `unreadable`. The latter two names also appear in `unconfirmed`.
A driver choice without a request is `not_set` if observed and `unavailable`
otherwise. A missing observation, an unsupported representation or a failed
read cannot confirm a setting. Scalar observations preserve the returned value.
For the one-second byte limit the helper compares the entire array, reporting
the requested pair only on equality. It never traverses unknown driver arrays.

Retain both receipts with calibration material. Reject a point with an
unconfirmed required control or a changed control at drain. This observation
does not establish decoded quality, per-picture QP, byte usage or a faster
export. No new default, reordering mode or calibration point is enabled here.

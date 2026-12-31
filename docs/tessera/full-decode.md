# Isolated movie decode

Hypothesis (unmeasured). On Linux, Windows or macOS, an explicitly supplied hardware decoder can amortize device startup over several adjacent frames. Downloading NV12 or P010 directly into the media reader's ordinary packed Y, U and V planes avoids a separate RGB round trip. Device download, process pipes and chroma separation still cost copies.

Counterexample. A reordered or edited movie can produce the expected byte count while assigning the wrong frame at a seek. A helper can also exit unsuccessfully after writing the requested picture. Use the existing index, start a new independent fragment at an IDR, check every returned timestamp and frame, drain to EOF and require successful exit before publishing anything. Keep the software cursor independent.

Limits. Admit only bounded, progressive, constant-rate MP4 video with one unambiguous sample description, explicit limited BT.709 colour and matching 4:2:0 depth. Refuse ambiguous timing, unsupported layouts, draft work and unconfigured systems. An operator must supply and trust the executable and drivers. Process isolation is not an OS sandbox. No decoder binary is bundled.

Later kill test. Compare every Y, U and V code, presentation time, aspect, colour and seek result with fresh software reads for sequential, alternating, backwards and final-frame requests. Inject a missing device, wrong depth, altered time base, short/extra output, late nonzero exit, cancellation and stalled pipes. Reject stale output, surviving workers, suppressed software errors or unbounded memory. Measure wall time, host plus child RSS and device memory separately before making a performance claim.

## Operator contract

On Linux set `EFFECTCRAFT_HW_DECODE=vaapi` and `EFFECTCRAFT_HW_RENDER_NODE=/dev/dri/renderD128` (choose the actual node), or `EFFECTCRAFT_HW_DECODE=cuda` (device 0). Both require `EFFECTCRAFT_HW_FFMPEG` pointing to an absolute, trusted, executable native Linux file named `ffmpeg`. Keep the executable, dependencies and installation directories protected from modification. The process uses an open descriptor, an empty environment apart from the C locale, a fixed command and three private pipes. No source path, project argument, inherited loader settings or audio track goes to the decoder.

On macOS set `EFFECTCRAFT_HW_DECODE=videotoolbox` and point `EFFECTCRAFT_HW_FFMPEG` directly at a trusted, absolute, regular Mach-O or universal executable named `ffmpeg`. Resolve installation symlinks first. Set-ID and group- or world-writable binaries are refused. macOS launches by path. Rechecking the file identity against an open descriptor before each launch detects replacements between batches but cannot prevent a race during launch or in-place changes. Protect the whole installation. The environment, fixed arguments and pipe isolation follow the Linux policy. These process settings affect full-resolution movie reads throughout the application. Leave them unset for software. The encoder helper is configured independently.

The reader accepts avc1 Baseline, Main or High at 8 bits and hvc1 Main at 8 bits or Main10 at 10 bits. It requires a single parameter-set chain, four-byte NAL lengths, one slice per picture, IDR start, no in-band updates or SEI, square pixels, identity orientation, no edits, no reordered samples, constant positive duration and zero time origin. Unsupported sources use the existing reader. Internal fragments use one ordinal per frame at a fixed clock. Matching framecrc time base, ordinal, duration, size, aspect and checksum bind that ordinal to raw output. The source index supplies the actual ticks. A hardware surface is required by the download filter with automatic conversion disabled. This is a backend request, not independent evidence of a particular physical device or driver.

One process at a time, normally at most 120 samples, 16 MiB of compressed samples, 384 MiB of total raw pipe output, 64 KiB of receipts and a 12-second process deadline. Each picture is even and at most 4096 × 2160. The initial window holds up to 16 requested and following pictures within 64 MiB and the remaining ordinary GOP cache allowance. The first uncached request outside a batch starts again from its own sync sample. A busy device, over-budget seek or unsupported packet goes to software. A failed process disables the route for the opened source. Cancellation discards the batch. The process limit and single-allocation cap do not bound total driver or child RSS. Use OS resource controls for that. The executable must not fork descendants.

The media cache holds tightly packed CPU YUV planes. There is no external GPU surface import or device-resident handoff. Hardware output, speed and parity are unmeasured. A hardware decoder may conceal corrupt slices differently despite strict error handling. This path is opt-in. Pictures made from it
stay in memory for the session and are never written to the disk caches, whose keys do not name
the decoder.

Regression inputs are original inline NV12, P010 and length-prefixed header examples plus the existing in-memory H.264 movie generator in the media crate. No third-party samples or executables were added.

## Mac surface residency experiment

The reader requests [VideoToolbox hardware frames](https://mediacoding.dev/library/the-complete-guide-to-hardware-acceleration-in-ffmpeg) with `-hwaccel videotoolbox -hwaccel_output_format videotoolbox_vld`. One private fragment can contain several closed IDRs. Every sync flag must still agree with the access unit. The [trim filter](https://ffmpeg.org/ffmpeg-filters.html#trim) counts pictures before `hwdownload`. For a request at ordinal 59 within the fragment, the first 59 frames establish decoder references without crossing the raw pipe. The first returned receipt must still say 59. The host checks every downloaded picture and the final exit status. Synchronous VAAPI also trims before download. CUDA and D3D11VA keep full-preroll verification by default. Set `EFFECTCRAFT_HW_TRIM_PREROLL=1` before opening the source for a synchronous trial on either backend. Leave prefetch off to isolate the change. The trial keeps compressed input from the preceding sync sample, stops at the next IDR and checks the original ordinals on the downloaded suffix. Prefetch already trims preroll and takes precedence. The switch has no effect on VAAPI or VideoToolbox.

Residency ends at the download filter. NV12 luma goes straight to its final plane. One reusable 64 KiB block stages interleaved chroma and P010 words as the host checksums and unpacks them. No Core Video handle leaves the process. A cache hit needs no child. When every picture of a multi-picture window was requested and the next request immediately follows it, the Mac reader can grow to 64 pictures or 256 MiB, subject to the same source cache, sample and input limits. Other misses start small again. Each miss that starts a process pays startup and decodes again from an IDR.

The debug `hardware raw pipe` line tracks actual host reads on every returning reader, including interrupted, malformed and abandoned predictions. Compare `planned_bytes` with `read_bytes`. Raw completion precedes receipt validation. The reader can stop before consuming all producer output. `read_us` includes blocking, and `outside_read_us` includes allocation, checksum and plane conversion. Neither isolates hardware transfer cost. These timings overlap other work. Use separate device tracing to measure copy cost and disable debug timing for whole-export benchmarks.

Cache publication logs give input frame count, preroll removed before download, verified raw bytes, cached frames and elapsed microseconds on the demand path through cache insertion, including the remaining wait for prefetched results. Clearing a window logs its distinct frame use. These counters omit failed batches and work on unused predictions. Use whole-export wall for the decision. A successful receipt alone cannot prove physical acceleration or pixel parity.

### Native VideoToolbox decoder

**Source only: never compiled, run or timed.** `EFFECTCRAFT_HW_DECODE=videotoolbox-native` replaces ffmpeg on macOS with this repository's own helper, `helpers/videotoolbox/src/bin/effectcraft-decoder-videotoolbox`. Build it on a Mac with `cargo build --release` in `helpers/videotoolbox`, then point `EFFECTCRAFT_HW_VT_DECODER` at the absolute path of the resulting executable of that name. The file checks, empty environment, single process, 12-second deadline, admission rules, window sizes and software fallback are those of the ffmpeg route. EffectCraft does not build, ship or look for the helper.

What differs from the ffmpeg route:

- The compressed run goes over stdin as a small private header, the parameter sets and the length-prefixed pictures. There is no container to write or parse. `hardware/native.rs` writes it and `wire.rs` reads it. Both test the same example bytes.
- A native demand miss 120 through 511 pictures past an IDR can decode up to 512 compressed samples from that IDR, stopping before the next one. Only the final contiguous window of up to 16 pictures crosses the pipe. An adjacent backward request ends that window at the target. The compressed-byte limit, 64 MiB initial cache ceiling, process deadline and four in-flight submissions still apply. Rebuild the decoder alongside the host. An older helper rejects an extended run and the host falls back to software. Reordered footage remains excluded. Extended seeks are unmeasured.
- The session requires a hardware decoder and reads `UsingHardwareAcceleratedVideoDecoder` back after opening and again after the last picture. Without both confirmations there is no receipt. The host requires that first receipt line here and refuses it from ffmpeg. This is VideoToolbox's own statement, not a device trace.
- Every picture is matched to its ordinal, including preroll. A dropped, interrupted, failed, missing or repeated picture fails the run. Preroll pictures are checked but not copied.
- Up to four pictures are submitted and not yet written out, so decoding overlaps the copy to the pipe.

It still costs a process start for every batch, a copy out of the pixel buffer, a pipe and the host's unpacking. It does not hand a surface to the GPU.

**Long GOP scan hypothesis (unmeasured).** After every picture of a multi-picture window has been used in order, an adjacent request in the same direction can use the ordinary 256 MiB sequential allowance. Keep the helper's 16-picture limit for extended runs. First reads, turns, jumps and incomplete scans keep the 64 MiB allowance. A reverse run still ends at the request.

For a cold 3840 × 2160 Main10 scan from picture 120 through 151 with IDRs at 0 and 152, assume enough cache and compressed input budget. The initial window fits two pictures and a sequential one fits ten. The old plan submits 122, 124, …, 152 pictures across 16 launches (2,192 inputs). The new plan submits 122, 132, 142 and 152 across four launches (548 inputs). Both download 32 pictures. These counts describe planned work. Elapsed time remains unmeasured.

**Disproof.** Compare against #192 on long forward and reverse footage scans, including 4K NV12 and P010. Short GOPs and small pictures already fitting 16 outputs have little to gain. Stop or turn immediately after growth to expose wasted copies and peak memory. Include demo, title, cards, moving and heavy exports to count time outside decode, plus alpha and odd sizes to exercise software fallback. Reject below 1.10× whole-export speedup, if copies erase savings, or on any seek, colour, cancellation or budget regression.

Kill it on any Y, U, V, time or order difference from software, a receipt without confirmed hardware, a surviving process, or less than 1.10× whole export against software on the corpus above. If ffmpeg is at least as fast, the only reason to keep it is the hardware confirmation.

#### Builder prompt for what is left

> Work on a Mac from the branch that adds `videotoolbox-native`. Hunt as if a 10× is still hiding. None has been found, and nothing here has been measured. Do the steps in order and stop at a failed one.
>
> 1. **Compile and test.** In `helpers/videotoolbox`: `cargo clippy --all-targets` and `cargo test`. In the workspace: `cargo clippy -p effectcraft-media --all-targets` and `cargo test -p effectcraft-media`. The code was written without a compiler, so expect errors. Fix them without weakening a check.
> 2. **Parity.** Compare every Y, U and V code, time and order with software for AVC Baseline, Main and High, HEVC Main and Main10, 720p to UHD, sizes that are not a multiple of 16, forward, reverse, scattered and last-frame reads. Kill a helper mid-run, truncate its input and cancel a request. No process may survive and software must take over.
> 3. **Time.** Alternate software, ffmpeg and native on whole exports over all scene types, including those without footage. Report the geometric mean, the worst regression and the share of eligible footage. Split a batch into process start, session creation, decode, copy, pipe and unpack.
> 4. **One process for many batches.** Only if start and session creation exceed 1/11 of export wall time. Keep one session per source, flush between batches, and keep one receipt per batch. Kill it if a picture can cross batches or an idle helper outlives its source.
> 5. **Reordered pictures.** `regular()` admits only `pts == dts`, so B-frame footage goes to software. First count how much real footage that excludes. Then send each picture's presentation ordinal, admit closed GOPs only, bound the reorder depth by the stream's own value, and verify order against the source index. Kill it on any wrong frame at a seek.
> 6. **Surface hand-off.** Agree the device and export transport with the GPU lane first; it owns that code. This side can offer an IOSurface-backed pixel buffer kept alive until the consumer releases it. Kill it if copy, pipe and unpack in step 3 total less than 1/11 of wall time.
> 7. **Packaging and discovery.** Only after steps 2 and 3 pass, as a separate change.

### Repeated decode from the same IDR

For a synchronous VAAPI trial set `EFFECTCRAFT_HW_SEQUENTIAL_GOP=1`.
For CUDA or D3D11VA also set `EFFECTCRAFT_HW_TRIM_PREROLL=1` in both
arms. Leave prefetch off. Compare with the same source and trim settings
without the sequential switch. Mac and prefetch policies are unchanged.

After consuming a dense multi-picture window in order, the next adjacent
request inside that GOP may keep up to 64 frames or 256 MiB within the
source budget. The decoder still starts at the preceding sync sample and
stops before the next one. Jumps, a held offset and incomplete windows do
not earn growth. A turn after growth can waste the extra download.

**Model only.** One 60-picture closed GOP, one layer, one request per
output in source order, 3840×2160, ample cache room and compressed input
within the fragment limit. NV12 fits five pictures at 64 MiB and 21 at
256 MiB. Replaying the prefix on each miss costs 390 input pictures with
fixed windows and 138 with growth. P010 fits two and ten respectively,
giving 930 versus 222. The counts include each requested picture. Both
arms download 60 pictures. These counts predict neither device time nor
whole-export speed.

For a single isolated export, compare the delta in `gop_stats().decoded`
with output frames and check the debug `hardware fragment verified` lines.
The hardware contribution counts the entire verified input fragment once
at completion, including preroll and ready predictions later discarded.
It excludes failed or interrupted fragments. Process-wide counters can
include concurrent work and late completions. Separate layers, retiming,
cache reuse and software fallback when interpreting a ratio. Drop the
trial where the baseline is already near one input per output, where
memory pressure outweighs saved work, or where whole-export time fails
to improve. Verify identical decoded planes and times before comparison.

### Decision on real hardware, still pending

Compare fresh software and opt-in runs on the same Mac, alternating order with identical source, export settings, cache state, concurrency and encoder. Include startup, fallbacks and final drain. Use several paired runs per cell. Report the ratio of summed per-cell median cold software times to summed candidate times, each cell's ratio, and the eligible fraction. Include fallback jobs in the overall number. Report warm runs separately.

| Axis | Required contrasts |
| --- | --- |
| Footage | AVC Baseline, Main and High, HEVC Main and Main10, 720p through UHD, 24 through 60 fps including fractional rates, short and long GOPs, all-IDR and short tails |
| Pictures | Flat fills, moving type, fine texture, noise, fast motion and cuts, near-black gradients and saturated chroma |
| Access | Forward, repeated holds, strides, reverse, final sample, cuts across sync points, two time offsets on one movie, multiple sources contending for the process |
| Export | Decode-heavy full-size opaque movie, scaled draft, masks, grading, blur and multiple layers, CPU and hardware encoders held fixed within each pair |
| Refusals | Edits, B frames, VFR, SEI, rotation, non-square pixels, full range, HDR, unsupported chroma, malformed samples, exhausted cache and missing device |

Compare every code, PTS, colour tag, aspect and ordered rendered frame with software. Exercise cancellation during each pipe, truncated and extra output, timestamps rebased to zero, bad P010 padding, late process failure and executable replacement. Track process count, bytes per requested frame, host and child RSS, device memory and cache use. Verify that no hardware-derived frame is persisted to disk.

**Kill below 1.10× or when copies consume the decode saving.** Use a matched device trace ending before download to estimate the exposed cost of download, IPC, verification and unpack. Subtract only non-overlapped wall time. At UHD a retained frame alone is 12,441,600 NV12 or 24,883,200 P010 wire bytes. At 60 unique frames/s that is about 0.75 or 1.49 GB/s before extra copies and unused prefetch. If less than 1/11 of baseline wall is removable, even free decode misses the threshold. Reject any parity, fallback or resource failure regardless of time. These are byte counts and rejection criteria, with no Mac measurement yet.

## Synchronous Linux VAAPI seeks

With `EFFECTCRAFT_HW_DECODE=vaapi` and prefetch off, decode from the previous IDR but
download only the requested frame and its bounded suffix within the same GOP.
The 384 MiB pipe limit counts the suffix. The input byte and picture limits still
count every compressed picture from the IDR. No speculative worker is started.
The original fragment ordinals must survive trimming and every downloaded picture
must match its receipt. If the driver or helper rejects the graph, the reader
uses its independent software cursor.

When two layers repeatedly hold distant pictures from the same source, a
jump can keep the last requested picture from a single-position window.
This uses one slot within the same 16-picture, 64 MiB limit. It can shorten
the new forward suffix by one picture. The retained picture owns only
verified host planes and its original timestamp. Another request for it
can return the same allocation without reopening the decoder. A one-slot
budget, adjacent scan or new window that already includes the old position
needs no separate hold. A third distant position can still cause churn.
Compare alternating holds with ordinary forward reads and random jumps
before attributing a wall-time improvement to fewer helper starts.

A single step backward keeps the usual forward suffix for a quick return.
After two successive steps backward, the next miss on that scan retains the
requested picture and as many earlier pictures as fit back to its IDR. The
decoder still works forward. Each verified picture gets its original timestamp
before the request selects the last one. The limit remains 16 pictures, 64 MiB
and the available source slots and bytes. Holds keep the direction unchanged.
A jump, forward step or cache clear resets the reverse sequence.

Two equal backward steps of 2–16 source pictures also establish a reverse
scan. The synchronous VAAPI reader decodes every reference from the IDR
through the requested picture. It trims the prefix and uses the
[select filter](https://ffmpeg.org/ffmpeg-filters.html#select_002c-aselect)
before download to keep only pictures at that spacing. For example, after
requests 31, 28 and 25 in a GOP starting at 16, the last request downloads
16, 19, 22 and 25 in ascending order. The receipt must carry fragment times
0, 3, 6 and 9. A later request for 24 misses this window. A hold keeps the
current spacing. A turn or changed step must establish its own cadence.
The same byte and slot limits apply to the selected pictures. Compressed
input limits still apply to the entire prefix. Pooled prefetch is separate.

With 16 available slots and one 120-picture GOP, requesting every other
picture from 119 down to 1 plans six launches and 62 downloads instead of
60 launches and 896 downloads. These are modeled counts. Compare cold
and warm wall time through drain, especially at UHD where only two P010
pictures fit. A one-slot cache or all-IDR input cannot amortize launches
this way. Verify that the driver accepts selection on hardware surfaces,
and that missing or renumbered pictures cause a refusal.

For a scan of consecutive IDRs, the reader can group independent pictures after
the previous window was fully used and the next request is adjacent. A group
stops at the first non-sync sample, 16 pictures, 16 MiB of compressed input,
64 MiB of visible planes or the remaining source budget, whichever comes first.
Every picture still has to pass the IDR check. Reverse scans decode the group
in ascending order and serve the last picture first. A jump or an unused tail
restores the ordinary single-GOP policy. With room for 16 pictures per group,
a 64-picture all-IDR scan plans five launches in either direction, including
the first isolated request. This reduces startup work only. All 64 pictures
still cross the pipe. A direction change can waste a downloaded tail.

For a one-slot 1080p NV12 seek to the last frame of a 60-picture GOP, the planned
pipe payload falls from 186,624,000 bytes to 3,110,400 bytes. A seek directly to
an IDR saves nothing. These are byte counts only. Measure cold seek wall time,
fallback, output parity and the cost of decoding the full prefix separately.

## Windows and Linux source prefetch

Windows accepts `EFFECTCRAFT_HW_DECODE=d3d11va` and an absolute drive path in `EFFECTCRAFT_HW_FFMPEG` to a trusted regular `ffmpeg.exe`. The reader checks the PE signature, rejects a reparse point at the executable, and opens it without write or delete sharing. Protect the installation tree, DLLs and system directory throughout use. The child runs in the installation directory with the C locale and SystemRoot. It requests D3D11 surfaces. Software is still the default on every platform.

Set `EFFECTCRAFT_HW_PREFETCH=1` before opening a source to opt into lookahead with D3D11VA, CUDA or VAAPI. Leave it unset for the synchronous control. On VideoToolbox this switch enables the verified seek pool described below. Mac forward reads stay synchronous and keep their larger sequential window. The opt-in also permits crossing validated IDRs and enables device-side preroll trimming on CUDA and D3D11VA. VAAPI trims even on synchronous reads. An unsupported helper option or failed device read falls back to the independent software cursor. Device-specific concealment can change decoded bytes on damaged input. Hardware results remain session-only.

- A demand miss starts small. Requesting the first three quarters of a multi-picture window in forward order earns one future window. Repeating the current picture does not advance the count. Skipping or going backwards disarms forward prediction. Preparing and validating compressed input still takes place on the caller.
- The worker can overlap process startup, decode, download, checksum and unpack with remaining frame use. The next window holds at most 64 pictures or 128 MiB. Both windows together fit 256 MiB and the source's remaining GOP slots and bytes. The complete window must still fit on the first uncached request. When adjacent forward requests arrive out of order, the second picture of a dense prediction can arrive first. The reader waits for verification of the whole batch, keeps the first picture for the late request and disables further prediction from this window. Larger jumps discard the prediction. Reverse reads still require the exact tail. The worker transfers owned planes only after successful exit and complete verification. It never publishes into the software cache.
- The helper owns the native pool for one fragment. The request for extra hardware frames is capped by the number of following pictures, four slots and 48 MiB of visible NV12/P010 payload. This excludes decoder reference frames, pitch, alignment and driver overhead. There is no cross-process native handle or pool shared across launches. The single process permit covers speculative workers, all pipes and reaping. Cancellation and source drop signal the worker without joining a potentially blocked driver.
- Measure whole-export wall including unused windows, fragment preparation, cancellation and software fallback. Compare prefetched demand wait against the synchronous control. Count raw bytes on **all** helper runs, including abandoned work, with an external trace. Cache publication logs alone undercount speculative traffic. At UHD a 59-frame preroll avoids about 734 MB of NV12 or 1.47 GB of P010 downloads compared with sending every picture. With full preroll the 384 MiB pipe cap sends that long seek to software.

Run the paired corpus above on each backend. Include no-footage demo, title, cards and moving graphics as negative controls, effects-heavy renders as a separate regime, and alpha, draft and odd-sized sources as refusal cases. Reject a leak, stale frame, plane mismatch or transfer cost that consumes the saving. Keep the experiment opt-in until hardware parity and a cold decode-bound win of at least 1.10× are measured.

### Alternating offsets and reverse reads

With `EFFECTCRAFT_HW_PREFETCH=1`, VideoToolbox, D3D11VA, CUDA and VAAPI permit up to four positions on one movie to reuse verified host pictures. A jump can retain three earlier windows. The incoming window gets first claim on the available source slots, byte allowance and 256 MiB combined limit. Each older window must fit in the remaining space. Switching windows disarms prediction. The reader skips prediction if the first expected picture is already cached. Starting a prediction releases parked windows first. An exhausted run can advance while the other offset stays cached. The pool holds CPU planes only. An outstanding consumer can finish using a frame after eviction, independently of the helper's lifetime.

On D3D11VA, CUDA and VAAPI, set `EFFECTCRAFT_HW_KEEP_REVISITS=1` alongside `EFFECTCRAFT_HW_PREFETCH=1` before opening the source to protect recent returns. Forward lookahead skips a launch if a parked window contains a used picture revisited within the last 16 distinct requests. Holding one picture does not qualify. Look for `hardware lookahead skipped for a repeated seek` in debug logs. A continued scan can lose overlap. Demand reads still evict under pressure. Compare with prefetch alone on short loops and uninterrupted scans.

When all four positions have served only their first picture, another isolated seek downloads just the requested picture. This saves wire traffic on scattered reads. It still needs a fresh helper and the preceding IDR. A step to the following picture restores normal read-ahead, so the start of a new forward scan can pay one extra launch.

A request immediately before the active window first keeps up to 16 pictures or 64 MiB of the required decode ending at that request. After a whole reverse window is consumed in descending order, the next adjacent backstep can keep up to 64 pictures or 256 MiB. Earlier complete groups are included only if their IDRs, pictures and compressed bytes fit. The helper still decodes in forward order and must verify the entire batch. The caller selects the requested tail picture, with its original timestamp. Forward jumps, skips and alternating offsets cannot earn this larger reverse window.

Measure alternating offsets and sustained reverse scans separately. Include all-IDR, long GOP, two through five offsets, a single cache slot, and a reversal immediately after the window grows. Four positions can avoid repeated launches. Five positions can still cause repeated misses. A direction change may waste most of a large download. Count abandoned work and peak host memory alongside wall time. No hardware throughput or parity claim follows from fewer planned launches.

### Reverse retiming

With the seek pool enabled, two consecutive equal backward steps of two to four source pictures also qualify for a larger reverse window. Repeated holds count once. The reader still decodes and verifies every intervening picture in forward order, including pictures the retime skips. It returns the requested ordinal with the source timestamp. A different step resets this prediction. The adjacent reverse policy still applies independently. Larger skips and windows too small to reach the following step get no stride-based expansion.

Compare a reversed 60 fps source sampled at 30 fps with an irregular scrub and a sudden turn after the third demand. A long steady run can amortize setup and preroll. A false prediction can waste most of a 256 MiB download. Count all transferred pictures and helper starts in addition to whole-export wall.

### Scrub eviction

The pool remembers the last 16 distinct requested source ordinals. On a revisit, the old position in this list counts distinct other pictures requested since the last visit. A hold leaves the list alone. A window can earn preference from a picture actually served from that window. Its score is the smaller of its pictures' scores, where each score is the larger of the previous reuse distance and the number of distinct pictures seen since. Old scores disappear as requests leave the history.

Only one parked window gets preference on a demand miss. Among windows that fit, the shortest score wins, with recent use breaking ties. Remaining positions follow recency. This can keep a repeatedly revisited frame through a few one-off seeks. A large preferred window can displace multiple smaller runs. A forward prediction still takes priority. The history contains only ordinals and distances and drops with the route on fallback or cancellation.

### Overlapping reverse reads

An uninterrupted descending run on Linux or Windows can start one earlier batch after consuming three quarters of a reverse window of at least four pictures. The worker needs room for the complete next demand window alongside the active one, within the same 128 MiB speculative and 256 MiB combined limits. A parked position prevents reverse prediction. If overlap would require a smaller batch, the next request remains synchronous.

A hold preserves the prediction. A turn or skip within the active window retires it. At a miss, only the exact last ordinal of the predicted batch can consume the result. The helper still emits increasing ordinals, and the host verifies them all before returning the tail. Measure cold reverse scans separately from repeated changes of direction, which can pay for a prediction without using it. Mac scheduling remains synchronous.

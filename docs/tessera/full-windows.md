# Windows hardware adapter

The hypothesis is that the same native hardware bridge can serve NVENC, AMF and
QSV on Windows when a trusted executable supports their hardware encoders.
The Windows route uses these APIs directly through the operator's executable.
For Media Foundation, use the separate live probe below. Hardware performance is unmeasured.

A software-capable QSV session or a driver silently choosing another depth
would make a successful process launch insufficient. Require a hardware QSV
device backed by D3D11, disable implicit conversion, and use the existing live
picture and forced IDR probe, SPS and packet validation. A process failure
after submission ends staging. Require a local, absolute executable path and
keep its read handle open without write or delete sharing until the process
has started. The operator must trust the installation directory, its parents,
dependencies and drivers. An executable header is not an authenticity check.

Use an absolute path to hwencode-provider.exe in the video helper setting.
Set EFFECTCRAFT_HW_FFMPEG to the absolute path of a trusted ffmpeg.exe and
EFFECTCRAFT_HW_PROVIDER to nvenc, amf or qsv. EFFECTCRAFT_HW_RATE accepts vbr
or cbr. The Linux DRM device selection does not apply. No binaries are bundled.
The provider still copies through file and pipes.

Later reject if Windows returns a software session, wrong header, broken
seek, stale exchange bytes, incomplete drain, leaked worker, failure to
preserve an old destination, or lower quality at matched size. Cover all
three encoders and profiles, including cancellation during backpressure,
unsupported hardware, and paths containing spaces. No build or execution.


## D3D11 and Media Foundation live probe

For a Windows CLI render, set `EFFECTCRAFT_HW_FFMPEG` to a trusted absolute
drive path to `ffmpeg.exe`. Supply `--video-helper "mf-probe=C:\Tools\hwencode-provider.exe"`.
The host binds the child to `mf`. Use `EFFECTCRAFT_HW_RATE=vbr` (default,
peak constrained) or `cbr`. Leave B pictures disabled for this selector. For eligible source
footage, `EFFECTCRAFT_HW_DECODE=d3d11va` independently enables the existing
[download path](full-decode.md). The encoder checks the decoder even when
footage decoding is off. No executable is shipped or looked up on PATH.

The installation needs [hardware MF encoding](https://ffmpeg.org/ffmpeg-codecs.html#MediaFoundation)
with D3D11 input, D3D11VA decode, hwupload, hwdownload, rawvideo, tee,
framecrc and the selected Annex B format. Accept only H.264 High or HEVC Main,
8-bit 4:2:0 limited Rec. 709, even 128×128 through 4096×2160 and explicit
bitrate. The slot accepts planar data or tight NV12. The helper uploads NV12
to a D3D11 device and requires hardware encoding. Old builds, drivers without
forced IDRs, multi-slice streams and configurations outside these limits
can decline. There is no software MF retry or automatic precision reduction.

Before returning a successful open, the provider passes the retained encoder’s
first three checked Annex B packets to a second process. It requires D3D11
surfaces at download, disables automatic conversion, and verifies three distinct
NV12 pictures through EOF, including the forced IDR. Sampled mean absolute
error may be at most 12 codes separately for Y, U and V on each picture.
A successful exit is required inside the same 15-second open budget. The
host requires the matching `d3d11va_verified_frames` count and zero reorder.
This is helper evidence. Physical execution and rate-control settings lack
independent confirmation. No movie picture goes to the probe decoder.

The 11-picture preroll, second process and transfers make short clips a
poor candidate. Compare long software-bound exports to the best available
vendor path at matched quality and bytes, including startup and drain. No
zero-copy path connects footage to the compositor or the encoder.

### H.264 B-picture trial

Use `--video-helper "mf-b1-probe=C:\Tools\hwencode-provider.exe"` to
request one B picture between anchors. Leave `EFFECTCRAFT_HW_BFRAMES`
unset so that a following `mf-probe` can try zero B pictures if open fails.
This selector requires VBR, H.264 High, 8-bit NV12 and a key interval of at
least three. It uses the full-size probe. HEVC, compact and held sessions
retain their zero-B policy.

The [Microsoft H.264 encoder](https://learn.microsoft.com/en-us/windows/win32/medfound/h-264-video-encoder)
describes a maximum B-picture count. An installed wrapper or hardware
encoder may ignore the request. The retained encoder must first return
IDR, P, B, IDR in decode order, with display indices 0, 2, 1, 3 and decode
indices −1, 0, 1, 2. Four ramp markers must then emerge from D3D11VA in
display order through EOF. The host requires `mf_b_pts` equal to 1, four
checked packets, four verified pictures, a one-frame decode lead, eight
frames of allowed delay and twelve preroll inputs. A matching helper also
returns all four length-prefixed samples (512 KiB total maximum). The host
checks the signed clock and parses each slice against the negotiated AVC
configuration. The host rejects a scalar B claim alone. The movie starts with a
new IDR at index twelve. Its GOPs may still contain only I and P pictures.

### Rate and movie observations

Each MF receipt must agree with the child’s requested VBR or CBR mode,
average rate, peak and buffer. This process bridge cannot inspect native
[codec properties](https://learn.microsoft.com/en-us/windows/win32/api/strmif/nf-strmif-icodecapi-getvalue).
The receipt keeps driver readback unverified.

On a successful hardware API drain, the host reports the largest video
sample bitrate across complete sliding windows in decode order. Each window
contains the frame rate rounded up to a whole number of samples, up to
240. The calculation uses the exact duration at the rational frame rate.
Shorter clips have only the whole-movie average. These figures exclude
audio, container overhead, configuration and probe packets. They cannot
establish buffer compliance or a driver’s chosen rate mode.

The one-B trial checks each movie slice against its presentation offset
and counts actual B pictures. For other jobs with a decode lead the host
counts movie samples whose position
differs between decode and presentation order. An exchanged P/B pair moves
two samples. A constant timestamp offset alone moves none.

### Moving artwork over a stable picture

With matching host and provider versions, `mf-probe` and `mf-compact-probe`
can update a retained NV12 picture in the helper. This requires both the
repeatable surface capability and a `surface_patch_v1` receipt on a verified
low-delay open. Set `EFFECTCRAFT_RETAIN_SURFACE=0` to disable this optimization.
The finite hold and B-picture trials keep their own input contracts.

Only consecutive, owned surfaces with identical layouts qualify. The host
compares all bytes in 4 KiB blocks and sends at most 128 changed spans
covering at most a quarter of the picture. An unchanged picture uses a repeat.
Dense changes, a missing baseline, or an unavailable retention budget use the
ordinary upload. The helper reconstructs against the previous submitted
picture, never against old contents of an exchange slot. Every movie tick
still writes a complete picture to the codec pipe. Reduced exchange traffic
does not establish a wall-time gain.

### Smaller startup transfer experiment

Use `mf-compact-probe` in place of `mf-probe` to test an installation with
the [loop filter](https://ffmpeg.org/ffmpeg-filters.html#loop) on D3D11 surfaces
and `scale_d3d11`. This requires a matching helper. The full probe remains
available separately.

The encoder takes the same three markers, then one black surface. The filter
repeats that surface seven more times. Only its input write earns the extra
packet credits. Movie frame zero still requires an IDR at stream index 11.
Every movie frame still needs its own submit, timestamp and validated packet.

The probe decoder scales each uniform marker to a quarter of each dimension,
rounded up to even, before download. It checks every downloaded code with the
same per-plane mean error limit. The host checks the helper's four-input
receipt and reduced dimensions against the original request. Downscaling may
hide local defects. Neither marker probe assesses movie quality.

For 3840×2160 NV12 this models 52,099,200 raw bytes across the two startup
pipes instead of 174,182,400. The readback portion alone falls by a factor
of 16. The model excludes all other traffic, startup latency and GPU work.
No speed measurement. Compare first-frame delay and wall through drain,
check every decoded frame and seek, and discard the experiment if driver
compatibility, colour, ordering or end-to-end performance suffers.

### One raw movie picture for a static clip

Select `--video-helper "mf-hold-probe=C:\Tools\hwencode-provider.exe"` on
Windows to try reducing movie input traffic. Put the ordinary compact or full
probe next in the helper list for other clips. Use a matching host and helper.
This trial requires the compact probe above and
[tpad](https://ffmpeg.org/ffmpeg-filters.html#tpad) with D3D11 surfaces.
Support on real Windows installations and end-to-end performance are unmeasured.

The host checks all 2–600 progressive samples within the startup budget. It
requires strict footage handling, a settled CPU compositor, no individual
frame timing log and one known picture key across the entire span. A moving
layer, an uncertain key or an undecided compositor can decline before launch.
The restrictions on depth, colour and bitrate above still apply. An accepted
session echoes the requested count in `mf_compact.hold_frames`.

The helper sends one movie picture after the four probe inputs, then closes
the raw pipe. The filter clones the final uploaded surface a finite number
of times. The host still submits every display frame. Fresh planar or surface
inputs must match the first packed NV12 picture byte for byte. Packed surface
comparisons use blocks of up to 64 KiB. Fresh planar input needs one extra
reusable picture and chroma storage.
When the helper negotiates surface repeats, this trial automatically skips
exchange writes for consecutive references to the same immutable surface.
Fresh CPU surfaces also qualify if the preceding allocation remains live
and the layout and all bytes match. The host keeps only a weak reference.
An expired reference or a new mapped lease requires the ordinary upload.
Set `EFFECTCRAFT_RETAIN_SURFACE=0` to disable the comparison and repeat
path for this trial. Other selectors keep their existing retention policy.
Any mismatch after submission ends the export. Packet delivery stays bounded
by actual submissions and keeps the existing IDR, timestamp and drain checks.

For a static 120-frame UHD clip this models 1,492,992,000 → 12,441,600 raw
movie bytes into the encoder. If all 119 repeats qualify, the same
reduction applies separately to movie exchange writes and reads compared
with a run that uploads every frame. Identical allocations already retained
with `EFFECTCRAFT_RETAIN_SURFACE=1` gain no further reduction. Both arms
still pay the compact startup cost. The model excludes frame comparisons,
driver copies, encoding and muxing. Compare cold elapsed time against `mf-compact-probe` with the
same renderer and retention settings. Check colour, frame count, duration,
audio sync and seeks across GOP cuts. Reject the trial on stalls, changed
pictures, incomplete drain or worse elapsed time at matched quality.

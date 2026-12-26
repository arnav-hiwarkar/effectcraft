# Installed software encoders • experiment only

## Before implementation

Base `cf5ad2510`. Reviewed the fork's AV1 challenge, receipt and transport
lane notes, transport `e3645a92c` and CLI evidence work `0ce86da3c`.

**Hypothesis.** A native Rust adapter can feed an explicitly installed
encoder tight planar input over a pipe and return one provisional packet
at a time. Separate input and output progress, byte and picture bounds and
a terminal drain receipt should let the host measure each provider without
changing export defaults. Restrict the first trial to progressive, opaque,
limited Rec.709 I420 at a requested bitrate.

**Counterexample.** Releasing input after a write does not restore an output
credit. A provider can accept an entire film without emitting a packet,
or fill stdout before consuming another frame. A four-slot exchange can
deadlock on lookahead. A zero exit with missing output, an ignored option
or the wrong loaded library also defeats a naive success receipt. The
experimental AV1 v2 contract needs effective settings, delay and av1C before
input. A CLI declaration cannot supply them. HEVC has no such v2 contract.
The historical six-scene render-only ceiling at fixed render time was
4.71× geometric mean and 1.96× worst. Old fast CPU observations lost quality.

**Kill criteria.** Refuse unsupported input or an unpinned provider. Abort
on stalled progress, cancellation, malformed framing, missing or excess
output, callback failure or bad exit. Discard all staged data on failure.
Stop the 10× hypothesis if a same-head whole-export null run misses it.
Hold promotion until independent syntax, decode, random access, audio,
fault preservation, actual control readback and concurrent process-tree
memory are established. Require G1–G6 and matched full-corpus exports with
at least 3× geometric mean, no scene below 1× and per-scene BD-rate at most
0% over four or more overlapping points per curve, including chroma.
Count no fallback. No new measurements.

## Native host handoff

`helpers/software` is a standalone, standard-library-only Linux Rust
library. The selected CLI is the direct child. No extra proxy, shell,
PATH search, auto-install, provider retry or fallback. Nothing changes
normal export. This base lacks the experimental AV1 v2 transport. Do not
install a raw encoder as its protocol peer or manufacture an Opened reply
from a requested configuration.

Use a private trial host with a path dependency on `helpers/software`
(package `effectcraft-software`). The host supplies SHA-256 from an existing
implementation. Here is a call site for a host already using `sha2` 0.10.
The source returns one owned frame for each requested ordinal, the sink
stages one packet and can refuse it. Both are fallible.

```rust
use effectcraft_software::{DrainReceipt, I420, Install, Packet, Request, encode};
use sha2::{Digest, Sha256};
use std::{io, sync::atomic::AtomicBool};

fn run_trial(
    request: Request,
    install: Install<'_>,
    cancel: &AtomicBool,
    render: impl FnMut(u32) -> io::Result<I420>,
    stage: impl FnMut(Packet) -> io::Result<()>,
) -> io::Result<DrainReceipt> {
    encode(request, install, |file| {
        let mut digest = Sha256::new();
        io::copy(file, &mut digest)?;
        Ok(digest.finalize().into())
    }, cancel, render, stage)
}
```

1. Select exactly one recipe and corresponding `Install` in trusted host
   policy. Supply an absolute, non-symlink regular ELF executable with its
   exact basename and an independently reviewed binary SHA-256 as 32 bytes.
   Require an immutable installation, trusted ancestors and library loader,
   a working Linux procfs and an unprivileged account. No project, asset or
   user-supplied argv. The adapter checks identity around hashing, runs
   through the same open descriptor, clears the environment except for
   `LC_ALL=C`, uses `/` as cwd and discards stderr. This is process isolation
   only. It cannot attest loaded libraries or contain a malicious program.
2. Pass actual width, height, `fps_num`, `fps_den`, known `frames`,
   decimal `target_kbps`, the key frame distance `keyint` and `threads`. The admitted trial range is even 64–4096 by
   64–2160, 1–120 fps with denominator 1–1001, 1–10,000,000 pictures and
   50–100,000 kbps. A particular build can refuse a narrower range.
   Require progressive RGB source converted to limited Rec.709 8-bit I420.
   Reject fields, alpha/matte, HDR, alternate colour, 10/12-bit, alternate
   chroma, quality/CRF/QP, explicit levels and GOP requirements at the host
   boundary. The API has no representation for them. Never downconvert or
   discard a constraint to enter the trial.
3. Take `Frame420::Bits8` before widening in the export path. Move the tight
   Y, U and V vectors into `I420`, with `pts = u64::from(index) *
   u64::from(request.fps_den)`. The adapter checks this zero-based grid and
   each plane length. Source colour semantics remain the host's responsibility.
4. Stage the full stream privately. Require successful drain and independent
   validation before considering publication. Preserve the previous output
   on every error. Keep sample descriptions, DTS, audio, muxing and atomic
   replacement in the host. Disable packet reuse and parallel GOP restarts.
   No WebM, MP4, GUI, automation or command wiring accompanies this trial.

### Required installations and review

| Request provider | Required CLI | Requested controls and output |
| --- | --- | --- |
| `Provider::SvtAv1P10` | `SvtAv1EncApp` | P10, low-delay prediction, zero lookahead, RC 2, kbps, IVF through `/dev/stdout` |
| `Provider::AomAv1Realtime8` | `aomenc` from libaom | Realtime CPU-used 8, single pass, no lag, CBR kbps, IVF |
| `Provider::KvazaarHevcFast` | `kvazaar` with 8-bit coding | Fast, GOP 0, OWF 0, closed GOP, bitrate in bits/s, Annex B with AUD |

No approved provider pins or binaries are included. These are candidate
argument sets. Require the exact installed build to support the selected
arguments and non-seekable pipes. Follow the [codec pin evidence](codec-declarations.md)
procedure separately. Record the helper, CLI and runtime library versions,
digests, compile options and applied settings. A CLI can silently ignore
options. Neither a digest nor successful transport verifies rate control,
colour, depth, quality or speed.

Before distribution review the actual pinned licences and notices for
SVT-AV1 (BSD-3-Clause-Clear approval outstanding), libaom (BSD-2-Clause
and applicable patent terms) and Kvazaar (verify BSD-3-Clause for the
chosen build), plus their linked components. Resolve HEVC and AV1 patent,
signing and packaging requirements separately. No provider is bundled,
linked, downloaded or approved here.

### Bounds, failure and receipt semantics

One input vector set at a time, at most 32 submitted pictures awaiting
packets, a rendezvous output channel and a maximum 16 MiB payload per
packet. The reader can assemble the next packet during the sink callback.
Account separately for vector capacity, up to four bytes of HEVC delimiter
lookahead, host-retained buffers, pipes, thread stacks, codec lookahead and
child RSS. This bounds the adapter's queue, without limiting provider RSS.

A stall waiting for a worker event or final exit fails after 30 seconds.
Cancellation is polled during waits. The synchronous pin, spawn, host
callbacks and OS kill/wait calls are outside the deadline. Require callbacks
to return promptly and the provider to spawn no descendants. Failure drops
channels and kills and waits for a live direct child. A descendant inheriting
a pipe could retain a worker. An I/O error can precede the provider exit
status. A delayed or buffered encoder needing more than the window will
time out. Never retry at different settings.

AV1 requires IVF v0 AV01 with matching dimensions, equivalent time base,
consecutive timestamps from zero and one shown frame per temporal unit.
The parser checks OBU framing, a stable in-band Main sequence header on
keys and the frame header prefix. HEVC keeps start codes and requires AUD,
a first slice per unit, IDR with VPS/SPS/PPS or trailing pictures. The
first picture must be a shown key or IDR. `Packet::picture` reports these
syntax observations. `grid_pts` is the expected ordinal grid in units of
1/fps_num, inferred for HEVC. No POC, DTS, deep sequence parsing, decode or
seek verification. Reject unsupported framing and validate the actual
stream independently, including the last slice and parameter sets.

`DrainReceipt` requires all input writes, exact output count, accepted
callbacks, EOF and successful exit. It records the request, pinned digest,
arguments, payload bytes, packet count and peak outstanding pictures.
All packets remain provisional. Source only. No build, checks, tests,
provider execution, benchmarks or CI performed for this change.

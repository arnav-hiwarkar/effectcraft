# Arena 6 • software encoder input ring

Source experiment from `0b0298e95`. Read the independent AV1 backend and
Arena B challenges, the installed helper and sink notes and EXPORT-EVIDENCE.
No new timing, memory or quality measurements.

## Before implementation

**Hypothesis.** Fill the next tight I420 slot while a worker writes the
previous one to the selected installed encoder. Reuse the storage after
the write. This removes repeated adapter input allocation for producers
that fill in place. It can hide at most the smaller of fill time and write
time per steady pair, assuming other work stays fixed.

**Finding.** The existing Linux adapter already runs each CLI and parses
its output concurrently. It takes one fresh owned picture at a time. Its
worker events rendezvous with the only thread that can queue more input.
Blindly removing the one-write guard can strand that thread in a send
while the writer is waiting to report completion. A prepared picture
must not authorize output. A packet can race ahead of write completion.
Lookahead and stdout buffering can both exceed two pictures. HEVC needs
the next AUD or EOF to complete a packet.

**Falsifier.** Hold all output for 25 pictures, alternate large writes
with full stdout, then flush a singleton and a short tail at EOF. Delay
beyond the admitted window must fail under the stall deadline. Inject
early output, partial writes, bad lengths or PTS, missing or extra
pictures, failed staging, cancellation under load and nonzero exit.
Reject any hang, leak, early reuse, wrong count, damaged prior output,
memory overrun or change in picture order, geometry, colour or timing.

**Later kill test.** Compare the same pinned CLI with owned and in-place
input for byte identity and exposed wall benefit. Separately compare
each backend with the current native encoder on the same host, including
startup, render, backpressure, audio, drain, validation and publication.
Use five counterbalanced cold pairs across at least ten scene classes
including 4K, four or more overlapping rate points, independent decode,
seek, tags and luma and chroma BD-rate. Record process-tree peak and
worst scene. Stop below 1.5× geometric mean throughput or above +2%
BD-rate, on a scene below 0.9× or above +5%, or any stall or wrong count.
Exclude fallback from wins. Keep the stricter promotion gates in
[software.md](software.md).

**Scope and proof gaps.** Linux trial library only. Preserve native export
and the existing pinned bitrate recipes for progressive opaque limited
BT.709 8-bit I420. INSUFFICIENT evidence for speed or quality. The earlier
15-scene comparison was 0.9600× overall with unmatched AVC settings.
It did not measure this ring. INCORRECT to infer cross-process zero copy
from moving Rust buffers between threads. BROKEN if write completion
depends on packet arrival or the coordinator blocks on dispatch. NOT DONE
are provider pin approval, runtime settings readback, licensing, independent
validation, mux integration and live fault and performance trials.

## Host usage

Opt in from a private Linux trial host with a path dependency on
`helpers/software` (`effectcraft-software`). Keep the installation trust,
pinning, eligible source policy, codec recipes and staging requirements in
[software.md](software.md). Use the existing `Provider::SvtAv1P10`,
`Provider::AomAv1Realtime8` or `Provider::KvazaarHevcFast`. Each invokes its
pinned ELF directly. No normal export setting selects the trial. Keep the
ordinary native route for ineligible requests. A cancelled or failed job
must discard staged packets and preserve any prior destination.

The following adapter consumes a live, tightly packed planar byte source
on a known zero-based constant-rate grid. It requires a host with an
existing SHA-256 implementation. A renderer can instead write each plane
directly in the fill closure and return its actual grid PTS. Overwrite
every sample on each call. The slices can contain an earlier frame.
A short read must fail the job.

```rust
use effectcraft_software::{DrainReceipt, Install, Packet, Request, encode_into};
use std::{fs::File, io::{self, Read}, sync::atomic::AtomicBool};

fn stream_i420(
    request: Request,
    install: Install<'_>,
    sha256: impl FnOnce(&mut File) -> io::Result<[u8; 32]>,
    cancelled: &AtomicBool,
    available_input_bytes: usize,
    producer: &mut impl Read,
    stage: impl FnMut(Packet) -> io::Result<()>,
) -> io::Result<DrainReceipt> {
    encode_into(
        request,
        install,
        sha256,
        cancelled,
        available_input_bytes,
        |index, planes| {
            producer.read_exact(planes.y)?;
            producer.read_exact(planes.u)?;
            producer.read_exact(planes.v)?;
            Ok(u64::from(index) * u64::from(request.fps_den))
        },
        stage,
    )
}
```

Use a promptly returning or independently cancellable producer. Both
callbacks run on the coordinator thread and must never wait for another
callback, a later input, or a child pipe. Do not retain the entire packet
stream in RAM. Increment progress on accepted staged packets and reserve
completion for successful drain, independent validation and publication.
The original `encode` remains available for already owned `I420` frames
without prefetch or a copy into the ring.

### Receipts and limits

* Optional `probe(request, install, sha256, cancelled, budget, fill)` runs
  a separate job on the first min(frames, 33) real pictures. It discards
  parsed packets. Use a replayable producer, supply the pin again and
  restart from zero for the actual job. Include probe costs in comparisons.
  `CapabilityReceipt.trial` records the exact trial request, pin, argv and
  successful drain. At 33 frames it requires output before stdin EOF.
  Shorter probes can succeed entirely at flush. Neither case establishes
  effective controls, future delay, codec configuration or MP4 eligibility.
* `encode_into` reserves two tight pictures, one for a singleton. At UHD
  this is 24,883,200 input bytes for two slots. An insufficient byte
  budget fails before spawn. The writer takes ownership of the vectors
  and returns them only after all planes are written. This shares the
  allocations between Rust threads. The child still receives pipe copies.
  The budget excludes allocator overhead, output, host retention, pipes,
  worker stacks, codec buffers and child RSS. Measure these separately.
* One writer credit allows nonblocking dispatch. At most one additional
  frame can be prepared. The 32-picture limit includes that reservation.
  A parsed packet must correspond to a writer start, and only successful
  staging releases its picture credit. The cap allows 31 further inputs
  after the oldest outstanding picture. It includes buffering and AUD
  lookahead. A provider requiring more can stall and is rejected by the
  existing 30-second event or exit timeout. Pinning, startup, synchronous
  callbacks and OS teardown remain cooperative. Require no descendants
  inheriting child pipes.
* `DrainReceipt` requires every write, ordered packet acceptance, input
  closure, exact output count, EOF, successful child exit and worker
  completion. It adds written frames and bytes, ring capacities and reuse
  count, and writer starts observed at first parsed packet. That count
  includes scheduling and buffering. Peak outstanding counts dispatched
  pictures awaiting acceptance. The original parser restrictions and
  16 MiB per-packet limit remain. No fallback after submission.

Regression cases model delayed output at the window boundary, slot reuse,
packets beating write notifications and unsolicited output before writer
pickup. Source only. No build, checks, test execution, installed encoder
run, measurement or CI for this lane.

# Arena 7 • Same-queue packed picture consumption

## Hypothesis and source finding before implementation

At `0b0298e95` the final conversion writes padded BT.709 limited-range
Y, U and V into storage. The host route always copies that storage to a
second buffer, maps it and unpads the rows. A compute consumer on that
same queue can read the first buffer in a subsequent pass. At 3840 × 2160
the final staging copy and host read each cover 12,441,600 bytes at eight
bits or 24,883,200 bytes at ten. Wall time and memory savings are unmeasured.
[Export evidence](../../EXPORT-EVIDENCE.md) records verifier controls only
for the earlier GPU fleet. It provides no matched resident measurement.

## Falsifier and scope

A frame can finish rendering before the consumer reads it. A dropped
ticket, a packet or an acknowledgement from a previous session could then
free the current picture. A batch larger than the pool can deadlock waiting
for its own unsent pictures. Reserve before rendering, decline immediately
on exhaustion, bind the consumer to one context and pool generation, order
both passes in one command buffer and require both a queue completion fence
and release of the unique ticket before reuse. Discard ambiguous results.
Keep the existing packed host route available separately.

The intended native entry point consumes a full progressive comp frame
inside the GPU crate. The result belongs to the caller only after success.
Intermediate rendering, source uploads, aggregate driver memory and the
cost of a consumer are separate from the final handoff. Export scheduling,
frame accounting, fields, job progress, read logs, packet drain and atomic
publication stay with existing callers. Never splice a failed submitted
stream or treat submission as publication.

## Proof gaps and later kill test

* **INCORRECT** to interpret the low-aligned ten-bit words as P010 or
  separate chroma planes as NV12. A local buffer and queue fence confer
  no external access.
* **NOT DONE** for native platform import, cross-process fences, encoder
  negotiation and an active movie backend. The current helper accepts host
  planes. See [the hardware boundary](resident.md).
* **INSUFFICIENT** for CPU parity, lifetime, memory and speed. On each target,
  compare every active code to CPU conversion and the existing packed path
  for odd and aligned edges, all modes, dither, backgrounds and alternating
  pictures. Reject any failure of the existing CPU parity gate, any mismatch
  with the same GPU conversion, any final staging copy or map, or a missing
  consumer result. Read diagnostic outputs only outside timed runs.
* Treat lifetime as **BROKEN** on even one early reuse, stale-generation
  success, loss or cancellation published as success, unbounded stall or
  budget overrun. Saturate credits, reverse retirement, abandon tickets,
  delay the queue and race trim, reset and cancellation before and after
  submit. Repeat across contexts with matching device names. Record peak
  device bytes, RSS and fallback counts. Require paired whole-job wall gains
  at matched output and quality before performance promotion.

No builds, tests, benchmarks or CI in this lane.

## Implemented path and enablement

On native targets, create a `PackedFormat` with full dimensions and the
exact `Yuv420` conversion. Call `Gpu::packed_histogram` for an in-process
Y/U/V histogram or `Gpu::packed_consumer` for an application-owned WGSL
pass with the documented bindings. Call `Gpu::submit_packed` with that
consumer, the renderer, comp, time, background and the job's sticky cancel
flag. Poll `PackedSubmission::try_finish` until it yields a result or error.
On `Busy`, service outstanding tickets before retrying. Continue enforcing
the job deadline even during admission and while the application is away
from polling. A trim requires a new consumer.

The conversion and reader share a command buffer. Queue order makes the
packed words visible to the second pass. A command completion callback
holds a separate credit and signals release. Only successful ticket
consumption recycles the private storage and uniform. Abandonment discards
the resources and leaves wgpu responsible for their submitted lifetime.
The local input buffer has STORAGE usage only. This handoff allocates no
staging buffer and issues no copy or map of the packed planes. The pool
shares three slots and 256 MiB with reusable host readback sets. It charges
the result until delivery. The caller owns delivered results and must bound
their retention. As elsewhere, shared device owners must forward failure
notifications. A trusted shader's semantics remain its author's obligation.

The built-in consumer produces three groups of 1024 GPU counters. Regression
cases include a separate diagnostic shader and readback of its result to
compare every code. Neither diagnostics nor histogram computation encode
movies. No exporter, helper, feature flag or automatic routing was changed.
The platform bridge is still missing. No runtime result is claimed.

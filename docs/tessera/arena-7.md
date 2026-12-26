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

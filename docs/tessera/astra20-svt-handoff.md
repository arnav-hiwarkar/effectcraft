# SVT1 slot handoff and drain

## Before implementation

Base `457d853f9` includes #194. Keep its first-command dispatch boundary,
two read-only child slots, eight-picture window, separate ready cap and
terminal failure rules. Leave the installed CLI, common process code,
FAV1 transport, prediction structure, probe and codec settings alone.

**Hypothesis.** The SVT helper serializes the import acknowledgement and
compressed packet on the same socket. It holds the mutex across two
writes for the release and four for the packet. The host reads each
word separately and leaves queued packets for later credit pressure.
Send each reply with one vectored write in the uncontended case. Read
ahead on SVT1 credit waits and collect complete buffered replies when
the exporter asks for packets. Avoid shifting the whole encoded sample
to remove a leading temporal delimiter. The predicted six to two helper
writes per picture assumes full writes. It is not a wall-time result.

**Disproof.** Compare the pinned baseline and candidate with the same
planes and settings, including mixed old/new peers. Count actual read
and write calls, blocked release time, first packet latency, peak memory
and final drain. Fragment both headers and bodies, leave the next packet
partial while collecting, and force short writes with a small socket.
Try wraparound with delayed packets, a stale release, invalid length,
truncation, trailing output after END, cancellation and unsuccessful exit.
Require identical display order, timestamps, keys, independently decoded
planes and intact prior output on failure. Compare rotating and retained
inputs through final deinitialization.

**Kill criteria.** Reject on any mismatch, credit or deadline bypass,
hang, memory growth beyond the bounded read buffer or fallback after
dispatch. Even eliminating this overhead cannot yield 1.5× over #194
if it accounts for less than a third of exposed wall time. Drop the
performance claim if overlap or buffering costs erase the gain. Apply
the [whole-job gate](astra50-svt-helper2.md) separately against native
export with both starts, audio and durable publish included. Require
at least 1.5× geometric mean, ≥0.9× each scene, per-plane BD-rate ≤+2%
mean and ≤+5% worst with both interpolants, and ≤10% UHD IPC overhead.

Compare short demo, title and cards for startup cost, moving graphics
and decoded footage for bursty key packets, heavy effects for render
contention and 4K for bandwidth and socket pressure. Include held and
sparse uploads, key cuts and a short tail. Alpha, true 10-bit and odd
dimensions must decline or take a verified fallback without speed credit.

## Source handoff

The C sidecar sends little-endian headers and borrowed payloads together
with `writev`. A short write completes only the remaining suffix under
the same serialization as the original reply. Credit still follows a
successful import and packet output still follows its credit. A large
blocked packet can still delay the next credit. No socket or thread was
added. The host reads ahead up to 16 KiB on SVT1, strips a buffered
delimiter before copying, and leaves incomplete records and END for
the ordinary blocking path. Larger packets still require credit waits
or finish. EOF is checked through the reader so prefetched trailing
bytes cannot be hidden by process exit.

The unrun host regression wraps slot zero, collects a whole packet ahead
of a split delimiter, resumes at finish and rejects bytes after END.
For the separate live regression, Arnav supplies the pinned 4.0.0 Linux
helpers. Use the [wire comparison](astra50-svt-helper2.md) first with
the ordinary rotating build and the retained control, then with a rotating
build using `-DSVT_TEST_SPLIT_REPLY` against the same control. That define
limits the first write to three header bytes or the header plus one body
byte on odd packets. It exercises the suffix logic independently of kernel
buffer sizes. Keep both test builds outside delivery and timing runs.

**Licence and status.** No SDK, helper binary, linked library or new
dependency is included. Arnav must supply and re-pin the operator build
and clear the SDK and linked components' licences before distribution.
A program digest alone does not pin dynamically loaded libraries.
No builds, checks, tests, benchmarks or CI ran here. Throughput, BD-rate,
memory, decode equivalence and the fault cases remain unmeasured.

# VideoToolbox surface input

**Hypothesis.** When the producer already has tight NV12 or P010LE,
reading its bytes into the locked CoreVideo planes can avoid chroma
interleaving and, for Main10, a shift of every sample.
The exchange file still transfers 1.5 or 3 bytes per pixel into CoreVideo.
P010 validation reads the active words on the CPU. Driver traffic is unknown.
There are no measurements or claims of zero-copy transfer.

**Planar input.** The helper validates all three slot descriptors before
seeking. After pool acquisition it locks a video-range buffer, checks the
mapping of each plane and reads Y directly into active rows. It reads U
into the first half of every active chroma row and V into the second.
One row of scratch protects unread samples during interleaving. For
Main10 the helper combines the original sample bits with a bitwise OR
before shifting each word. Any high bit outside the ten-bit field rejects
the row before submission. A disposable trial fills the mapped planes
directly with the same grey codes. Only negotiated surfaces can be retained
for a repeat request.

At 3840×2160 the former whole-picture pixel scratch was 12,441,600 bytes
for 8-bit planar and 24,883,200 bytes for Main10. The corresponding row
sizes are 3,840 and 7,680 bytes. These are allocation sizes calculated
from geometry. They exclude vectored read descriptors, the pool, exchange
file, compressed packets and driver storage. Planar chroma now needs two
passes of vectored reads under the lock, which may cost more than one
contiguous read. Neither throughput nor peak resident memory is measured.

**Counterexample.** A width that fits Y exactly can leave padding after each
UV row. Reading the whole mapping would consume the following slot, and
treating the second pitch as the first would displace chroma. A low-aligned
word such as 513 is valid planar input but invalid P010LE. A successful grey
Main10 trial alone cannot establish chroma order, HDR support or quality.

**Bounds and risks.** Offer `nv12` for probed H.264 High and HEVC Main and
`p010le` for probed HEVC Main10. Keep the existing limited-range Rec. 709
4:2:0 open contract, even sides from 64 through 8192, rate controls and
one to eight disjoint slots. Each `encode.surface` selects the job, frame,
slot and layout without plane descriptors. Starting at the input offset,
read exactly height rows of Y and half as many rows of interleaved U,V.
Both wire pitches equal width times component bytes. Skip destination
padding and reject any nonzero low six bits before submission. File I/O
while locked and fragmented reads on padded buffers may increase latency.
The slot can be reused after the normal packet reply because the encoder
retains its own buffer. A failed picture ends the job.

**Read strategy.** A full tight plane gets one exact read. Padded planes
and planar chroma halves use up to 64 row descriptors per vectored read
and resume at the first unread byte after a short read. Surface input
only needs descriptors for scratch space. The file borrow ends before
submission, and the buffer lock covers reads and the alignment scan. Planar and surface requests share the encoder's frame
counter, first-frame configuration comparison, packet queue and flush.

**Kill criteria.** Compare active bytes with the planar path using asymmetric
chroma, ramps and distinct padding. Reject any change to padding, read across
a slot, accepted short read, wrong layout or missed alignment error. On Mac,
alternate both requests at fractional frame rates through delayed drain and
cancel. Reject divergence in decoded colour or depth, frame order, timestamps,
keyframes, configuration, hardware confirmation or rate guards. Measure
both tight and padded cases before drawing a performance conclusion.

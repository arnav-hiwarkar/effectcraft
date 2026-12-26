# VideoToolbox surface input

**Hypothesis.** When the producer already has tight NV12 or P010LE, reading
its bytes into the locked CoreVideo planes can avoid one picture-sized
allocation, chroma interleaving and, for Main10, a shift of every sample.
The exchange file still transfers 1.5 or 3 bytes per pixel into CoreVideo.
P010 validation reads the active words on the CPU. Driver traffic is unknown.
There are no measurements or claims of zero-copy transfer.

**Existing path.** The helper's `main.rs` reads a complete planar slot into a
vector. In `vt.rs`, `fill` locks a video-range buffer and validates its format,
dimensions and each plane's pitch. Then `picture.rs` copies Y and combines U
and V, converting low-aligned ten-bit codes to high-aligned words. The trial
picture and ordinary `encode.frame` requests still need this path.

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

**Read strategy.** A tight plane gets one exact read. A padded plane uses
up to 64 row descriptors per vectored read and resumes at the first unread
byte after a short read. Only descriptors use scratch space. The file borrow
ends before submission, and the existing buffer lock covers both reads and
the alignment scan. Planar and surface requests share the encoder's frame
counter, first-frame configuration comparison, packet queue and flush.

**Kill criteria.** Compare active bytes with the planar path using asymmetric
chroma, ramps and distinct padding. Reject any change to padding, read across
a slot, accepted short read, wrong layout or missed alignment error. On Mac,
alternate both requests at fractional frame rates through delayed drain and
cancel. Reject divergence in decoded colour or depth, frame order, timestamps,
keyframes, configuration, hardware confirmation or rate guards. Measure
both tight and padded cases before drawing a performance conclusion.

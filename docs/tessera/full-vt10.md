# VideoToolbox HEVC Main10 input

**Hypothesis.** A hardware session that accepts video-range x420 and emits a Main10
configuration can keep ten-bit 4:2:0 samples through the existing file exchange.
The helper reads tight Y, U, V planes of low-aligned little-endian words, shifts
each code left six bits and interleaves CbCr into a separate CoreVideo surface.
The two eight-bit profiles continue to use NV12. All results are unmeasured.

**Counterexample.** Creation can succeed while a pool supplies an eight-bit
surface or a driver emits Main. An accepted setter alone cannot prove the
format. Probe each profile and depth separately with a hardware trial picture.
Check the prepared session, buffer layout, rate readback and emitted configuration.
Repeat at open for the actual request. Compare the first live configuration
with the trial before delivering packets. The host independently checks the SPS.

**Limits.** Limited-range Rec. 709, progressive even sizes, no frame reordering.
The ordinary capability range remains subject to an exact open trial. A rate-v1
launch advertises only its requested size and mode. There is a file transfer and
a CPU repack. Neither quality parity nor a throughput gain has been established.
Refusal before live input permits software fallback. A later error invalidates
the job and must leave the previous destination intact.

**Later kill test.** On a Mac exercise all three profiles at fractional cadence,
including padded destination pitches, asymmetric chroma, low-bit ramps, repeated
frames and delayed drain. Compare packed words against the planar input before
encoding and independently decode the result. Reject drift in depth, chroma,
colour, keyframes, timestamps, packet counts or guarded byte totals. Inject a
wrong pool format, unexpected profile, short row, invalid high input bits,
missing hardware confirmation and a changed first live configuration. Reject
any false capability, publication on failure or restart after live submission.

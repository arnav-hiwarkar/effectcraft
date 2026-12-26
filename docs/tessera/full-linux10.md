# Linux hardware HEVC through the operator’s encoder

**Hypothesis, unmeasured.** The existing live process can also encode 4:2:0
HEVC Main and Main 10. This may reduce CPU time on long clips despite the
probe, file exchange, planar conversion, pipe traffic and upload.

**Counterexample.** A provider accepts ten-bit input but converts it to eight
bits, or emits a CRA after the discarded pictures. A successful launch and a
key flag cannot establish either profile or a fresh decoding boundary. Require
matching parameter sets in the same running session and a genuine movie IDR.
The helper must refuse invalid layouts, changed sets, unnegotiated reordering and
failed drain. Only an open refusal permits software fallback.

**Limits.** Trust the explicit installed hardware encoder and its drivers.
No device attestation or vendor rate-property readback. The host supplies the
bitrate target, including any quality mapping. Byte rate alone cannot certify
quality. One layer, progressive limited Rec. 709, [optional B frames](bframes.md), bounded packet
delay, no cross-process surface sharing. Support depends on the selected
installation, hardware and driver.

**Later rejection test.** On each API and profile, independently decode
fractional-rate clips with low-bit ramps, asymmetric chroma, noise, scene
cuts, near-alignment crops and a large final IDR. Compare range, depth,
chroma order, timestamps, seeking, frame count and quality at matched bytes.
Measure startup through publication and combined peak memory. Reject on
lost precision, preroll leakage, quality loss, or no repeatable speedup.
Inject wrong SPS depth, ignored forced IDR, nonzero exit after output,
truncation and cancellation. Reject any hang, mixed streams or damaged
destination. No builds, tests or benchmarks performed.

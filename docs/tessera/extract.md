# Exact extraction at the CPU movie sink

## Hypothesis

At `115b994a4` the opt-in CPU sink can already composite and pack a
matching even byte picture in row pairs. It still materializes crop as
premultiplied floats. A codec size change also takes the full RGBA path,
then copies the top-left overlap into another RGBA frame. Both boundaries
are unnecessary when there is no resampling.

Model the completed render as opaque. Compare equivalent ways to produce
the fitted RGBA bytes, then equivalent ways to produce the requested
4:2:0 planes. An integer crop can become an address calculation at the
composite. A top-left fit can restrict that calculation to visible pixels
and supply zero bytes elsewhere. With complete chroma cells, feed that
same calculation directly to the raster row-pair converter. Keep byte
quantization, dither coordinates and chroma arithmetic in their original
order. Reuse one decision per render batch and validate each actual image
before reading through the planned window.

For P cropped pixels, skipping the float crop removes a 16P-byte image
and its write and read. Count the source reads and final planes in every
candidate. Charge full intermediate traffic and a fixed cost per pass.
This is a ranking model. Incidence, wall time and memory savings remain
unmeasured. Limit search independently of frame count, area and layer
count. Fall back to the existing sink if planning exceeds its budget.

## Counterexamples

A negative crop adds transparent pixels which show the background, while
codec extension adds black after compositing. An odd crop offset moves the
chroma grid relative to the source. Dithering at source coordinates or
restarting at each row pair changes output. A crop followed by a resize
can change edge taps even if the final size equals the source. NaN alpha,
over-range colour, half-code ties and nonfinite backgrounds distinguish
seemingly equivalent byte packers. Averaging RGB first, regrouping chroma
sums or routing deep Main10 through bytes changes precision. Leave
resampling, mean-colour chroma and deep packing outside the rewrite.
Never traverse a renderer, host operation, field weave or read log.

## Kill criteria

Reject any changed plane word, packet, timestamp, read, failure or
cancellation behaviour against the original sink. Compare all crop signs,
ROI scaling, odd offsets and dimensions, one-pixel padding, clipping,
partial alpha, dither, nonfinite values and eight- and ten-bit codes.
Force a budget miss and a rendered-size mismatch. Both must retain the
existing path without rendering twice. Kill on unbounded planning, setup
above three seconds per ten-minute timeline, or failure to remove a real
pass. Require measured traffic reduction of at least 1.2× geometric mean
across the broad corpus before promotion, including misses. Report cold
paired wall time, peak memory and worst regression separately.

## Implemented scope

The existing native `EFFECTCRAFT_TESSERA_SINK=1` gate controls entry.
The program is local to one CPU RGB batch. Its source size comes from
render settings, and crop edges use the output module and render scale.
The original frame stays available until the program accepts its shape
and pixel count. An unchanged window goes straight to the previous sink.

The first class contains the ordinary crop, byte composite and fit, plus
a windowed byte producer. Lift both through the negotiated packer. The
second class also admits the previous crop and row-pair path when fit is
an identity, and a windowed row-pair path for even coded sizes. Odd coded
sizes retain the raster converter and a full fitted byte buffer. Eight-bit
sources can produce eight- or ten-bit storage. Deeper sources only use
this path for dithered eight-bit output. Preserve the original encoder
descriptor separately from the depth-derived dither decision.

The search counts operator occurrences including repeated prefixes.
The two classes use at most 19 of 24 slots. Exhaustion discards the
whole search. Each traversal adds 4096 byte equivalents to logical frame
traffic. This heuristic excludes cache-local byte traffic. Storage counts
intermediates and one scratch buffer per active conversion task, without
predicting allocator behaviour or process RSS. Row-pair scratch uses
eight bytes per coded column, bounded by the output side limit. All
candidates have zero allowed distortion. No parity or speed measurements
have been collected.

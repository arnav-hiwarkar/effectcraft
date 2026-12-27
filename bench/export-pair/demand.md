# Backward spatial demand oracle

Run from this directory with NumPy and Python 3.10 or later.

```sh
python3 -B demand_probe.py
python3 -B demand_sweep.py
python3 -B -m unittest test_demand test_regions
```

The probe models one upstream RGBA input. For a row from
`regions.parse_trace`, pass its third field to `demand.plan`. Use None at
a cut, at frame zero or if the proof is missing. An empty list means a
proven hold. The caller must supply the layer's inverse sampling transform
and a proven finite filter radius or None. Use integer pixel centres and
half-open bounds. Only normal, bounded mattes constrain the output.
The model charges the body only. It assumes known support and excludes
provider generation, compositing and cache state.

The generated scenes use local reveals to exercise damage windows. The
reference filters the full source, warps to the full canvas and applies
the reveal. The candidate filters independent local buffers at their
original coordinates. Both use the same bilinear sampler. Any differing
channel counts against the pixel gate. The synthetic matte card uses the
export-pair body and provider sizes. Its blur is a spatial box filter,
unrelated to the driver's shutter samples. The global control reverses
the source. These are synthetic inputs, without measured renderer traces.

Read the full-input medians alongside the single-crop median. The latter
gives one enclosing rectangle the same inverse mapping, support and halo
information. It isolates the benefit of keeping windows separate. Neither
denominator measures actual work in an export. Reject below 1.3× median
on sparse or matte scenes or on any differing pixel.

The sweep varies separation and filter radius. It counts overlapping reads
twice and measures planning separately from the difference in upstream
NumPy filter time, alternating order over nine pairs. Radius zero returns
a view. A nonpositive saving or planning above 10% of the saving fails the
overhead screen. Timing is diagnostic only. Running sums, unbounded effects,
temporal samples, real hardware and codec costs need separate evidence.

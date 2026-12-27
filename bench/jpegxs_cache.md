# JPEG XS cache experiment (H105)

Use Python 3 with NumPy and python-lz4. Put both sample apps from
[Intel JPEG-XS Library](https://github.com/OpenVisualCloud/SVT-JPEG-XS/tree/0ac6742972e095c71a27a3ba382ab86f10e0c00a)
on PATH. Record helper revision, build type, machine, temp volume and load
alongside the JSONL. Run serially.

```sh
python3 bench/jpegxs_cache.py --uhd --repeats 5 > samples.jsonl
python3 bench/jpegxs_cache.py --rgba 1920 1080 frame.rgba
python3 -m unittest discover -s bench -p test_jpegxs_cache.py
```

Each trial writes a single independently decodable RGB picture with a separate
in-memory LZ4 alpha block. The 3 bpp target is 8:1 on RGB alone. The second
arm requests native lossless coding. Check every decoded byte in both arms.
Any difference disqualifies exact reuse, including drift on synthetic edges.
An alpha mismatch aborts the run. No results authorize lossy export reuse.

Times include deinterleaving, two process launches, temporary file traffic,
alpha handling and reassembly. They exclude validation, cleanup, cache lookup,
persistent metadata, eviction, rendering and delivery encoding. The LZ4 proxy
times a memory-only packed RGBA block roundtrip with python-lz4, including a
size prefix. This approximates payload size, not Rust lz4_flex throughput.
There is no attempt to flush OS caches or simulate a persistent codec worker.

For one fill and H reads of the same entry, model net milliseconds as
H × avoided render time minus the median of paired write + H × read samples.
A tie loses. Zero reads model a wasted cold fill. A null hit threshold means
at least one observed read alone exhausted the render budget. The default
one-hit gate assumes 16.67 ms of avoidable work. The free-fill test rules out
10× on that render portion when median read exceeds one tenth of the budget.
Passing this bound proves no speedup. Reject payload growth against the LZ4
proxy separately. Recheck with actual render timings, input frames and the
real cache before considering integration. This does not measure full export,
delivery packet reuse, HW acceleration, cuts-only workflows or PNG.

Add `--batch` to share one encode and decode launch across the five images
of each size, in sequence. Each entry contains a concatenated stream, one
alpha block and, for comparison, one packed LZ4 block. Bytes are per entry.
Times and model budgets are per frame assuming all five are always needed.
This optimistic sequential test cannot establish single-frame seek cost.

# Hardware JPEG experiment on Linux

The media pool can launch this research worker on a JPEG still or sequence
cache miss. By default there is no worker. Import probing only reads metadata.
A worker uses NVIDIA's [nvJPEG hardware backend](https://docs.nvidia.com/cuda/nvjpeg/index.html#nvjpeg-backend)
and the CUDA runtime. It needs a device with a dedicated JPEG engine, the
unversioned Linux shared libraries on the loader path and Python 3.8+.
Python keeps the vendor ABI outside the Rust app and needs no Python packages
for decoding. Use only a trusted executable and trusted test media.

Set `EFFECTCRAFT_NVJPEG_WORKER` to the absolute path of executable
`bench/hw-jpeg/nvjpeg.py` before launching EffectCraft. Leave
`EFFECTCRAFT_NVJPEG_MODE` unset for verification. Capture stderr and feed it
to `python3 bench/hw-jpeg/report.py`. The pool always returns CPU pixels in
verification mode. Explicit `EFFECTCRAFT_NVJPEG_MODE=fast` uses the worker
pixels without verification and may change colours or rounding. Keep it out
of production until parity and wall time have been demonstrated.

The worker handles one image at a time, reusing its CUDA context and largest
device and host buffers until pool drop. The parent accepts RGB8 JPEGs from
1 million through 32 Mi pixels and at most 64 MiB compressed. It keeps
EXIF transforms, alpha handling and float conversion local. Unsupported
requests fall back to CPU. A broken worker stays disabled for that pool.
The socket timeout is 25 seconds per blocking operation. Verify mode holds
two float frames during comparison. Both the memory cost and queueing behind
other requests can outweigh any decoding gain.

## Comparing regimes

Use at least seven fresh pools per geometry for cold samples, then distinct
frames of each sequence for warm samples. Include flat and busy images,
4:2:0 and 4:4:4, EXIF rotations and mirrors, progressive and grayscale
fallbacks, small thumbnails and malformed files. Compare the expected eligible
frame count to completed pairs. Missing pairs are unmeasured. The cold flag
tracks worker startup, independent of the filesystem cache. Each measured
request includes header handling, socket traffic, hardware work, readback,
orientation and conversion. CPU runs second with hot compressed input.
Kill a regime at median HW/CPU >= 1 or any pixel mismatch. A candidate still
needs a separate end-to-end run with the worker disabled versus fast mode,
including fallbacks. Check iterative cache hits, cuts-only video and PNG as
negative controls. Measure JPEG share of render wall time before extrapolating.

Run `python3 -B bench/hw-jpeg/test_worker.py` for protocol and verdict tests.
`python3 -B bench/hw-jpeg/transport.py` uses Pillow to generate transient flat
and noise JPEGs in memory and a blank worker. Columns give width, height,
pattern, subsampling (0 for 4:4:4 or 2 for 4:2:0), compressed bytes, median
warm socket ms and median Pillow decode ms. Seven samples follow warmup.
This isolates transport cost. Neither timing measures the app or GPU.

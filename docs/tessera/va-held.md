# Direct import of a held Linux picture

Development path, unbuilt and unmeasured. A native producer with a finished
linear DMA-BUF can call `effectcraft_host::hardware::dmabuf::Vaapi::encode_held`.
The ordinary wgpu movie path has no such exporter and never selects this peer.
No automatic selection, CPU upload masquerading as import, or driver quality claim.

The operator supplies a trusted immutable executable and SHA-256, render node,
and installed driver. Build the optional peer separately against an operator
approved FFmpeg installation with DRM and VAAPI enabled. Review the licences of
that configuration and the driver's redistribution terms before distribution.

```sh
cc -O2 -o effectcraft-va-held helpers/ffmpeg/effectcraft-va-held.c $(pkg-config --cflags --libs libavcodec libavutil)
```

The producer waits for its write fence and holds an exclusive immutable lease
through child exit. It warrants linear modifier zero, one object, Y at byte zero
and interleaved UV, even dimensions, limited BT.709 NV12 or high-aligned P010LE.
A borrowed descriptor alone cannot prove these properties. Never supply a project
path or an arbitrary buffer. ECVA1 passes that descriptor as standard input.
The peer validates object size and plane extents, requires a
[direct hardware frame map](https://ffmpeg.org/doxygen/trunk/hwcontext_8h.html)
of the [DRM object](https://ffmpeg.org/doxygen/trunk/structAVDRMObjectDescriptor.html)
and clones the resulting VAAPI frame reference for each ordinal. That constraint
applies to mapping only. The encoder and driver may use private copies.

The peer requests HEVC Main or Main10 VBR without B pictures. Optional
[region advice](https://ffmpeg.org/doxygen/trunk/structAVRegionOfInterest.html)
is indexed by picture, with normalized offsets −1/51 or −1/63. A missing rectangle
clears the advice. The final count records side data submitted, never driver
application. No calibration or hard QP guarantee. The peer rejects missing,
reordered or damaged packets. Standard output carries one little-endian u32
size and Annex B payload per picture, then a u32 advice count after drain.
The host reads the anonymous output file only on successful exit. It validates
the HEVC configuration, sync sample, local clock and picture order before
returning the entire group. On refusal retry the whole group via the ordinary
path before committing any samples. Never splice across differing sample entries.

Later falsification must include dense and moving controls, odd/alpha refusal,
padded rows, modifier mismatch, synchronization, cancellation, HDR refusal,
10-bit fidelity, short objects and driver loss. Compare whole-export wall time,
RSS, bytes copied, decoded output and random seeks against the same-runner byte
path across all ten classes. Drop the path on a stale picture or clock error.

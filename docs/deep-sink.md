# Sharing 10-bit HEVC output planes

**Unmeasured.** This is a source-level memory estimate against `5b6f3bbf8`.
The test and experiment below have not run.

## Where the copy occurs

For a 16- or 32-bpc render destined for Main10, the renderer already hands
the export packer premultiplied floats. The packer writes final 10-bit 4:2:0
samples straight into three vectors. The HEVC encoder borrows those words.
A native constant-QP encoder can also keep a previous group of pictures
(GOP) to reuse exact repeats. Previously, admitting a picture different
from its predecessor cloned all three vectors into that cache.

When the encoder negotiates input with a GOP cache and the compositor
has chosen CPU, the packer places the finished vectors in an `Arc`. The
encoder borrows the same samples for comparison and encoding. On admission
it shares that allocation with the cache. The cache never owns the float
image, job, read log or a mutable encoder buffer. Identical adjacent pictures
still share the first retained input. A full hit retains no new planes.
A late miss can still replay the matching prefix after the original
render batch has been dropped.

## Bounds and exceptions

For width W and height H, a new distinct admission avoids three vector
allocations and a copy of 2 × (WH + 2 × ceil(W/2) × ceil(H/2)) bytes.
At 1920 × 1080 this is 6,220,800 bytes. At 3840 × 2160 it is 24,883,200.
Allocation volume and copy length describe the same payload. Peak savings
depend on overlap between live batches and cache entries. Each encoder
still charges the full retained payload against its 96 MiB limit, plus
every retained packet. The packet copy and exact plane comparisons remain.

The input choice lasts across batches. A cache disabled by misses or its
budget can leave a small extra `Arc` allocation per conversion. Hits, held
pictures and incomplete tails may also pay that cost without avoiding a
copy. A later encoder with a cache can still receive ordinary planes if
the initial negotiation disabled sharing. It copies on admission as before.

The conversion loop, transfer and range tags, background compositing,
alpha matte, rounding, crop, resize, edge averaging and black codec padding
are unchanged. AV1, 8-bpc input (including Main10 from bytes), GPU output
and jobs without cache eligibility at negotiation keep their prior storage.
WebAssembly never enables this GOP cache.

## How to reject the change

The native test `main10_cache_keeps_the_conversion_planes_through_a_late_miss`
compares every plane with the ordinary pack and packets with a continuous
encoder. It checks allocation identity on new admissions, repeated pictures
and a change smaller than an 8-bit step after two matching pictures.

For a future trial, alternate five cold pairs of the exact baseline and
candidate on one host. Include 16- and 32-bpc CPU renders, 1080p and UHD,
a changing ten-picture group, holds, repeats and late misses. Include
one encoder and parallel groups, managed colour, alpha matte, odd crops,
padding, budget exhaustion and cancellation. Use bitrate mode and Main10
from byte renders as controls. Count actual admissions and attribute
allocation and copy traffic to the cache. Compare complete packet and file
hashes, independently decoded native samples, tags, timestamps and seeks.
Reject any output, budget or cancellation discrepancy. Require the predicted
copy deletion and a useful whole-export result across paired elapsed time
and peak resident memory before promotion.

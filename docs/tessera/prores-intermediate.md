# Re-exporting a ProRes intermediate

Use this library path when a second export should preserve a flattened movie.
It changes the delivered bytes compared with decoding the movie to RGB and
compressing it again. Normal exports keep their existing behaviour.

1. Set the output format to ProRes and choose an explicit profile. Use
   `ProResProfile::Proxy` for an offline 422 source. Turn audio off. Call
   `ProResIntermediate::render(job, byte_limit, progress).await` with no sink.
   This consumes the job and returns a handle instead of writing its path.
2. Pass `clip.bytes()` to `MediaPool::probe_and_add_bytes`, or save those bytes
   as a MOV and import it normally. Retain the handle. It holds the original
   MOV and settings, including the project depth that the file cannot prove.
3. Use the imported footage as the single full-duration layer of a new
   composition with the source dimensions and frame rate. Use the same
   project settings, render settings and output module, a new resolved
   job path, and strict footage handling.
4. Call `clip.export(&job, progress).await`. Check the report's encoder
   description for `intermediate passthrough`. An ordinary software encode
   or a packet cache hit is a different result.

## Conditions for preserving the MOV

The destination must be an unmodified, progressive, square-pixel, even-sized
422 movie with RGB output and unmanaged colour. The default full work area
and Length of Comp are supported when the settings match capture. A proxy
profile is a codec choice. A project item with an alternate proxy attached
is excluded. A change from Proxy to HQ always requires a fresh encode.

The exporter compares the complete destination composition against a new
identity layer, including property groups, transforms, animation and switches.
It also checks the output module and render and project settings. Even some
cosmetic changes can cause a miss. The media pool compares the entire source
to the retained movie and probes the native interpretation. This covers the
container, track clocks, sample descriptions and individual compressed frames.
Other footage providers decline by default. A miss takes the normal rendering
path. If the provider no longer confirms the movie after the last progress
callback, the staged result is discarded.

## Costs and limits

The encoded file limit applies to logical bytes. Conversion to shared storage
temporarily needs another copy. A memory-backed import can share this storage.
A disk source requires two full reads for validation plus the output write.
Validation cannot lock out concurrent filesystem changes after the last check.
There is no automatic reuse across restarts, arbitrary third-party MOV import,
partial trim, audio remux or timeline-spanning edit support.

For a performance comparison, time an ordinary re-export and a matching
passthrough to the same storage class. Charge capture separately and include
all reads and publication. Compare original and copied MOV bytes and decode
the transitions. Repeat with a single changed parameter and require normal
rendering. This path cannot accelerate the first render of a new scene.

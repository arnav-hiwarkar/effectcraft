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
3. Create a composition with the source dimensions and frame rate. Use
   one or more plain layers of the same imported item. Keep the project
   settings, render settings and output module, choose a new resolved job
   path and enable strict footage handling. To trim the result, change the
   work area or set the destination time span to a custom range.
4. Call `clip.export(&job, progress).await`. Check the report's encoder
   description for `intermediate passthrough`. An ordinary software encode
   or a packet cache hit is a different result.

## Conditions for preserving compressed frames

Use progressive, square-pixel video with unmanaged colour. Capture with
the default render settings using Work Area or Length of Comp. A proxy
profile is a codec choice. A project item with an alternate proxy attached
is excluded. A change from Proxy to HQ always requires a fresh encode.

- The 422 profiles require even dimensions and RGB output.
- The 4444 and 4444 XQ profiles accept even or odd dimensions, with RGB
  or straight RGB + Alpha. The importer must interpret the alpha as straight.
  Premultiplied captures and alpha-only mattes take the normal render path.

Requesting RGB + Alpha with a saved 422 profile selects 4444. The queue
reports `effective_prores_profile` and `chroma_subsampling` on each ProRes
module alongside the saved `prores_profile`. Use the same saved settings for
capture and delivery. Copying preserves the original compressed samples,
including their existing colour and alpha precision.

The exporter checks the destination composition and compares each layer
against a fresh footage layer, including transforms, animation and switches.
It also checks the output module and render and project settings. Even some
cosmetic changes can cause a miss. The media pool compares the entire source
to the retained movie and probes the native interpretation. This covers the
container, track clocks, sample descriptions and individual compressed frames.
Other footage providers decline by default. A miss takes the normal rendering
path. If the provider no longer confirms the movie after the last progress
callback, the staged result is discarded.

## Selecting and rearranging frames

A full-range match in original order delivers the complete original MOV,
even if a split divides the layer. Both boundaries of a trim must land
on the source frame grid. For example,
to select frames 3 through 7, use `(rate.tick_of(3), rate.tick_of(8))`.
The report says `remuxed original samples` when the exporter builds a
new MOV with the selected compressed frames, starting at timestamp zero.
It uses the video clock for the movie duration so fractional rates stay
exact. Empty or off-grid ranges take the normal rendering path.

For straight cuts, adjust the layer start time and in and out points.
Use frame boundaries throughout. Exactly one layer must cover each point
in the requested span. Source ranges may repeat or appear in a different
order, but must fit inside the original movie. A shift requires a frame
duration of an integer number of project ticks. A gap, overlap, time
stretch, second source or effect sends the job through normal rendering.

## Costs and limits

The encoded file limit applies to logical bytes. Conversion to shared storage
temporarily needs another copy. A memory-backed import can share this
storage. The media pool remembers the native interpretation after a
successful check. Each check still requires the active bytes and all
footage settings to match. Replacing the registered bytes clears the
remembered interpretation. A disk source requires two full reads for
validation plus the output write.
Validation cannot lock out concurrent filesystem changes after the last check.
There is no automatic reuse across restarts, arbitrary third-party MOV import,
audio remux or mixing of copied and re-encoded frames.

The first cut validates the source sample table and retains one byte
range per frame (two machine words) plus the sample description. Clones
of the handle share that index. A whole-file copy needs no index. Each
cut builds its own output sample table. The sink budget applies to the
resulting file, including headers, and excludes the in-memory index.

For a performance comparison, time an ordinary re-export and a matching
passthrough to the same storage class. Charge capture separately and include
all reads and publication. Compare entire files for a full copy. For a
trim, compare the selected packets, sample description and relative
timestamps and decode the transitions. Repeat with a single changed
parameter and require normal rendering. This path cannot accelerate the
first render of a new scene.

## Reading a fresh master export

Look at `Report.timing.encoder` or the corresponding queue receipt. It gives
the effective profile, chroma grid, nominal colour depth, alpha coding and
encoder input precision. RGB + Alpha promotes a saved 422 profile to 4444.
A matte stores coverage as grey video with no separate alpha channel.

For 4444 and 4444 XQ, 16-bit alpha coding describes the stream. A byte
render has 8-bit coverage before expansion to the encoder's 10-bit input.
A deep render supplies 12-bit colour and coverage. Deep 422 uses 10-bit
colour and averages each horizontal pair independently on every row.
Before muxing a fresh or cached sample, the exporter checks its declared
size, dimensions, chroma and alpha against the export. The frame header
cannot establish source precision or straight versus premultiplied colour.
Those details come from the render and packing settings.

For a native 16 or 32 bpc master with Resize off, the CPU plane writer
reads a crop directly from the woven frame. This also works during Auto,
with per-frame logging and on a float retry after a GPU refusal. Set
`EFFECTCRAFT_TESSERA_SINK=0` to compare against the materialized crop.
Direct packing avoids storing the cropped RGBA
float image. A crop of 3840 × 2160 has about 126.6 MiB of float pixels.
That is an allocation estimate. Export time and peak memory are unmeasured.

With `EFFECTCRAFT_TESSERA_CROP=1`, small local artwork can also render
only the intersecting source rectangle. The renderer chooses fields by
original row number. The writer starts chroma pairs at the left edge of
the output, even with an odd cut or pad. Negative edges add transparent
pixels. RGB shows the composition background there, while RGBA retains
zero coverage. Compare both switches independently with the same source,
alpha mode and profile. Compare the plane words and encoded samples for
each frame, including the last column of odd-width 422 output.

On GPU renders, including Vulkan, eligible deep jobs can pack those planes
on the compositor device. Compression still uses the built-in software
encoder. This path requires progressive frames, Resize off, synchronous
readback and a supported device. A disk cache hit can supply the sample
directly. On a miss the GPU can pack the frame and log its source files.
Auto retains the selected picture's source record, including any warning
that the record is incomplete. A refused or invalid picture goes back through the float
path at the same time. The receipt counts accepted GPU pictures and float
retries separately. A held picture can supply multiple samples, so these
counts can differ from the number of sample headers checked.

For a cropped master the GPU pairs horizontal samples from the left edge
of the output. Negative edges add transparent black before alpha conversion
or background compositing. The receipt shows the signed origin and size
when a cropped picture was accepted. For interior windows a verified change
outside the crop can leave packed samples intact. Padded windows repack on
source changes. The encoder always receives complete planes.

Set `EFFECTCRAFT_GPU_MASTER=0` to compare with float readback on the same
device. The disk cache distinguishes these two conversion policies.
Compare decoded coverage and colour as well as total export time.
GPU rounding can change an individual colour code and the compressed bytes.
An intermediate passthrough preserves the source packets and reports its
copy method separately.

## Repeated poses within one export

For a strict native export of animated solids, the exporter can remember
compressed pictures from earlier in the same MOV. For example, when a card
alternates between two positions, the third picture can use the first
packet. Each display time still gets its own sample. PCM audio keeps its
original timeline. This works on the first export and requires no import
or saved intermediate.

The planner compares layer visibility and the exact evaluated position and
opacity of every admitted layer. Other transforms must be static. It accepts
up to eight plain solid layers and 4,096 progressive pictures. A fixed crop,
Screen blend and track mattes are supported. Hidden providers participate
in the comparison. Moving shutters require matching placement matrices
at every exposure sample and fixed full layer opacity. The planner declines
expressions, effects, masks, footage and resize.

GPU replay requires accepted deep planes on a live device. A float retry
ends replay for that GPU export. Shutters require a CPU choice before
planning. For longer Auto jobs the planner leaves the warm-up and both
timed sets in the fresh stream. Jobs below the measurement threshold can
reuse a returning pose immediately after the seed pictures.

A wholly fresh foreground disk export can replay poses within the MOV.
Only freshly drawn frames populate the disk cache, at their original display
indices. A partial disk hit takes precedence over this optimization.
The planner requires a nonconsecutive return and
at least half the pictures to match. A memory refusal or incomplete proof
keeps the ordinary render path available.

Read `Report.timing.packet_replay` for the planned and successfully muxed
picture counts and the first refusal, if any. The ordinary sample-header
count includes these replayed frames. To compare against fresh rendering
without this optimization, set `EFFECTCRAFT_PRORES_REPLAY=0` and keep
the input, sink, renderer and cache settings the same.

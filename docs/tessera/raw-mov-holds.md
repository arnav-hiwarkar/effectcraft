# Variable durations for uncompressed QuickTime holds

Set `EFFECTCRAFT_RAW_MOV_VFR=1` on a native export to allow fewer stored
video samples for a still picture. Leave it unset for editors, image
sequences or downstream tools that require one sample per timeline frame.
A successful reduction appears in the encoder timing summary as the number
of duplicate raw MOV samples omitted. Progress and the report count timeline
frames.

Only strict, progressive, uncompressed file exports can use this option.
Per-frame timing, external encoders, sinks, companion muxes, retained
streams and period capture stay on the ordinary path. No other codec is
enabled by this switch.

The mux joins consecutive references to the same independent packet. No
hash or comparison of nearby frames decides that a later picture is still.
The first picture is written immediately. Each group covers at most two
seconds and 120 frames. The first and last samples each last one tick, so
the median sample duration stays on the source grid. The intervening
sample carries the remaining ticks in the QuickTime time-to-sample table.
Cuts and singleton pulses end a group. Audio follows the original timeline
and its physical interleave with video can change. One pending video packet
is charged to the export memory budget. A refused reservation keeps the
ordinary sample schedule.

## Validation and performance hypothesis

Export with the switch unset and enabled. Compare the demuxed rows at
every source timestamp, including the final picture, straight alpha,
hidden RGB and odd-width row padding. Check the movie and PCM clocks,
audio bytes, seeks across cuts and nominal frame rate in the target reader.
Reject the mode for a reader that ignores sample duration or requires a
fixed sample count.

At 30 fps, 60 consecutive references to one 3840 × 2160 ARGB picture can
use three samples. That changes the logical video payload from 1,990,656,000
to 99,532,800 bytes. This arithmetic excludes sound, metadata and sparse
file behavior. It is not a measured speedup. Measure elapsed time and
allocated disk blocks separately. Test held titles and cards alongside a
demo, motion-blurred graphics, changing footage, heavy effects and alpha.
A new packet every frame gives no reduction. True 10-bit output is outside
the scope of the 8-bit raw MOV writer.

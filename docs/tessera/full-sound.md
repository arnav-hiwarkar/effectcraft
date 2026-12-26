# Movie audio and presentation time

Source design on ea8ddfaf4. All outcomes are unmeasured. No build, test, benchmark or CI run in this lane.

## Hypothesis

Floor the two selected endpoints independently on the actual mixing clock. Keep complete compressed packets, then present only those samples. MP4 can describe the interval in a normal-speed edit starting at AAC priming. WebM can subtract Opus pre-skip once via CodecDelay and remove the remaining silence with positive DiscardPadding on the final audio BlockGroup. Both VP9 and AV1 need the same rule, including when the last video batch contains no new PCM.

## Counterexamples

- A partial Opus frame plus delay can already fit in one packet. Always adding another frame leaves audible time beyond the selection. Conversely, draining only a nonempty carry can drop the last delayed samples after a previous cluster consumed an exact number of packets.
- An interval of one tick can select no samples. An advertised audio track with no packets misreports the result.
- A fixed AAC target of 160 kb/s per channel does not fit at 22.05 kHz. Opening an encoder after submitting video discovers this too late. A stereo Opus request below 12 kb/s is silently increased by the codec unless the caller checks it.
- At fractional frame rates a rounded millisecond duration can understate the final video boundary. An audio span starting between frame boundaries can also outlast the video.

## Limits

AAC-LC and Opus consume floating-point mixes. PCM format preferences specify integer or float storage for PCM outputs only. AAC keeps the queue's fixed bitrate policy and the encoder's supported sampling rates. Opus always mixes at 48 kHz and stores no PCM bit depth. An inactive saved PCM rate or depth must survive switching output formats. The WebM timecode unit remains 1 ms, with delay and discard expressed separately in nanoseconds. Players that ignore edits or discard padding can still play coded padding. No changes to importers, provider capability claims, or quality measurements.

## Later kill test

Demux and independently decode both WebM codecs with mono and stereo, voice and music, and MP4 with and without frame reordering. Put impulses at both ends of a nonzero selection. Vary the last length through one sample, a packet minus pre-skip, one sample either side, exact packets, and an empty final batch. Reject missing or extra presented samples, double priming, audio after the selection, misplaced timestamps, false PCM depth, incompatible rate acceptance, or a failed write reported as complete. Compare 44.1, 48 and 96 kHz AAC and fractional video rates with independent integer endpoint arithmetic. Include disabled and empty audio and a short-write destination.

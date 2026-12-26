# Audio intervals, PCM loudness and AAC presentation

## PCM delivery

The audio mixer can leave an entire precomp source piece zero-filled when no audible layer intersects its sampled interval. A later piece can still play. The test includes the extra interpolation sample, with parent effects, levels and preroll left in place. WAV and AIFF writers emit the correct number of zero bytes directly for empty root intervals. AAC and Opus still consume their entire input clock.

Set `EFFECTCRAFT_PCM_LUFS=-23` to request integrated normalization for native WAV and AIFF exports. The value must be between −60 and −1 LUFS. Leaving it unset preserves ordinary gain. This option accepts mono or stereo at 48 kHz for up to 24 hours. An unsupported request fails before the file opens. It has no effect on movie soundtracks.

- The meter sees the actual mono fold or stereo channels. Each channel retains both filter states across seconds. Two admitted workers may filter stereo concurrently. Gates combine the channels in a fixed order. The 400 ms windows advance by 100 ms, excluding unfinished windows. See [ITU-R BS.1770-5, Annex 1](https://www.itu.int/dms_pubrec/itu-r/rec/bs/R-REC-BS.1770-5-202311-I%21%21PDF-E.pdf).
- The report gives input loudness, requested target, applied gain and any sample-peak limitation. The −1 dBFS sample ceiling includes the final partial window. No qualifying window means no loudness correction, with the same peak ceiling. A target is a request. Peak limiting, gating after a gain change and sample quantization can change the resulting loudness. True-peak measurement requires additional processing as described by [EBU Tech 3343](https://tech.ebu.ch/docs/tech/tech3343.pdf).
- When admitted, up to 32 MiB of mixed PCM is retained for delivery. Larger or declined mixes use a second pass with matching one-second boundaries and per-block change detection. Stable sources remain necessary. A fingerprint mismatch aborts the export. The analysis pass checks cancellation each second of content and leaves completed frame progress at zero until delivery. The meter retains at most ten gate energies per second.
- Adjacent eligible normalized outputs share the analysis and gain across PCM formats at the same channel count. Set `EFFECTCRAFT_PCM_FANOUT=0` to mix independently. A mono/stereo change starts a new group. Without normalization, compatible outputs can still share one stereo mix across different channel counts.

## AAC player matrix

The `aac_player_matrix` export example has two modes. It creates its own two impulse markers from sample indices. It has no third-party fixtures, external encoder or player dependency.

1. `aac_player_matrix make partial NEW_DIRECTORY` creates a fresh directory and exports `markers.mp4` through the ordinary movie job. It checks the sample rate, one rate-one edit, actual encoder delay, exact presentation duration, roll group and complete access units. Retain the printed frame count, priming and tail padding with the movie.
2. Capture the player's presentation PCM before device buffering and resampling. Preserve the timeline origin and all leading/trailing samples. Use interleaved little-endian float32 at the printed channel count and rate, without a WAV header. A device recording with unknown latency cannot establish gapless trimming.
3. `aac_player_matrix score partial CAPTURE.f32le` reports signed sample offsets at the head and tail, drift and length delta. It requires both markers on every channel, with the stronger one first, zero offsets and exact length. A failed peak search can also mean codec distortion or signal processing. Inspect the waveform before attributing a failure to the player. A pass describes only that capture.

| Case | Video | PCM | Purpose |
|---|---|---|---|
| aligned | H.264, 375/8 fps | 48 kHz stereo | Eight complete 1,024-sample source intervals |
| partial | H.264, 30000/1001 fps | 48 kHz stereo | Fractional start and final packet trimming |
| mono | H.264, 30000/1001 fps | 44.1 kHz mono | Independent movie and audio clocks, mono fold |
| hevc | HEVC, 30000/1001 fps | 44.1 kHz stereo | Distinguish codec support from edit handling |
| av1 | AV1, 30000/1001 fps | 48 kHz stereo | Compare the same marker positions under AV1 |
| seek | H.264, 30000/1001 fps | 48 kHz stereo | Longer presentation for fresh play, rewind and seek |

For the seek case, compare full playback with playback after returning to zero. For a midstream seek, record the requested presentation sample and compare the tail marker at its expected sample minus that origin. The scorer expects complete captures. Keep partial seek results separate.

| Player or route | Evidence and discriminating observation | Playback result |
|---|---|---|
| EffectCraft reimport | Compare the existing roundtrip marker test and captured decoded PCM. A request for exactly the source length alone can hide excess tail. | Unmeasured |
| QuickTime Player and AVFoundation | [Apple's explicit delay representation](https://developer.apple.com/documentation/quicktime-file-format/using_track_structures_to_represent_encode_delay_explictly) distinguishes the edit from decoder recovery. Check both routes independently for a second trim. | Unmeasured |
| Android Media3 | [Mp4Extractor flags](https://developer.android.com/reference/androidx/media3/extractor/mp4/Mp4Extractor) allow an ignored-edit negative control. Compare default playback and the control on the same decoder. | Unmeasured |
| Windows Media Foundation | [Native format support](https://learn.microsoft.com/en-us/windows/desktop/medfound/supported-media-formats-in-media-foundation) does not establish sample-accurate trimming. Record the source reader and player separately. | Unmeasured |
| Chrome, Firefox and Safari direct MP4 | Record each browser, OS and decoder. [MSE's edit rule](https://www.w3.org/TR/mse-byte-stream-format-isobmff/#initialization-segments) covers fragmented initialization segments. These exports are ordinary MP4 files. | Unmeasured |

For each case record the exact file identity, build, OS, decoder, route, playback mode, sample rate, channel count and three deltas. Mark unsupported video separately. With source length N, encoder priming P and padding Q, an untrimmed decoder could return N + P + Q frames with both markers P samples late. Correct starts with Q extra frames suggest trailing padding. Neither pattern proves the cause on its own.

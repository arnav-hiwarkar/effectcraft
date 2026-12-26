# Fixed horizontal AV1 scaling for cropped exports

Experimental Linux option for `effectcraft-cli render` with an installed
[aomenc](https://manpages.debian.org/trixie/aom-tools/aomenc.1.en.html).
Replace HEX with the program's 64 hex digit SHA-256 digest.

    --video-helper aom-av1-sr12@sha256:HEX=/usr/bin/aomenc

Use `sr9` through `sr16` to request a fixed denominator on key and predicted
frames. This changes pixels. It uses the good 6, one-pass, zero-lag bitrate
recipe for limited-range Rec. 709 8-bit 4:2:0 AV1 in MP4. No automatic selection.
The normal unscaled recipe is `aom-av1-good6`.

Apply the project crop and requested resize as usual. The entire resulting
picture goes to the helper. For a 641 × 359 output each chroma plane needs
321 × 180 samples. Within AV1, the [horizontal coding width](https://aomediacodec.github.io/av1-spec/#superres-params-syntax)
rounds 641 × 8 / 12 to 427, or 641 × 8 / 16 to 321. Both still present
641 × 359. Rounding the input down to 640 or stretching the MP4 track to
compensate for a different coded aperture would lose the requested edge.

The log identifies the trial's denominator, coding width and output size.
An unsupported build, including one that rounds the input to even dimensions,
can decline during the trial. Check the selected encoder in the render log.
A different frame size, [render size](https://aomediacodec.github.io/av1-spec/#render-size-syntax)
or denominator during live export stops delivery. Header validation cannot
establish decoded pixel fidelity.

## Evaluation

Unbuilt and unmeasured. Compare paired runs with the same encoder build,
bitrate, threads, key interval and crop. Check decoded frame count, display
size, corner marks and fine text, especially on odd origins, rotation and
nonuniform scale. Compare wall time including trial, actual bitrate and
edge quality. Test soft 4K footage alongside the demo, titles, cards, moving
art and heavy effects. Use alpha and 10-bit exports as exclusion controls.
Only the horizontal coding grid shrinks. Render work and input traffic remain
at full requested output dimensions.

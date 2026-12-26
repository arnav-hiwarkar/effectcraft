# Sharing ProRes slices within one picture

**Enabled by default on native MOV exports and unmeasured.** Set `EFFECTCRAFT_PRORES_SLICES=0` for the control arm. The [exact switch](switch.md) also disables probing when set to 0, unless the individual switch is set to 1. No new binary, persistent cache or renderer is required.

A title can move every frame while most of its background repeats within each frame. [SMPTE RDD 36:2015, pages 6–7](https://pub.smpte.org/doc/rdd36/20151026-pub/rdd36-2015.pdf) describes how independent slices cover macroblock rows. The [export implementation](../../crates/export/src/encode/prores_slices.rs) uses a single native encode of a narrow picture containing representative slices. The normal mux still receives one complete sample per submitted picture.

## Admission and identity

* Require a progressive picture with at least 32 complete 128-pixel-wide slices and at most 65,535 slices overall. Replicate the last visible row at the bottom. For widths with a remainder, require at least four complete columns and a height of at most 8,192 pixels.
* Encode the right strip at its actual size so the native codec partitions and pads each row exactly as in the full picture. The split follows a whole conversion block and a whole chroma pair. Verify the strip's header, row partition count and quantizers before interleaving those slices after each row of shared columns.
* The first row selects a candidate by content. Confirm all 16 rows, including every alpha sample, before sharing. Distinct interiors with a common first row use an additional lookup keyed by all remaining rows. Hash equality alone never authorizes reuse.
* For byte input, borrow individual representative rows and right-edge spans directly from RGBA and run the same block converter. For deep input, gather the existing 10-bit 4:2:2 or 12-bit 4:4:4 planes directly. Check plane lengths, alpha presence, bit depth and geometry. No rounding or intermediate RGB conversion is needed on the deep path.
* Stop when representatives exceed one eighth of all slices or 512, whichever is smaller. The representative 4:4:4:4 frame occupies at most 8 MiB. This bound excludes the original input, index, codec scratch and output.
* Compress the representatives with the original profile and settings and enough temporary rate allowance for the finest quantizer. Require quantizer 1 on every emitted slice. Rebuild the picture in raster order with native header writers, checked lengths and the original dimensions.
* Require the **expanded** headers and colour data to fit the original encoder's target. At the pinned codec revision, rate control tries quantizer 1 first and counts byte-padded colour plus overhead. The 16-bit alpha layout gives all three colour sizes explicitly. Validate those lengths and omit only the following alpha payload from rate accounting. The full slice, including alpha, still has to fit its 16-bit length. A fit leaves no finer setting to distribute. Recheck this argument whenever updating the codec. A miss reruns the normal full-frame path.

The log line `ProRes encoded N of M full slices at q=1, right strip Wpx` records accepted pictures only. A uniform 3840×2160 picture contains 4050 full slices and needs one representative. This is a work count. All input still needs comparison and all output bytes still reach the mux.

## How to disprove a speedup

Use the same build, renderer, thread limits, settings and storage for at least five alternating pairs. Disable persistent reuse or start cold in both arms. Separate actual encode time from total export time. Require byte equality of every packet and identical frame counts, timing, colour, alpha and decoded planes. Count declined probes and include their costs. Reject a 10× claim below 10× paired median for the reported stage.

| Workload | Expected discriminator |
| --- | --- |
| Demo, title and cards | Move an object every frame over a flat background to exclude whole-frame holds. Repeat with a textured background. |
| Moving footage, heavy effects and noise | Dense content should decline early. Repeated high-detail texture should hit the rate guard. Track any regression in wall time. |
| 1080p and 4K | Compare against ordinary compression. HD exercises bottom padding. UHD stresses the serial scan and output bandwidth. |
| Matte and blur | Animate coverage alone, then change colour alone. Charge rendering and verify each alpha plane. |
| Deep, odd and partial | Perturb the low bit in chroma and alpha on both sides of the strip boundary. Check 1080-wide portrait, odd bottom rows and one-pixel right edges. Narrow images with a remainder must decline. |

The authored tests cover all six profiles, partial bottom rows, dense rejection, repeated noise, deep plane changes, short planes, one byte over budget and a coarser quantizer. No benchmark or executed test result accompanies this experiment.

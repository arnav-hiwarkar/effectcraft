# GPU export admission measurements

## Damage

Use the `effectcraft_damage` trace on a GPU export with the layer cache.
The counts describe the eligible prefix only. The renderer compares ordered
immutable inputs and warp uniforms in both frames. The bounds include the
sampling margin. The trace groups dirty 16 × 16 tiles into prospective
64 × 16 pack groups and their enclosing rectangle. CLEAR has no current draw,
SOLID has a uniform opaque top draw covering the tile, COVER has a varying
opaque top draw covering it, and DRAWN includes every uncertain case.
Classification scans prepared CPU bodies only when tracing. Disable tracing
for timings. Neither these classes nor output comparisons permit skipping a
draw. Keep the existing replay and movie slot policies pending a paired run.

Run `python3 bench/gpu_quality.py FILE...` with NumPy and 1920 × 1080 I420
files. In 59 consecutive pairs per scene from the archived 0.27.1 ProRes
decodes, the fraction of canvas touched by a difference on any plane was

| Scene | 2 × 2 cells | 16 × 16 tiles | 64 × 16 groups | Enclosing groups |
| --- | ---: | ---: | ---: | ---: |
| cards | 1.39% | 2.67% | 4.36% | 9.91% |
| demo | 5.47% | 12.82% | 21.39% | 56.20% |
| moving | 10.44% | 13.97% | 18.77% | 52.40% |
| title | 3.97% | 4.83% | 5.24% | 8.23% |

These post-render measurements include the partial last row. They give
neither a semantic hit rate nor a GPU timing. Require zero missed pixels,
at least 1.1× geometric mean speedup on sparse draws, at most 2% dense
regression and bookkeeping below 10% of the work saved before expansion.

## Quality counterexamples

The same script runs two synthetic numerical models without any files.

* A one-pixel line translated by 24 pixels over a uniform shutter has
  mean error 0.0415 codes for 24 endpoint samples versus 0.0499 for
  recursively filtered midpoint samples against 600 direct samples.
  On bars with eased motion, peak error rises from 8.09 to 26.22.
  Reject this shortcut even for uniform axial motion. There is no
  approval for diagonal movement or rotation.
* Two successive flat layers with constant alpha per cell reach two codes
  of chroma error when each blend is rounded in 8-bit limited Rec.709
  planes, compared with quantising RGB after each layer and converting once.
  A single layer stayed within one code in this sample. Decoded frames
  supply no source alpha and cannot establish 50% eligible drawn area.

## Movie tail comparison

Run the same GPU export twice in separate processes, with
`EFFECTCRAFT_GPU_MATERIALIZE_TAIL=1` for the control and unset for the
existing fusion policy. The control draws the last layer into the normal
RGBA32F canvas before packing. Inspect the `effectcraft_gpu` trace for
actual fusion, full/patch/hold, logical pack texture reads in bytes,
staging copies and mapped bytes. The counters exclude drawing, cache
traffic and encoder input copies. Check pixels and paired whole-export
time with tracing off. A run with no fused frames provides no evidence
of a gain. A hardware BGRA input requires a separate endpoint comparison.
Do not infer that comparison or change defaults from this control.

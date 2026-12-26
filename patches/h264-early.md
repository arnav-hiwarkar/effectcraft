# Exact motion search experiment

Apply [h264-early.patch](h264-early.patch) **after** the H.264 hunks of
[craft-libs-all.patch](craft-libs-all.patch) on a private copy of
`a754ce614e68eaa6f767c8ede383085666f89264`. The same delta applies after
the complete baseline. The application still resolves its original pin.
There is no new dependency, preset change, hardware requirement or cache key.

The incumbent wins ties. Charge the candidate's signed motion-vector code
before fetching samples, including before quarter-pixel interpolation.
Reject on rate alone or as soon as that rate plus complete four-row strips
reaches the incumbent. Integer scoring uses SAD. Reset the bound when
switching to transformed differences (SATD). Both sums are nonnegative.
The one cross-metric exit is a seed at the minimum two-component rate.
Each signed code consumes at least one bit, so reaching that bound means
zero SAD, hence identical samples and zero SATD, including when rounding
ties several rates. An exact match **above** the rate floor is insufficient.

Dispatch on width once per candidate and specialize on the sample type at
compile time. Fixed arrays let LLVM use packed SAD without unsafe code or
runtime ISA assumptions. The row subtotal for 16 × 4 samples at 10 bits
fits in 16 bits. Whole blocks accumulate in 32 bits. Generic widths retain
the full reduction. The tests cover unequal strides, late differences,
ties, maxima and both 8- and 16-wide partitions.

Reject on any packet or metadata difference. Compare against the existing
early-exit patch alone, especially on noisy moving input where a partial
sum might rarely reject. A kernel speedup cannot establish a whole-export
speedup. The app's normal CI alone does not execute this patch.

## Moving crops in lookahead

The half-resolution search predicts scene cuts and rate control. Its
eight-round diamond compares unweighted 8 × 8 SAD in the original order.
Only a strictly smaller value changes the winner. A partial sum reaching
the incumbent cannot win, since remaining terms are nonnegative. Every
winning sum is complete. This preserves each next search centre, even
if a later candidate ties on SAD but has a different SATD.

At the first zero, no further candidate can win. The transformed residual
is also zero. The fixed inter overhead is below the minimum intra cost, so
use the existing unchanged-block cost even at a displaced position. This
does **not** authorize skipping a coded picture, macroblock or rate term.
No crop hint, speculative probe or change of radius is involved.

For an interior block matching the first neighbour, the old diamond
visited the centre, eight neighbours, then eight more around the new
centre. The shortcut visits just the centre and that neighbour. This is
a count of candidate visits in one case. It excludes intra analysis,
encoding and rendering. No measured speedup follows from it.

The probe includes a periodic crop with two exact winners, a copy with
one changed sample at the end of a macroblock, and a translating ramp
with a later-round match. Compare against the motion delta before the
lookahead change, keeping the optional held-slice patch identical on
both sides. Reject any differing picture decisions, packets or decoded
samples. Track noisy input separately for extra branch overhead.

## Differential probe

Use [the probe](h264_early_probe.rs) as the same standalone example in
two isolated copies of the pinned library with the H.264 encoder and
threads enabled. Give each run its own **new** output directory. Compare
every file byte for byte, including the packet ledger (PTS, DTS, keyframe,
picture type, QP and payload length). Repeat separately with
`H264_PROBE_RECON=1` to compare reconstructed planes in coding order.
Capture forces extra work on B pictures, so exclude those runs from timing.
Use matched release settings and alternate the order on the same idle host.
The last column is microseconds inside encode and drain, excluding pixel
generation and serialization. This does not time rendering, audio or mux.

The controls are original generated samples. Neutral holds exercise B and
P pictures, Baseline CAVLC and High 10. Two nearly identical clips change
only the bottom right luma or Cr sample on one picture. Other cases model
a demo, title, stepped cards, moving geometry, textured pan, heavy noise,
a flattened alpha ramp, native 10-bit gradients and 4K. The smaller frame
is even but needs macroblock padding. Odd 4:2:0 dimensions must fail.
The pan is synthetic. Real camera footage, heavy effect graphs, alpha
transport and the actual app demo still need separate export runs.

## Exact held slices

Apply [h264-holds.patch](h264-holds.patch) after the motion patch. Use the
motion-only build as the additional control to isolate this change.

A whole P slice qualifies when all its coded source samples equal list
zero's reconstructed prediction at zero displacement. For B slices both
references must match. This includes chroma and the macroblock crop
extension. Equal consecutive source images alone prove nothing after
lossy coding. A failed check leaves the normal path untouched.

At a slice start the P skip predictor is zero. In spatial B direct mode
the first block uses both lists with zero vectors. Subsequent blocks see
only unavailable or identical zero-motion neighbours. Co-located zeroing
cannot change those vectors. The current unweighted predictors therefore
give zero residual at any picture or adaptive QP. This argument depends
on the pinned encoder's reference policy, spatial direct mode and
independent slice boundaries. Recheck it if any of those change.

The shortcut still codes every CABAC skip and termination bin or the
CAVLC skip run. It fills the reconstructed band and macroblock records,
retains the slice QP and accounts for every block. With identical lists,
zero vectors and no coefficients, internal deblocking strengths are zero.
Rate control, picture timing, reference identities and drain still advance
normally. Reject on a stream, metadata or reconstruction mismatch,
including one chroma change or a B frame between different references.

The same patch reuses half-sample filter results independently of the
slice decision. After deblocking and edge extension, compare reconstructed
luma against the newest live reference. An exact match shares its three
immutable filtered planes. The pool only recovers uniquely owned buffers.
A chroma-only change cannot authorize a slice skip, but can still share
luma interpolation. On a partial match, copy a 16-row band only if the
entire padded input width and all six vertical taps agree, including the
two preceding and three following rows where present. A test mutates
each outer tap and compares every resulting plane against fresh filtering.

Count cold and steady-state costs separately. On a 3840 × 2160 frame
the three padded 8-bit planes contain 27,236,352 samples in total.
Sharing them avoids filtering and writing those samples again. This
is a work count, not a measured speedup. Textured controls can pay for
failed comparisons, an extra allocation for shared ownership and band
copies. Tenfold whole-export improvement would require removing at least
90% of the original elapsed time, including work outside the encoder.
